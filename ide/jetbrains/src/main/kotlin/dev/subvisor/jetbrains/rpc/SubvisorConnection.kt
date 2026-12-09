package dev.subvisor.jetbrains.rpc

import com.intellij.ide.plugins.PluginManagerCore
import com.intellij.openapi.components.Service
import com.intellij.openapi.diagnostic.logger
import com.intellij.openapi.extensions.PluginId
import dev.subvisor.jetbrains.ui.notifySyncFailed
import dev.subvisor.protocol.AgentKind
import dev.subvisor.protocol.AgentOrigin
import dev.subvisor.protocol.AgentState
import dev.subvisor.protocol.AgentSummary
import dev.subvisor.protocol.AgentsListResult
import dev.subvisor.protocol.Approval
import dev.subvisor.protocol.ApprovalRequestedPayload
import dev.subvisor.protocol.ApprovalsListResult
import dev.subvisor.protocol.DaemonInfo
import dev.subvisor.protocol.Event
import dev.subvisor.protocol.EventKind
import dev.subvisor.protocol.HelloParams
import dev.subvisor.protocol.HelloResult
import dev.subvisor.protocol.SessionStartedPayload
import dev.subvisor.protocol.Settings
import dev.subvisor.protocol.StatePayload
import dev.subvisor.protocol.SubagentStartedPayload
import dev.subvisor.protocol.SubscribeParams
import dev.subvisor.protocol.UnconnectedSession
import dev.subvisor.protocol.UnconnectedSessionsResult
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.channels.BufferOverflow
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.MutableSharedFlow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.SharedFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asSharedFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.channelFlow
import kotlinx.coroutines.flow.filterIsInstance
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.job
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull
import kotlinx.serialization.KSerializer
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.contentOrNull
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.serializer
import java.net.http.WebSocketHandshakeException
import kotlin.time.Duration
import kotlin.time.Duration.Companion.seconds

/** The plugin's connection to the daemon, as shown in the status bar. */
sealed interface ConnState {
    /** No daemon: no discovery file, or its process is gone. Polled every 2 s. */
    data object Stopped : ConnState

    /** A daemon is advertised; connecting, syncing, or waiting to retry. */
    data object Connecting : ConnState

    /** Synced and following live events. [info] has its token blanked: the token is never kept. */
    data class Connected(val info: DaemonInfo, val approvalsAvailable: Boolean) : ConnState
}

/**
 * Why the plugin can't sync with a running daemon (an older or incompatible daemon, a refused connection…): the last
 * failure of a connection attempt that never got to [ConnState.Connected]. [daemonVersion] is from the discovery file.
 */
data class SyncError(val message: String, val daemonVersion: String)

/**
 * The plugin's single connection to the daemon. Everything else renders [state], [agents] and [approvals], and
 * talks to the daemon through [call] (or [events] for one agent's output).
 *
 * On every connect: `session.hello {approvals: true}`, `settings.get`, `agents.list`, `approvals.list`, then
 * `events.subscribe {afterSeq}`; events are folded into [agents] and [approvals] from then on. A lost connection
 * is retried with backoff 1 s, doubling, capped at 30 s; with no daemon the discovery file is polled every 2 s.
 *
 * Agents the daemon no longer lists (a restarted daemon lists only its own run's agents) are kept after a
 * reconnect, and the subscription starts after the last event this service folded, so they catch up on what
 * happened meanwhile (e.g. `state: failed`, "daemon restarted"). Approvals are dropped when the connection is.
 */
