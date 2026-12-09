package dev.subvisor.jetbrains.rpc

import com.intellij.openapi.diagnostic.logger
import dev.subvisor.protocol.DaemonInfo
import dev.subvisor.protocol.Event
import dev.subvisor.protocol.RpcRequest
import dev.subvisor.protocol.RpcResponse
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Deferred
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.flow.MutableSharedFlow
import kotlinx.coroutines.flow.SharedFlow
import kotlinx.coroutines.flow.asSharedFlow
import kotlinx.coroutines.future.await
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withTimeoutOrNull
import kotlinx.serialization.KSerializer
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.longOrNull
import kotlinx.serialization.serializer
import java.io.IOException
import java.net.URI
import java.net.http.HttpClient
import java.net.http.WebSocket
import java.util.concurrent.CompletableFuture
import java.util.concurrent.CompletionException
import java.util.concurrent.CompletionStage
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.atomic.AtomicLong
import kotlin.time.Duration
import kotlin.time.Duration.Companion.seconds
import kotlin.time.toJavaDuration

/** A JSON-RPC error returned by the daemon (`code` is one of the protocol's error codes). */
class RpcException(val code: Int, message: String, val data: JsonElement?) : Exception(message)

/** No connection to the daemon: it isn't running, the connection was lost, or it was closed. */
open class NotConnected(message: String = "Subvisor is not running", cause: Throwable? = null) : IOException(message, cause)

/** No response within the request's timeout. The connection stays open. */
class RpcTimeout(method: String, timeout: Duration) : IOException("$method: no response from the daemon within $timeout")

/**
 * One WebSocket connection to the daemon (`ws://127.0.0.1:<port>/rpc`), speaking JSON-RPC 2.0.
 *
 * The connection opens in the background; requests wait for it. Requests can run concurrently (numeric ids).
 * `event` notifications are decoded one by one into [events]: an event that doesn't decode (an unknown `kind`
 * from a newer daemon, say) is skipped, never fatal. Messages are read one at a time and the next one is
 * requested only after [events]' collectors have taken this one, so a slow collector applies back-pressure to
 * the socket. A collector must therefore not wait on a request to this same client while events keep coming.
 *
 * Collect [events] before sending `events.subscribe`: the flow doesn't replay. The token is used for the
 * handshake only and is not kept. Lives in a child job of [scope]; cancelling [scope] closes it.
 */
class RpcClient(info: DaemonInfo, scope: CoroutineScope) {
    private val job = SupervisorJob(scope.coroutineContext[Job])
    private val cs = CoroutineScope(scope.coroutineContext + job)
    private val port = info.port
    private val nextId = AtomicLong(1)
    private val pending = ConcurrentHashMap<Long, CompletableDeferred<RpcResponse>>()
    private val inbox = Channel<String>(Channel.UNLIMITED)
    private val sendLock = Mutex()
    private val _events = MutableSharedFlow<Event>(extraBufferCapacity = EVENT_BUFFER)
    private val _closed = CompletableDeferred<Throwable?>()
    @Volatile private var closeReason: Throwable? = null

    /** Set once the handshake succeeded. */
    @Volatile private var ws: WebSocket? = null

    /** Events from `events.subscribe` on this connection. */
    val events: SharedFlow<Event> = _events.asSharedFlow()

    /** Completes when the connection ends: `null` after [close], else the reason it was lost. */
    val closed: Deferred<Throwable?> = _closed

    private val socket: CompletableFuture<WebSocket> = http.newWebSocketBuilder()
        // The JDK sets `Host: 127.0.0.1:<port>` from the URI and sends no `Origin` (subvisor-server's auth.rs
        // rejects a foreign Origin); `Host` is a restricted header that can't be set here anyway.
        .header("Authorization", "Bearer ${info.token}")
        .connectTimeout(CONNECT_TIMEOUT.toJavaDuration())
        .buildAsync(URI.create("ws://127.0.0.1:${info.port}/rpc"), Listener())

    init {
        socket.whenComplete { _, e ->
            if (e != null) {
                val cause = if (e is CompletionException) e.cause ?: e else e
                shutdown(NotConnected("cannot connect to the daemon on port $port", cause))
            }
        }
        cs.launch {
            try {
                for (text in inbox) {
                    handle(text)
                    ws?.request(1)
                }
            } catch (e: CancellationException) {
                throw e
            } catch (e: Throwable) {
                // Unexpected (handle() skips what doesn't decode): without the reader nothing would ever be read
                // again and requests would only time out, so end the connection; the owner reconnects.
                LOG.warn("the daemon connection reader failed", e)
                shutdown(NotConnected("connection to the daemon failed", e))
            }
        }
        // The owner's scope was cancelled.
        job.invokeOnCompletion { shutdown(null) }
    }

