// GENERATED — do not edit. Source: daemon/crates/helm-protocol

// To parse the JSON, install kotlin's serialization plugin and do:
//
// val json                     = Json { allowStructuredMapKeys = true }
// val agentIDParams            = json.parse(AgentIDParams.serializer(), jsonString)
// val agentOrigin              = json.parse(AgentOrigin.serializer(), jsonString)
// val agentStateResult         = json.parse(AgentStateResult.serializer(), jsonString)
// val agentState               = json.parse(AgentState.serializer(), jsonString)
// val agentSummary             = json.parse(AgentSummary.serializer(), jsonString)
// val agentsListResult         = json.parse(AgentsListResult.serializer(), jsonString)
// val approvalDecision         = json.parse(ApprovalDecision.serializer(), jsonString)
// val approvalRequestedPayload = json.parse(ApprovalRequestedPayload.serializer(), jsonString)
// val approvalResolvedPayload  = json.parse(ApprovalResolvedPayload.serializer(), jsonString)
// val approvalResolver         = json.parse(ApprovalResolver.serializer(), jsonString)
// val approvalRespondParams    = json.parse(ApprovalRespondParams.serializer(), jsonString)
// val approval                 = json.parse(Approval.serializer(), jsonString)
// val approvalsListResult      = json.parse(ApprovalsListResult.serializer(), jsonString)
// val daemonInfo               = json.parse(DaemonInfo.serializer(), jsonString)
// val dispatchContext          = json.parse(DispatchContext.serializer(), jsonString)
// val dispatchParams           = json.parse(DispatchParams.serializer(), jsonString)
// val dispatchResult           = json.parse(DispatchResult.serializer(), jsonString)
// val errorPayload             = json.parse(ErrorPayload.serializer(), jsonString)
// val event                    = json.parse(Event.serializer(), jsonString)
// val helloParams              = json.parse(HelloParams.serializer(), jsonString)
// val helloResult              = json.parse(HelloResult.serializer(), jsonString)
// val hookReportParams         = json.parse(HookReportParams.serializer(), jsonString)
// val hookReportResult         = json.parse(HookReportResult.serializer(), jsonString)
// val injectDelivery           = json.parse(InjectDelivery.serializer(), jsonString)
// val injectParams             = json.parse(InjectParams.serializer(), jsonString)
// val injectResult             = json.parse(InjectResult.serializer(), jsonString)
// val killParams               = json.parse(KillParams.serializer(), jsonString)
// val killResult               = json.parse(KillResult.serializer(), jsonString)
// val messagePayload           = json.parse(MessagePayload.serializer(), jsonString)
// val rPCNotification          = json.parse(RPCNotification.serializer(), jsonString)
// val rPCRequest               = json.parse(RPCRequest.serializer(), jsonString)
// val rPCResponse              = json.parse(RPCResponse.serializer(), jsonString)
// val sessionEndedPayload      = json.parse(SessionEndedPayload.serializer(), jsonString)
// val sessionStartedPayload    = json.parse(SessionStartedPayload.serializer(), jsonString)
// val settings                 = json.parse(Settings.serializer(), jsonString)
// val statePayload             = json.parse(StatePayload.serializer(), jsonString)
// val subscribeParams          = json.parse(SubscribeParams.serializer(), jsonString)
// val takeOverParams           = json.parse(TakeOverParams.serializer(), jsonString)
// val takeOverResult           = json.parse(TakeOverResult.serializer(), jsonString)
// val textDeltaPayload         = json.parse(TextDeltaPayload.serializer(), jsonString)
// val toolCallPayload          = json.parse(ToolCallPayload.serializer(), jsonString)
// val toolResultPayload        = json.parse(ToolResultPayload.serializer(), jsonString)
// val turnCompletedPayload     = json.parse(TurnCompletedPayload.serializer(), jsonString)
// val worktreeRemoveParams     = json.parse(WorktreeRemoveParams.serializer(), jsonString)

package dev.helm.protocol

import kotlinx.serialization.*
import kotlinx.serialization.json.*
import kotlinx.serialization.descriptors.*
import kotlinx.serialization.encoding.*

/**
 * Params for `agent.stop`, `agent.endSession` and `agent.finish`.
 */
@Serializable
data class AgentIDParams (
    @SerialName("agentId")
    val agentID: String
)

/**
 * Result of `agent.stop`, `agent.endSession` and `agent.finish`.
 */
@Serializable
data class AgentStateResult (
    val state: AgentState
)

/**
 * Agent lifecycle state (PLAN.md §3.2).
 *
 * Waiting for the next user message (conversation turn finished).
 *
 * The session was closed (terminal session exited or was taken over).
 */
@Serializable
enum class AgentState(val value: String) {
    @SerialName("awaitingApproval") AwaitingApproval("awaitingApproval"),
    @SerialName("completed") Completed("completed"),
    @SerialName("created") Created("created"),
    @SerialName("ended") Ended("ended"),
    @SerialName("failed") Failed("failed"),
    @SerialName("idle") Idle("idle"),
    @SerialName("killed") Killed("killed"),
    @SerialName("paused") Paused("paused"),
    @SerialName("running") Running("running");
}