@Service(Service.Level.APP)
class SubvisorConnection internal constructor(
    private val scope: CoroutineScope,
    private val discovery: DaemonDiscovery,
    /** Called (off the EDT) once per distinct [SyncError] that repeats on consecutive attempts. */
    private val notifySyncError: (SyncError) -> Unit = {},
) {
    /** Used by the platform. */
    constructor(scope: CoroutineScope) : this(scope, Discovery, ::notifySyncFailed)

    private val _state = MutableStateFlow<ConnState>(ConnState.Stopped)
    private val _agents = MutableStateFlow<Map<String, AgentSummary>>(emptyMap())
    private val _approvals = MutableStateFlow<Map<String, Approval>>(emptyMap())
    private val _redacted = MutableStateFlow<Set<String>>(emptySet())

    val state: StateFlow<ConnState> = _state.asStateFlow()

    private val _syncError = MutableStateFlow<SyncError?>(null)

    /** While a running daemon can't be synced with (state [ConnState.Connecting]): why. Null otherwise. */
    val syncError: StateFlow<SyncError?> = _syncError.asStateFlow()

    /** The previous attempt's failure, and the errors notified since the last successful sync. Used by [run] only. */
    private var lastFailure: SyncError? = null
    private val notified = LinkedHashSet<SyncError>()

    private val _settings = MutableStateFlow<Settings?>(null)

    /** The daemon's settings (`settings.get` on connect, then [settingsSaved]); null while not connected. */
    val daemonSettings: StateFlow<Settings?> = _settings.asStateFlow()

    private val _unconnected = MutableStateFlow<List<UnconnectedSession>>(emptyList())

    /**
     * Claude Code sessions running in a terminal that don't report to Subvisor (`sessions.unconnected`), polled every
     * 10 s while connected; empty otherwise. The daemon scans only while an approvals-capable client is connected,
     * so the first result can be empty for up to 10 s.
     */
    val unconnected: StateFlow<List<UnconnectedSession>> = _unconnected.asStateFlow()

    /** Agents by id, in the order first seen. */
    val agents: StateFlow<Map<String, AgentSummary>> = _agents.asStateFlow()

    /** Pending approvals by approval id. `toolInput` is the unredacted one from `approvals.list` when known. */
    val approvals: StateFlow<Map<String, Approval>> = _approvals.asStateFlow()

    /**
     * Ids of [approvals] whose `toolInput` is still the redacted copy from the `approval.requested` event (not yet
     * upgraded from `approvals.list`). Set before such an approval is added to [approvals] and cleared only after its
     * raw input is in [approvals], so reading `redactedApprovals.value` when [approvals] emits never under-reports.
     */
    val redactedApprovals: StateFlow<Set<String>> = _redacted.asStateFlow()

    private val _liveEvents = MutableSharedFlow<Event>(extraBufferCapacity = LIVE_EVENTS_BUFFER, onBufferOverflow = BufferOverflow.DROP_OLDEST)

    /**
     * Every event received on the main connection, emitted after it is folded into [agents] and [approvals]. After a
     * reconnect this includes the catch-up from the last folded seq, also events the fold skips because the new
     * snapshot already covers them. Not replayed to late collectors. A collector more than 256 events behind loses
     * the oldest: collectors must not suspend per event (filter, then hand any work to another coroutine).
     */
    val liveEvents: SharedFlow<Event> = _liveEvents.asSharedFlow()

    @Volatile
    private var live: RpcClient? = null
    private val wake = Channel<Unit>(Channel.CONFLATED)

    /** Guards the fold state below and every update of [_agents] and [_approvals]. */
    private val fold = Mutex()

    /** Highest seq folded on the main connection; kept across reconnects. */
    private var seenSeq: Long? = null

    /** The current connection's snapshot, or null between connections. */
    private var sync: Sync? = null

    /** Agents created from events alone; `agents.list` fills in their title, cwd, origin, branch… */
    private val incomplete = mutableSetOf<String>()

    private class Sync(
        val listed: Set<String>,
        val snapshotSeq: Long,
        val refreshAgents: Channel<Unit>,
        val refreshApprovals: Channel<Unit>,
    )

    init {
        scope.launch { run() }
    }

    /** Retry now: re-read the discovery file, or end the current backoff wait. */
    fun connectNow() {
        wake.trySend(Unit)
    }

    /** [connectNow], then waits up to [timeout] for [ConnState.Connected]. */
    suspend fun awaitConnected(timeout: Duration) {
        connectNow()
        withTimeoutOrNull(timeout) { state.first { it is ConnState.Connected } }
    }

    /** The settings `settings.set` returned (from the settings page). */
    fun settingsSaved(s: Settings) {
        if (state.value is ConnState.Connected) _settings.value = s
    }

    /**
     * Calls [method] on the live connection.
     *
     * @throws NotConnected not connected (or the connection was lost meanwhile).
     * @throws RpcException the daemon returned an error.
     * @throws RpcTimeout no response within [timeout].
     */
    suspend fun <P, R> call(
        method: String,
        params: P,
        ps: KSerializer<P>,
        rs: KSerializer<R>,
        timeout: Duration = RpcClient.DEFAULT_TIMEOUT,
    ): R = (live ?: throw NotConnected()).request(method, params, ps, rs, timeout)

    /**
     * One agent's events, from its first one, then live; on its own connection, opened when collected and closed
     * when the collector is cancelled. Survives reconnects: it resubscribes after the last seq it emitted, so
     * seqs strictly increase and nothing is emitted twice.
     */
    fun events(agentId: String): Flow<Event> = channelFlow {
        var after = 0L
        while (true) {
            val connected = state.filterIsInstance<ConnState.Connected>().first()
            // The token isn't kept: read it again, and only use it for the daemon we are connected to.
            val info = withContext(Dispatchers.IO) { discovery.read() }
                ?.takeIf { it.pid == connected.info.pid && it.port == connected.info.port }
            if (info != null) {
                val client = RpcClient(info, this)
                try {
                    coroutineScope {
                        val forward = launch(start = CoroutineStart.UNDISPATCHED) {
                            client.events.collect { ev ->
                                if (ev.seq > after) {
                                    send(ev)
                                    after = ev.seq
                                }
                            }
                        }
                        client.request<HelloParams, HelloResult>("session.hello", hello(approvals = false))
                        client.request<SubscribeParams, JsonObject>(
                            "events.subscribe",
                            SubscribeParams(agentId = agentId, afterSeq = after),
                        )
                        client.closed.await()
                        forward.cancelAndJoin()
                    }
                } catch (e: CancellationException) {
                    throw e
                } catch (e: Exception) {
                    LOG.debug("events($agentId): connection ended", e)
                } finally {
                    client.close()
                }
            }
            delay(EVENTS_RETRY)
        }
    }

    private suspend fun run() {
        var backoff = INITIAL_BACKOFF
        var retryAfterDelay = false
        while (true) {
            // Not just alive: a stale file's pid may belong to another process by now (as DaemonLauncher checks).
            val info = withContext(Dispatchers.IO) { discovery.read()?.takeIf { isDaemonProcess(it.pid) } }
            if (info == null) {
                setStopped()
                backoff = INITIAL_BACKOFF
                retryAfterDelay = false
                sleepOrWake(POLL_INTERVAL)
                continue
            }
            _state.value = ConnState.Connecting
            if (retryAfterDelay) {
                val woken = sleepOrWake(backoff)
                backoff = if (woken) INITIAL_BACKOFF else minOf(backoff * 2, MAX_BACKOFF)
                retryAfterDelay = false
                continue // the daemon may have stopped or moved meanwhile
            }
            val failure = session(info)
            if (failure == null) {
                backoff = INITIAL_BACKOFF
                lastFailure = null
                notified.clear()
            } else {
                syncFailed(SyncError(describeSyncFailure(failure), info.version))
            }
            retryAfterDelay = true
        }
    }

    /**
     * Shows [e] in [syncError], and notifies it when the previous attempt failed the same way (a daemon that is just
     * stopping or starting fails once, not twice in a row) and it hasn't been notified since the last sync.
     */
    private fun syncFailed(e: SyncError) {
        _syncError.value = e
        if (e == lastFailure && notified.add(e)) {
            if (notified.size > MAX_NOTIFIED) notified.remove(notified.first())
            LOG.warn("cannot sync with the daemon ${e.daemonVersion}: ${e.message}")
            notifySyncError(e)
        }
        lastFailure = e
    }

    /**
     * Runs one connection until it ends. Returns null when it got as far as [ConnState.Connected], else why it
     * didn't.
     */
    private suspend fun session(info: DaemonInfo): Exception? {
        val client = RpcClient(info, scope)
        var reached = false
        var failure: Exception? = null
        try {
            coroutineScope {
                client.request<HelloParams, HelloResult>("session.hello", hello(approvals = true))
                val settings = client.request<JsonObject, Settings>("settings.get", EMPTY)
                val list = client.request<JsonObject, AgentsListResult>("agents.list", EMPTY)
                val pending = client.request<JsonObject, ApprovalsListResult>("approvals.list", EMPTY)
                val s = Sync(
                    listed = list.agents.map { it.agentId }.toSet(),
                    snapshotSeq = list.lastSeq,
                    refreshAgents = Channel(Channel.CONFLATED),
                    refreshApprovals = Channel(Channel.CONFLATED),
                )
                val afterSeq = fold.withLock { applySnapshot(list, pending, s) }

                launch { for (ignored in s.refreshAgents) refresh { completeAgents(client) } }
                // A failed upgrade is retried (the redacted copy would otherwise stay until the next approval event).
                launch { for (ignored in s.refreshApprovals) retryWithBackoff(UPGRADE_RETRIES) { upgradeApprovals(client) } }
                // Collecting before subscribing: the client's event flow doesn't replay.
                launch(start = CoroutineStart.UNDISPATCHED) {
                    client.events.collect { ev ->
                        fold.withLock { apply(ev) }
                        _liveEvents.tryEmit(ev)
                    }
                }
                client.request<SubscribeParams, JsonObject>("events.subscribe", SubscribeParams(afterSeq = afterSeq))

                live = client
                _settings.value = settings
                _syncError.value = null
                _state.value = ConnState.Connected(info.copy(token = ""), settings.approvalsAvailable == true)
                reached = true
                LOG.info("connected to the daemon on port ${info.port}")
                launch {
                    while (true) {
                        refresh {
                            _unconnected.value = client.request<JsonObject, UnconnectedSessionsResult>("sessions.unconnected", EMPTY).sessions
                        }
                        delay(UNCONNECTED_POLL)
                    }
                }
                val cause = client.closed.await()
                LOG.info("connection to the daemon on port ${info.port} ended", cause)
                coroutineContext.job.cancel()
            }
        } catch (e: CancellationException) {
            // Ours (the connection ended) unless the service itself is being cancelled.
            currentCoroutineContext().job.let { if (it.isCancelled) throw e }
        } catch (e: Exception) {
            LOG.info("cannot sync with the daemon on port ${info.port}: ${e.message}")
            failure = e
        } finally {
            live = null
            _settings.value = null
            _unconnected.value = emptyList()
            client.close()
            withContext(NonCancellable) {
                fold.withLock {
                    sync = null
                    _approvals.value = emptyMap()
                    _redacted.value = emptySet()
                    recountApprovals()
                }
            }
        }
        return if (reached) null else failure ?: NotConnected("connection to the daemon closed")
    }

    private suspend fun refresh(block: suspend () -> Unit) {
        try {
            block()
        } catch (e: CancellationException) {
            throw e
        } catch (e: Exception) {
            LOG.debug("refresh failed", e)
        }
    }

    /** Takes the snapshot; returns the seq to subscribe after. Called with [fold] held. */
    private fun applySnapshot(list: AgentsListResult, pending: ApprovalsListResult, s: Sync): Long {
        val prev = seenSeq
        // Same event log (seqs only grow): replay from the last folded event so kept agents catch up.
        val catchUp = prev != null && prev <= list.lastSeq
        val listed = list.agents.associateBy { it.agentId }
        val kept = if (catchUp) _agents.value.filterKeys { it !in listed } else emptyMap()
        incomplete.retainAll(kept.keys)
        _approvals.value = pending.approvals.associateBy { it.approvalId } // listed: raw input
        _redacted.value = emptySet()
        _agents.value = kept + listed
        recountApprovals()
        sync = s
        val after = if (catchUp) prev else list.lastSeq
        seenSeq = after
        return after
    }

    /** Folds one event. Called with [fold] held. */
    private fun apply(ev: Event) {
        val s = sync ?: return
        seenSeq = maxOf(seenSeq ?: 0, ev.seq)
        if (ev.seq <= s.snapshotSeq) {
            // Catch-up for kept agents only: the snapshot already covers listed agents and all approvals.
            if (ev.agentId in s.listed || ev.agentId !in _agents.value) return
            if (ev.kind == EventKind.ApprovalResolved) removeApproval(ev)
        } else {
            when (ev.kind) {
                EventKind.ApprovalRequested -> addApproval(ev, s)
                EventKind.ApprovalResolved -> removeApproval(ev)
                else -> {}
            }
        }
        updateAgent(ev, s)
    }

    private fun updateAgent(ev: Event, s: Sync) {
        val known = _agents.value[ev.agentId]
        val before = known?.state
        var a = known ?: placeholder(ev).also {
            incomplete += ev.agentId
            s.refreshAgents.trySend(Unit)
        }
        when (ev.kind) {
            EventKind.SessionStarted -> decode(ev, SessionStartedPayload.serializer())?.let {
                a = a.copy(
                    sessionId = it.sessionId,
                    cwd = it.cwd,
                    origin = it.origin ?: a.origin,
                    hasPid = a.hasPid || it.pid != null,
                )
            }
            EventKind.State -> decode(ev, StatePayload.serializer())?.let { a = a.copy(state = it.state) }
            EventKind.SubagentStarted -> decode(ev, SubagentStartedPayload.serializer())?.let {
                val parent = _agents.value[it.parentAgentId]
                a = a.copy(
                    kind = AgentKind.Subagent,
                    parentAgentId = it.parentAgentId,
                    title = it.description,
                    subagentType = it.subagentType,
                    model = it.model,
                    background = it.background,
                    startedAt = a.startedAt ?: ev.ts,
                    cwd = a.cwd.ifEmpty { parent?.cwd.orEmpty() },
                    repoRoot = a.repoRoot ?: parent?.repoRoot,
                    origin = parent?.origin ?: a.origin,
                )
            }
            else -> {}
        }
        // Tool counts, the current tool and pause flags are not in the events: take them from agents.list.
        if (refreshesAgentList(ev.kind, a.kind == AgentKind.Subagent) || pauseChanged(ev.kind, before, a.state)) {
            s.refreshAgents.trySend(Unit)
        }
        a = a.copy(lastActivity = ev.ts, pendingApprovals = pendingFor(ev.agentId))
        _agents.update { it + (ev.agentId to a) }
    }

    private fun placeholder(ev: Event) = AgentSummary(
        agentId = ev.agentId,
        cwd = "",
        hasPid = false,
        lastActivity = ev.ts,
        origin = if (ev.agentId.startsWith(TERMINAL_PREFIX)) AgentOrigin.Terminal else AgentOrigin.Subvisor,
        pendingApprovals = 0,
        queuedMessages = 0,
        state = AgentState.Created,
        title = "",
        kind = if (ev.agentId.startsWith(SUBAGENT_PREFIX)) AgentKind.Subagent else null,
    )

    private fun addApproval(ev: Event, s: Sync) {
        // Events stored by older daemons may not decode (no agentId/requestedAt): approvals.list re-syncs.
        val p = decode(ev, ApprovalRequestedPayload.serializer()) ?: return
        if (p.approvalId in _approvals.value) return // listed already, with the unredacted input
        _redacted.update { it + p.approvalId } // before it shows up in approvals
        _approvals.update {
            it + (p.approvalId to Approval(p.agentId, p.approvalId, p.filePath, p.origin, p.requestedAt, p.toolInput, p.toolName))
        }
        // The event's toolInput is redacted; approvals.list has the real one.
        s.refreshApprovals.trySend(Unit)
    }

    private fun removeApproval(ev: Event) {
        val id = (ev.payload as? JsonObject)?.get("approvalId")?.let { runCatching { it.jsonPrimitive.contentOrNull }.getOrNull() }
            ?: return
        _approvals.update { it - id }
        _redacted.update { it - id } // after it is gone from approvals
    }

    private fun pendingFor(agentId: String): Long = _approvals.value.values.count { it.agentId == agentId }.toLong()

    /** Sets every agent's `pendingApprovals` from [approvals]. Called with [fold] held. */
    private fun recountApprovals() {
        _agents.update { m -> m.mapValues { (id, a) -> pendingFor(id).let { n -> if (a.pendingApprovals == n) a else a.copy(pendingApprovals = n) } } }
    }

    /** Fills in the fields of agents known only from events. Their state comes from events, never from the list. */
    private suspend fun completeAgents(client: RpcClient) {
        val list = client.request<JsonObject, AgentsListResult>("agents.list", EMPTY)
        fold.withLock {
            for (listed in list.agents) {
                val a = _agents.value[listed.agentId] ?: continue
                if (listed.agentId !in incomplete) {
                    // Known agents keep what the events gave them; only the live counters come from the list.
                    _agents.update {
                        it + (a.agentId to a.copy(
                            toolCalls = listed.toolCalls,
                            currentTool = listed.currentTool,
                            pausing = listed.pausing,
                            pauseDeadline = listed.pauseDeadline,
                            resultAvailable = listed.resultAvailable,
                            runningSubagents = listed.runningSubagents,
                        ))
                    }
                    continue
                }
                _agents.update {
                    it + (a.agentId to listed.copy(
                        state = a.state,
                        lastActivity = a.lastActivity,
                        pendingApprovals = a.pendingApprovals,
                        sessionId = a.sessionId ?: listed.sessionId,
                        hasPid = a.hasPid || listed.hasPid,
                    ))
                }
                incomplete -= listed.agentId
            }
        }
    }

    /** Replaces approvals built from (redacted) events with the listed ones. Never re-adds a resolved approval. */
    private suspend fun upgradeApprovals(client: RpcClient) {
        val list = client.request<JsonObject, ApprovalsListResult>("approvals.list", EMPTY)
        fold.withLock {
            val upgraded = list.approvals.filter { it.approvalId in _approvals.value }
            _approvals.update { m -> m + upgraded.associateBy { it.approvalId } }
            // Only once approvals holds the raw input.
            _redacted.update { it - upgraded.map { a -> a.approvalId }.toSet() }
        }
    }

    private suspend fun setStopped() {
        // Agents are kept (with their last known state) so open views survive a daemon restart.
        _syncError.value = null
        lastFailure = null
        _state.value = ConnState.Stopped
        _unconnected.value = emptyList()
        fold.withLock {
            _approvals.value = emptyMap()
            _redacted.value = emptySet()
            recountApprovals()
        }
    }

    /** Waits [d]; returns true when [connectNow] cut the wait short. */
    private suspend fun sleepOrWake(d: Duration): Boolean = withTimeoutOrNull(d) { wake.receive() } != null

    private fun <T> decode(ev: Event, s: KSerializer<T>): T? {
        val payload = ev.payload ?: return null
        return try {
            SubvisorJson.json.decodeFromJsonElement(s, payload)
        } catch (_: IllegalArgumentException) {
            LOG.debug("skipping ${ev.kind} payload that does not decode (seq ${ev.seq})")
            null
        }
    }

    private fun hello(approvals: Boolean) = HelloParams(approvals = approvals, client = CLIENT, protocol = PROTOCOL)

    companion object {
        private val LOG = logger<SubvisorConnection>()
        private val INITIAL_BACKOFF = 1.seconds
        private val MAX_BACKOFF = 30.seconds
        private val POLL_INTERVAL = 2.seconds
        private val EVENTS_RETRY = 1.seconds
        private const val LIVE_EVENTS_BUFFER = 256
        private val UPGRADE_RETRIES = listOf(1.seconds, 2.seconds, 4.seconds)
        private const val PROTOCOL = 1L
        private const val TERMINAL_PREFIX = "term_"
        private const val SUBAGENT_PREFIX = "sub_"
        private val UNCONNECTED_POLL = 10.seconds
        private const val MAX_NOTIFIED = 20
        private const val MAX_SYNC_MESSAGE = 300
        private val EMPTY = JsonObject(emptyMap())

        private val CLIENT: String by lazy {
            val version = runCatching { PluginManagerCore.getPlugin(PluginId.getId("dev.subvisor.jetbrains"))?.version }
                .getOrNull() ?: "dev"
            "subvisor-jetbrains/$version"
        }

        /** A short reason for a failed sync; a refused WebSocket handshake names its HTTP status. */
        internal fun describeSyncFailure(e: Exception): String {
            val handshake = generateSequence<Throwable>(e) { it.cause }.filterIsInstance<WebSocketHandshakeException>().firstOrNull()
            val text = when {
                handshake != null -> "the daemon refused the connection (HTTP ${handshake.response.statusCode()})"
                e is RpcException -> "${e.message} (${e.code})"
                else -> listOfNotNull(e.message, e.cause?.message).distinct().joinToString(": ").ifEmpty { e.toString() }
            }
            return if (text.length > MAX_SYNC_MESSAGE) text.take(MAX_SYNC_MESSAGE - 1) + "…" else text
        }
    }
}