    /**
     * Sends `method` and waits for its result.
     *
     * @throws RpcException the daemon returned an error.
     * @throws NotConnected the connection could not be opened or is gone.
     * @throws RpcTimeout no response within [timeout].
     */
    suspend fun <P, R> request(
        method: String,
        params: P,
        ps: KSerializer<P>,
        rs: KSerializer<R>,
        timeout: Duration = DEFAULT_TIMEOUT,
    ): R {
        val id = nextId.getAndIncrement()
        val reply = CompletableDeferred<RpcResponse>()
        pending[id] = reply
        try {
            // Checked after registering, so a concurrent shutdown either sees this request or is seen here.
            if (_closed.isCompleted) throw notConnected()
            val text = SubvisorJson.json.encodeToString(
                RpcRequest.serializer(),
                RpcRequest(
                    id = JsonPrimitive(id),
                    jsonrpc = "2.0",
                    method = method,
                    params = SubvisorJson.json.encodeToJsonElement(ps, params),
                ),
            )
            val response = withTimeoutOrNull(timeout) {
                send(text)
                reply.await()
            } ?: throw RpcTimeout(method, timeout)
            response.error?.let { throw RpcException(it.code.toInt(), it.message, it.data) }
            return SubvisorJson.json.decodeFromJsonElement(rs, response.result ?: JsonNull)
        } finally {
            pending.remove(id)
        }
    }

    /** Closes the connection; pending requests fail with [NotConnected]. Idempotent. */
    fun close() {
        shutdown(null)
    }

    private suspend fun send(text: String) {
        val ws = try {
            socket.await()
        } catch (e: CancellationException) {
            throw e
        } catch (e: Exception) {
            throw notConnected(e)
        }
        // The JDK allows one outstanding send per WebSocket.
        sendLock.withLock {
            try {
                ws.sendText(text, true).await()
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                throw notConnected(e)
            }
        }
    }

    private fun notConnected(cause: Throwable? = null): NotConnected {
        val reason = closeReason
        return reason as? NotConnected ?: NotConnected("not connected to the daemon", reason ?: cause)
    }

    private suspend fun handle(text: String) {
        val msg = try {
            SubvisorJson.json.parseToJsonElement(text).jsonObject
        } catch (_: IllegalArgumentException) {
            LOG.warn("the daemon sent a message that is not a JSON object")
            return
        }
        if ("method" in msg && "id" !in msg) {
            if (msg["method"] == JsonPrimitive(EVENT_METHOD)) emitEvent(msg["params"])
            return
        }
        val response = try {
            SubvisorJson.json.decodeFromJsonElement(RpcResponse.serializer(), msg)
        } catch (_: IllegalArgumentException) {
            LOG.warn("the daemon sent an undecodable response")
            return
        }
        val id = (response.id as? JsonPrimitive)?.longOrNull
        if (id == null) {
            // E.g. PARSE_ERROR for a request whose id the daemon couldn't read.
            LOG.warn("the daemon error without a request id: ${response.error?.code} ${response.error?.message}")
            return
        }
        pending.remove(id)?.complete(response)
    }

    private suspend fun emitEvent(params: JsonElement?) {
        val event = try {
            SubvisorJson.json.decodeFromJsonElement(Event.serializer(), params ?: JsonNull)
        } catch (_: IllegalArgumentException) {
            val kind = (params as? JsonObject)?.get("kind")
            LOG.debug("skipping an event that does not decode (kind $kind)")
            return
        }
        _events.emit(event)
    }

    private fun shutdown(cause: Throwable?) {
        val failure = cause as? NotConnected ?: NotConnected("connection to the daemon closed", cause)
        if (!_closed.complete(cause)) return
        closeReason = failure
        pending.values.forEach { it.completeExceptionally(failure) }
        inbox.close()
        // If the handshake is still running, onOpen aborts the socket instead.
        ws?.abort()
        job.cancel()
    }

    private inner class Listener : WebSocket.Listener {
        private val partial = StringBuilder()

        override fun onOpen(webSocket: WebSocket) {
            ws = webSocket
            // Read after publishing `ws`, so a concurrent shutdown aborts it either here or there.
            if (_closed.isCompleted) webSocket.abort() else webSocket.request(1)
        }

        override fun onText(webSocket: WebSocket, data: CharSequence, last: Boolean): CompletionStage<*>? {
            partial.append(data)
            if (!last) {
                webSocket.request(1)
                return null
            }
            val text = partial.toString()
            partial.setLength(0)
            // The reader requests the next message once this one is handled.
            if (inbox.trySend(text).isFailure) webSocket.abort()
            return null
        }

        override fun onBinary(webSocket: WebSocket, data: java.nio.ByteBuffer, last: Boolean): CompletionStage<*>? {
            webSocket.request(1)
            return null
        }

        override fun onClose(webSocket: WebSocket, statusCode: Int, reason: String): CompletionStage<*>? {
            shutdown(NotConnected("the daemon closed the connection ($statusCode${if (reason.isEmpty()) "" else " $reason"})"))
            return null
        }

        override fun onError(webSocket: WebSocket, error: Throwable) {
            shutdown(NotConnected("connection to the daemon lost", error))
        }
    }

    companion object {
        val DEFAULT_TIMEOUT: Duration = 30.seconds
        private val CONNECT_TIMEOUT: Duration = 5.seconds
        private const val EVENT_METHOD = "event"
        private const val EVENT_BUFFER = 256
        private val LOG = logger<RpcClient>()
        // Loopback only: never through the IDE's proxy settings (the default ProxySelector inside the IDE).
        private val http: HttpClient by lazy { HttpClient.newBuilder().proxy(HttpClient.Builder.NO_PROXY).build() }
    }
}

/** [RpcClient.request] with serializers inferred from the type arguments. */
suspend inline fun <reified P, reified R> RpcClient.request(
    method: String,
    params: P,
    timeout: Duration = RpcClient.DEFAULT_TIMEOUT,
): R = request(method, params, serializer<P>(), serializer<R>(), timeout)