@Serializable
data class AgentSummary (
    @SerialName("agentId")
    val agentID: String,

    val branch: String? = null,
    val cwd: String,

    @SerialName("hasPid")
    val hasPID: Boolean,

    /**
     * RFC 3339 UTC timestamp.
     */
    val lastActivity: String,

    val origin: AgentOrigin,
    val pendingApprovals: Long,
    val queuedMessages: Long,
    val repoRoot: String? = null,

    @SerialName("sessionId")
    val sessionID: String? = null,

    val state: AgentState,
    val title: String,
    val usage: AgentSummarySchema? = null,
    val worktreePath: String? = null
)

/**
 * Who owns the Claude Code process: Helm spawned it, or the user runs it in a terminal.
 */
@Serializable
enum class AgentOrigin(val value: String) {
    @SerialName("helm") Helm("helm"),
    @SerialName("terminal") Terminal("terminal");
}

/**
 * Token and cost accounting attached to an event.
 */
@Serializable
data class AgentSummarySchema (
    val cacheTok: Long,
    val inTok: Long,
    val outTok: Long,
    val usd: Double
)

@Serializable
data class AgentsListResult (
    val agents: List<AgentElement>,
    val lastSeq: Long
)

@Serializable
data class AgentElement (
    @SerialName("agentId")
    val agentID: String,

    val branch: String? = null,
    val cwd: String,

    @SerialName("hasPid")
    val hasPID: Boolean,

    /**
     * RFC 3339 UTC timestamp.
     */
    val lastActivity: String,

    val origin: AgentOrigin,
    val pendingApprovals: Long,
    val queuedMessages: Long,
    val repoRoot: String? = null,

    @SerialName("sessionId")
    val sessionID: String? = null,

    val state: AgentState,
    val title: String,
    val usage: UsageClass? = null,
    val worktreePath: String? = null
)

/**
 * Token and cost accounting attached to an event.
 */
@Serializable
data class UsageClass (
    val cacheTok: Long,
    val inTok: Long,
    val outTok: Long,
    val usd: Double
)

/**
 * Carries exactly the fields of `Approval` (what `approvals.list`
 * returns), so a client builds the same card from either. Unlike the listed
 * approval, `toolInput` is redacted here.
 */
@Serializable
data class ApprovalRequestedPayload (
    @SerialName("agentId")
    val agentID: String,

    @SerialName("approvalId")
    val approvalID: String,

    val filePath: String? = null,
    val origin: AgentOrigin,

    /**
     * RFC 3339 UTC timestamp.
     */
    val requestedAt: String,

    val toolInput: JsonElement?,
    val toolName: String
)

@Serializable
data class ApprovalResolvedPayload (
    @SerialName("approvalId")
    val approvalID: String,

    val by: ApprovalResolver,
    val decision: ApprovalDecision,
    val message: String? = null
)

@Serializable
enum class ApprovalResolver(val value: String) {
    @SerialName("agentStopped") AgentStopped("agentStopped"),
    @SerialName("answeredInTerminal") AnsweredInTerminal("answeredInTerminal"),
    @SerialName("client") Client("client"),
    @SerialName("hookDisconnected") HookDisconnected("hookDisconnected"),
    @SerialName("timedOut") TimedOut("timedOut");
}

/**
 * `None` means no decision was returned to Claude Code.
 */
@Serializable
enum class ApprovalDecision(val value: String) {
    @SerialName("allow") Allow("allow"),
    @SerialName("deny") Deny("deny"),
    @SerialName("none") None("none");
}

/**
 * `decision` must be `allow` or `deny`; `none` is rejected with `INVALID_PARAMS`.
 * The result is the empty object `{}`.
 */
@Serializable
data class ApprovalRespondParams (
    @SerialName("approvalId")
    val approvalID: String,

    val decision: ApprovalDecision,
    val message: String? = null
)

@Serializable
data class Approval (
    @SerialName("agentId")
    val agentID: String,

    @SerialName("approvalId")
    val approvalID: String,

    val filePath: String? = null,
    val origin: AgentOrigin,

    /**
     * RFC 3339 UTC timestamp.
     */
    val requestedAt: String,

    val toolInput: JsonElement?,
    val toolName: String
)

@Serializable
data class ApprovalsListResult (
    val approvals: List<ApprovalsListResultSchema>
)

@Serializable
data class ApprovalsListResultSchema (
    @SerialName("agentId")
    val agentID: String,

    @SerialName("approvalId")
    val approvalID: String,

    val filePath: String? = null,
    val origin: AgentOrigin,

    /**
     * RFC 3339 UTC timestamp.
     */
    val requestedAt: String,

    val toolInput: JsonElement?,
    val toolName: String
)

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
data class DispatchContext (
    val branch: String? = null,
    val diagnostics: List<DiagnosticElement>? = null,
    val file: String? = null,
    val selection: SelectionClass? = null
)

@Serializable
data class DiagnosticElement (
    val line: Long,
    val message: String,
    val severity: String
)

@Serializable
data class SelectionClass (
    val endLine: Long,
    val startLine: Long,
    val text: String
)

