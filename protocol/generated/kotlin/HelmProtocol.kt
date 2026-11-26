// GENERATED — do not edit. Source: daemon/crates/helm-protocol

// To parse the JSON, install kotlin's serialization plugin and do:
//
// val json                  = Json { allowStructuredMapKeys = true }
// val agentState            = json.parse(AgentState.serializer(), jsonString)
// val daemonInfo            = json.parse(DaemonInfo.serializer(), jsonString)
// val dispatchParams        = json.parse(DispatchParams.serializer(), jsonString)
// val dispatchResult        = json.parse(DispatchResult.serializer(), jsonString)
// val errorPayload          = json.parse(ErrorPayload.serializer(), jsonString)
// val event                 = json.parse(Event.serializer(), jsonString)
// val helloParams           = json.parse(HelloParams.serializer(), jsonString)
// val helloResult           = json.parse(HelloResult.serializer(), jsonString)
// val killParams            = json.parse(KillParams.serializer(), jsonString)
// val killResult            = json.parse(KillResult.serializer(), jsonString)
// val rPCNotification       = json.parse(RPCNotification.serializer(), jsonString)
// val rPCRequest            = json.parse(RPCRequest.serializer(), jsonString)
// val rPCResponse           = json.parse(RPCResponse.serializer(), jsonString)
// val sessionStartedPayload = json.parse(SessionStartedPayload.serializer(), jsonString)
// val statePayload          = json.parse(StatePayload.serializer(), jsonString)
// val subscribeParams       = json.parse(SubscribeParams.serializer(), jsonString)
// val textDeltaPayload      = json.parse(TextDeltaPayload.serializer(), jsonString)
// val toolCallPayload       = json.parse(ToolCallPayload.serializer(), jsonString)
// val toolResultPayload     = json.parse(ToolResultPayload.serializer(), jsonString)

@file:UseSerializers(OffsetDateTimeSerializer::class)

package dev.helm.protocol

import java.time.OffsetDateTime

import kotlinx.serialization.*
import kotlinx.serialization.json.*
import kotlinx.serialization.descriptors.*
import kotlinx.serialization.encoding.*

/**
 * Contents of the discovery file `~/.helm/daemon.json` (mode 0600).
 */
@Serializable
data class DaemonInfo (
    val pid: Long,
    val port: Long,
    val token: String,
    val version: String
)

@Serializable
data class DispatchParams (
    val cwd: String,
    val model: String? = null,
    val prompt: String,
    val provider: String? = null
)

@Serializable
data class DispatchResult (
    @SerialName("agentId")
    val agentID: String,

    @SerialName("taskId")
    val taskID: String
)

@Serializable
data class ErrorPayload (
    val code: String? = null,
    val message: String
)

/**
 * Normalized agent event (`helm.event.v1`). Every agent action is one of these,
 * appended to the event log.
 */
@Serializable
data class Event (
    @SerialName("agentId")
    val agentID: String,

    val kind: Kind,
    val model: String? = null,
    val payload: JsonElement? = null,
    val provider: String,
    val seq: Long,

    @SerialName("taskId")
    val taskID: String? = null,

    val ts: OffsetDateTime,
    val usage: EventSchema? = null,
    val v: Long
)

@Serializable
enum class Kind(val value: String) {
    @SerialName("error") Error("error"),
    @SerialName("file_edit.proposed") FileEditProposed("file_edit.proposed"),
    @SerialName("message.delta") MessageDelta("message.delta"),
    @SerialName("reasoning.delta") ReasoningDelta("reasoning.delta"),
    @SerialName("session.started") SessionStarted("session.started"),
    @SerialName("state") State("state"),
    @SerialName("tool_call.approved") ToolCallApproved("tool_call.approved"),
    @SerialName("tool_call.completed") ToolCallCompleted("tool_call.completed"),
    @SerialName("tool_call.denied") ToolCallDenied("tool_call.denied"),
    @SerialName("tool_call.requested") ToolCallRequested("tool_call.requested"),
    @SerialName("usage") Usage("usage");
}