/** [SubvisorConnection.call] with serializers inferred from the type arguments. */
suspend inline fun <reified P, reified R> SubvisorConnection.call(
    method: String,
    params: P,
    timeout: Duration = RpcClient.DEFAULT_TIMEOUT,
): R = call(method, params, serializer<P>(), serializer<R>(), timeout)

private val LIVE_REFRESH_KINDS = setOf(
    EventKind.SubagentStarted, EventKind.SubagentResult, EventKind.PauseRequested, EventKind.PauseReleased,
)
private val SUBAGENT_REFRESH_KINDS = setOf(
    EventKind.State, EventKind.ToolCallRequested, EventKind.ToolCallCompleted, EventKind.ToolCallDenied,
)

/**
 * Whether an event of [kind] makes the (conflated) `agents.list` refresh run: a subagent's tool count, current tool
 * and pause flags are not in the events. A session's tool calls aren't shown, so they don't trigger one.
 */
internal fun refreshesAgentList(kind: EventKind, subagent: Boolean): Boolean =
    kind in LIVE_REFRESH_KINDS || subagent && kind in SUBAGENT_REFRESH_KINDS

/**
 * Whether a `state` event moved an agent (a session too) into or out of `paused`: its `pausing` flag and
 * `pauseDeadline` change with it, and they come from agents.list (e.g. Pause All holding a session's main thread).
 */
internal fun pauseChanged(kind: EventKind, before: AgentState?, after: AgentState): Boolean =
    kind == EventKind.State && before != after && (before == AgentState.Paused || after == AgentState.Paused)