@Serializable
data class DispatchParams (
    val context: ContextClass? = null,
    val cwd: String,
    val finishAfterFirstResult: Boolean? = null,
    val model: String? = null,
    val prompt: String,
    val provider: String? = null,

    @SerialName("resumeSessionId")
    val resumeSessionID: String? = null,

    val worktree: Boolean? = null
)

@Serializable
data class ContextClass (
    val branch: String? = null,
    val diagnostics: List<DiagnosticClass>? = null,
    val file: String? = null,
    val selection: ContextSelection? = null
)

@Serializable
data class DiagnosticClass (
    val line: Long,
    val message: String,
    val severity: String
)

@Serializable
data class ContextSelection (
    val endLine: Long,
    val startLine: Long,
    val text: String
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

    /**
     * RFC 3339 UTC timestamp, e.g. `2026-01-01T00:00:00Z`.
     */
    val ts: String,

    val usage: EventSchema? = null,
    val v: Long
)

@Serializable
enum class Kind(val value: String) {
    @SerialName("approval.requested") ApprovalRequested("approval.requested"),
    @SerialName("approval.resolved") ApprovalResolved("approval.resolved"),
    @SerialName("error") Error("error"),
    @SerialName("file_edit.proposed") FileEditProposed("file_edit.proposed"),
    @SerialName("message.delta") MessageDelta("message.delta"),
    @SerialName("message.injected") MessageInjected("message.injected"),
    @SerialName("message.user") MessageUser("message.user"),
    @SerialName("reasoning.delta") ReasoningDelta("reasoning.delta"),
    @SerialName("session.ended") SessionEnded("session.ended"),
    @SerialName("session.started") SessionStarted("session.started"),
    @SerialName("state") State("state"),
    @SerialName("tool_call.approved") ToolCallApproved("tool_call.approved"),
    @SerialName("tool_call.completed") ToolCallCompleted("tool_call.completed"),
    @SerialName("tool_call.denied") ToolCallDenied("tool_call.denied"),
    @SerialName("tool_call.requested") ToolCallRequested("tool_call.requested"),
    @SerialName("turn.completed") TurnCompleted("turn.completed"),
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
    val approvals: Boolean? = null,
    val client: String,
    val protocol: Long
)

@Serializable
data class HelloResult (
    val daemonVersion: String,
    val protocol: Long
)

@Serializable
data class HookReportParams (
    @SerialName("claudePid")
    val claudePID: Long? = null,

    val event: String,

    @SerialName("helmAgentId")
    val helmAgentID: String? = null,

    val payload: JsonElement?
)

@Serializable
data class HookReportResult (
    val output: JsonElement? = null
)

@Serializable
data class InjectParams (
    @SerialName("agentId")
    val agentID: String,

    val text: String
)

@Serializable
data class InjectResult (
    val delivered: InjectDelivery
)

@Serializable
enum class InjectDelivery(val value: String) {
    @SerialName("now") Now("now"),
    @SerialName("queued") Queued("queued");
}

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
 * Payload for `message.user` and `message.injected`.
 */
@Serializable
data class MessagePayload (
    val text: String
)

@Serializable
data class RPCNotification (
    val jsonrpc: String,
    val method: String,
    val params: JsonElement?
)

@Serializable
data class RPCRequest (
    /**
     * JSON-RPC id: a number or a string (any JSON value in the schema for codegen).
     */
    val id: JsonElement?,

    val jsonrpc: String,
    val method: String,
    val params: JsonElement? = null
)

/**
 * Response envelope. `id` is always emitted (`null` when the request id is unknown).
 */
@Serializable
data class RPCResponse (
    val error: RPCResponseSchema? = null,

    /**
     * JSON-RPC id: a number, a string, or null (any JSON value in the schema for codegen).
     */
    val id: JsonElement? = null,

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
data class SessionEndedPayload (
    val reason: String,
    val takenOverBy: String? = null
)

@Serializable
data class SessionStartedPayload (
    val cliVersion: String? = null,
    val cwd: String,
    val model: String? = null,
    val origin: AgentOrigin? = null,
    val pid: Long? = null,

    @SerialName("sessionId")
    val sessionID: String,

    val tools: List<String>,
    val transcriptPath: String? = null
)

/**
 * Params and result of `settings.set`; result of `settings.get` (which takes `{}`).
 */
@Serializable
data class Settings (
    /**
     * Read-only: `true` when the hooks plugin is available, so Helm-run agents can ask
     * for approvals. Ignored by `settings.set`.
     */
    val approvalsAvailable: Boolean? = null,

    val terminalApprovalTimeoutSecs: Long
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

@Serializable
data class TakeOverParams (
    @SerialName("agentId")
    val agentID: String,

    val message: String? = null
)

@Serializable
data class TakeOverResult (
    @SerialName("newAgentId")
    val newAgentID: String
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

@Serializable
data class TurnCompletedPayload (
    val ok: Boolean,
    val subtype: String
)

/**
 * Result is the empty object `{}`.
 */
@Serializable
data class WorktreeRemoveParams (
    @SerialName("agentId")
    val agentID: String,

    val force: Boolean? = null
)