/**
 * Token and cost accounting attached to an event.
 */
@Serializable
data class EventSchema (
    val cacheTok: Long,
    val inTok: Long,
    val outTok: Long,
    val usd: Double
)

@Serializable
data class HelloParams (
    val client: String,
    val protocol: Long
)

@Serializable
data class HelloResult (
    val daemonVersion: String,
    val protocol: Long
)

@Serializable
data class KillParams (
    @SerialName("agentId")
    val agentID: String
)

@Serializable
data class KillResult (
    val state: AgentState
)

/**
 * Agent lifecycle state (PLAN.md §3.2).
 */
@Serializable
enum class AgentState(val value: String) {
    @SerialName("awaitingApproval") AwaitingApproval("awaitingApproval"),
    @SerialName("completed") Completed("completed"),
    @SerialName("created") Created("created"),
    @SerialName("failed") Failed("failed"),
    @SerialName("killed") Killed("killed"),
    @SerialName("paused") Paused("paused"),
    @SerialName("running") Running("running");
}

@Serializable
data class RPCNotification (
    val jsonrpc: String,
    val method: String,
    val params: JsonElement?
)

@Serializable
data class RPCRequest (
    val id: RPCRequestID,
    val jsonrpc: String,
    val method: String,
    val params: JsonElement? = null
)

@Serializable
sealed class RPCRequestID {
    class IntegerValue(val value: Long)  : RPCRequestID()
    class StringValue(val value: String) : RPCRequestID()
}

/**
 * Response envelope. `id` is always emitted (`null` when the request id is unknown).
 */
@Serializable
data class RPCResponse (
    val error: RPCResponseSchema? = null,
    val id: RPCResponseID? = null,
    val jsonrpc: String,
    val result: JsonElement? = null
)

@Serializable
data class RPCResponseSchema (
    val code: Long,
    val data: JsonElement? = null,
    val message: String
)

@Serializable
sealed class RPCResponseID {
    class IntegerValue(val value: Long)  : RPCResponseID()
    class StringValue(val value: String) : RPCResponseID()
    class NullValue()                    : RPCResponseID()
}

@Serializable
data class SessionStartedPayload (
    val cliVersion: String? = null,
    val cwd: String,
    val model: String? = null,

    @SerialName("sessionId")
    val sessionID: String,

    val tools: List<String>
)

@Serializable
data class StatePayload (
    val reason: String? = null,
    val state: AgentState
)

/**
 * Result of `events.subscribe` is the empty object `{}`.
 */
@Serializable
data class SubscribeParams (
    val afterSeq: Long? = null,

    @SerialName("agentId")
    val agentID: String? = null
)

/**
 * Payload for `message.delta` and `reasoning.delta`.
 */
@Serializable
data class TextDeltaPayload (
    val text: String
)

@Serializable
data class ToolCallPayload (
    val args: JsonElement?,

    @SerialName("callId")
    val callID: String,

    val risk: Risk,
    val tool: String
)

@Serializable
enum class Risk(val value: String) {
    @SerialName("high") High("high"),
    @SerialName("low") Low("low"),
    @SerialName("medium") Medium("medium");
}

/**
 * `output` is truncated to 2048 chars plus `"…"` by the producer.
 */
@Serializable
data class ToolResultPayload (
    @SerialName("callId")
    val callID: String,

    val ok: Boolean,
    val output: String,
    val tool: String
)

object OffsetDateTimeSerializer : KSerializer<OffsetDateTime> {
    override val descriptor: SerialDescriptor = PrimitiveSerialDescriptor("OffsetDateTime", PrimitiveKind.STRING)
    override fun deserialize(decoder: Decoder): OffsetDateTime = OffsetDateTime.parse(decoder.decodeString())
    override fun serialize(encoder: Encoder, value: OffsetDateTime) {
        encoder.encodeString(java.time.format.DateTimeFormatter.ISO_OFFSET_DATE_TIME.format(value))
    }
}
