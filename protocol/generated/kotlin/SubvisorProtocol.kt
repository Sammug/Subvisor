// GENERATED — do not edit. Source: daemon/crates/subvisor-protocol

// To parse the JSON, install kotlin's serialization plugin and do:
//
// val json                      = Json { allowStructuredMapKeys = true }
// val agentIdParams             = json.parse(AgentIdParams.serializer(), jsonString)
// val agentKind                 = json.parse(AgentKind.serializer(), jsonString)
// val agentOrigin               = json.parse(AgentOrigin.serializer(), jsonString)
// val agentResult               = json.parse(AgentResult.serializer(), jsonString)
// val agentState                = json.parse(AgentState.serializer(), jsonString)
// val agentStateResult          = json.parse(AgentStateResult.serializer(), jsonString)
// val agentSummary              = json.parse(AgentSummary.serializer(), jsonString)
// val agentsListResult          = json.parse(AgentsListResult.serializer(), jsonString)
// val approval                  = json.parse(Approval.serializer(), jsonString)
// val approvalDecision          = json.parse(ApprovalDecision.serializer(), jsonString)
// val approvalRequestedPayload  = json.parse(ApprovalRequestedPayload.serializer(), jsonString)
// val approvalResolvedPayload   = json.parse(ApprovalResolvedPayload.serializer(), jsonString)
// val approvalResolver          = json.parse(ApprovalResolver.serializer(), jsonString)
// val approvalRespondParams     = json.parse(ApprovalRespondParams.serializer(), jsonString)
// val approvalsListResult       = json.parse(ApprovalsListResult.serializer(), jsonString)
// val daemonInfo                = json.parse(DaemonInfo.serializer(), jsonString)
// val diagnostic                = json.parse(Diagnostic.serializer(), jsonString)
// val dispatchContext           = json.parse(DispatchContext.serializer(), jsonString)
// val dispatchParams            = json.parse(DispatchParams.serializer(), jsonString)
// val dispatchResult            = json.parse(DispatchResult.serializer(), jsonString)
// val errorPayload              = json.parse(ErrorPayload.serializer(), jsonString)
// val event                     = json.parse(Event.serializer(), jsonString)
// val eventKind                 = json.parse(EventKind.serializer(), jsonString)
// val helloParams               = json.parse(HelloParams.serializer(), jsonString)
// val helloResult               = json.parse(HelloResult.serializer(), jsonString)
// val hookReportParams          = json.parse(HookReportParams.serializer(), jsonString)
// val hookReportResult          = json.parse(HookReportResult.serializer(), jsonString)
// val hookWaitParams            = json.parse(HookWaitParams.serializer(), jsonString)
// val injectDelivery            = json.parse(InjectDelivery.serializer(), jsonString)
// val injectParams              = json.parse(InjectParams.serializer(), jsonString)
// val injectResult              = json.parse(InjectResult.serializer(), jsonString)
// val killParams                = json.parse(KillParams.serializer(), jsonString)
// val killResult                = json.parse(KillResult.serializer(), jsonString)
// val messagePayload            = json.parse(MessagePayload.serializer(), jsonString)
// val pauseReleasedPayload      = json.parse(PauseReleasedPayload.serializer(), jsonString)
// val pauseRequestedPayload     = json.parse(PauseRequestedPayload.serializer(), jsonString)
// val risk                      = json.parse(Risk.serializer(), jsonString)
// val rpcError                  = json.parse(RpcError.serializer(), jsonString)
// val rpcNotification           = json.parse(RpcNotification.serializer(), jsonString)
// val rpcRequest                = json.parse(RpcRequest.serializer(), jsonString)
// val rpcResponse               = json.parse(RpcResponse.serializer(), jsonString)
// val selection                 = json.parse(Selection.serializer(), jsonString)
// val sessionEndedPayload       = json.parse(SessionEndedPayload.serializer(), jsonString)
// val sessionStartedPayload     = json.parse(SessionStartedPayload.serializer(), jsonString)
// val settings                  = json.parse(Settings.serializer(), jsonString)
// val statePayload              = json.parse(StatePayload.serializer(), jsonString)
// val subagentResultPayload     = json.parse(SubagentResultPayload.serializer(), jsonString)
// val subagentStartedPayload    = json.parse(SubagentStartedPayload.serializer(), jsonString)
// val subscribeParams           = json.parse(SubscribeParams.serializer(), jsonString)
// val takeOverParams            = json.parse(TakeOverParams.serializer(), jsonString)
// val takeOverResult            = json.parse(TakeOverResult.serializer(), jsonString)
// val textDeltaPayload          = json.parse(TextDeltaPayload.serializer(), jsonString)
// val toolCallPayload           = json.parse(ToolCallPayload.serializer(), jsonString)
// val toolResultPayload         = json.parse(ToolResultPayload.serializer(), jsonString)
// val turnCompletedPayload      = json.parse(TurnCompletedPayload.serializer(), jsonString)
// val unconnectedSession        = json.parse(UnconnectedSession.serializer(), jsonString)
// val unconnectedSessionsResult = json.parse(UnconnectedSessionsResult.serializer(), jsonString)
// val usage                     = json.parse(Usage.serializer(), jsonString)
// val worktreeRemoveParams      = json.parse(WorktreeRemoveParams.serializer(), jsonString)

package dev.subvisor.protocol

import kotlinx.serialization.*
import kotlinx.serialization.json.*
import kotlinx.serialization.descriptors.*
import kotlinx.serialization.encoding.*

/**
 * Params for `agent.stop`, `agent.endSession` and `agent.finish`.
 */
@Serializable
data class AgentIdParams (
    val agentId: String
)

/**
 * Result of `agent.result`. `status` is `completed`, `stopped` or `failed`.
 */
@Serializable
data class AgentResult (
    val status: String,
    val text: String,
    val transcriptPath: String? = null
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
data class AgentsListResult (
    val agents: List<AgentSummary>,
    val lastSeq: Long
)

@Serializable
data class AgentSummary (
    val agentId: String,
    val background: Boolean? = null,
    val branch: String? = null,
    val currentTool: String? = null,
    val cwd: String,
    val hasPid: Boolean,
    val kind: AgentKind? = null,

    /**
     * RFC 3339 UTC timestamp.
     */
    val lastActivity: String,

    val model: String? = null,
    val origin: AgentOrigin,
    val parentAgentId: String? = null,

    /**
     * RFC 3339 UTC timestamp.
     */
    val pauseDeadline: String? = null,

    val pausing: Boolean? = null,
    val pendingApprovals: Long,
    val queuedMessages: Long,
    val repoRoot: String? = null,
    val resultAvailable: Boolean? = null,
    val runningSubagents: Long? = null,
    val sessionId: String? = null,

    /**
     * RFC 3339 UTC timestamp.
     */
    val startedAt: String? = null,

    val state: AgentState,
    val subagentType: String? = null,
    val title: String,
    val toolCalls: Long? = null,
    val usage: Usage? = null,
    val worktreePath: String? = null
)

/**
 * Whether an agent is a top-level Claude Code session or one of its subagents.
 */
@Serializable
enum class AgentKind(val value: String) {
    @SerialName("session") Session("session"),
    @SerialName("subagent") Subagent("subagent");
}

/**
 * Who owns the Claude Code process: Subvisor spawned it, or the user runs it in a terminal.
 */
@Serializable
enum class AgentOrigin(val value: String) {
    @SerialName("subvisor") Subvisor("subvisor"),
    @SerialName("terminal") Terminal("terminal");
}

/**
 * Token and cost accounting attached to an event.
 */
@Serializable
data class Usage (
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
    val agentId: String,
    val approvalId: String,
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
    val approvalId: String,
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
    val approvalId: String,
    val decision: ApprovalDecision,
    val message: String? = null
)

@Serializable
data class ApprovalsListResult (
    val approvals: List<Approval>
)

@Serializable
data class Approval (
    val agentId: String,
    val approvalId: String,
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
 * Contents of the discovery file `~/.subvisor/daemon.json` (mode 0600).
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
    val context: DispatchContext? = null,
    val cwd: String,
    val finishAfterFirstResult: Boolean? = null,
    val model: String? = null,
    val prompt: String,
    val provider: String? = null,
    val resumeSessionId: String? = null,
    val worktree: Boolean? = null
)

@Serializable
data class DispatchContext (
    val branch: String? = null,
    val diagnostics: List<Diagnostic>? = null,
    val file: String? = null,
    val selection: Selection? = null
)

@Serializable
data class Diagnostic (
    val line: Long,
    val message: String,
    val severity: String
)

@Serializable
data class Selection (
    val endLine: Long,
    val startLine: Long,
    val text: String
)

@Serializable
data class DispatchResult (
    val agentId: String,
    val taskId: String
)

@Serializable
data class ErrorPayload (
    val code: String? = null,
    val message: String
)

/**
 * Normalized agent event (`subvisor.event.v1`). Every agent action is one of these,
 * appended to the event log.
 */
@Serializable
data class Event (
    val agentId: String,
    val kind: EventKind,
    val model: String? = null,
    val payload: JsonElement? = null,
    val provider: String,
    val seq: Long,
    val taskId: String? = null,

    /**
     * RFC 3339 UTC timestamp, e.g. `2026-01-01T00:00:00Z`.
     */
    val ts: String,

    val usage: Usage? = null,
    val v: Long
)

@Serializable
enum class EventKind(val value: String) {
    @SerialName("approval.requested") ApprovalRequested("approval.requested"),
    @SerialName("approval.resolved") ApprovalResolved("approval.resolved"),
    @SerialName("error") Error("error"),
    @SerialName("file_edit.proposed") FileEditProposed("file_edit.proposed"),
    @SerialName("message.delta") MessageDelta("message.delta"),
    @SerialName("message.injected") MessageInjected("message.injected"),
    @SerialName("message.user") MessageUser("message.user"),
    @SerialName("pause.released") PauseReleased("pause.released"),
    @SerialName("pause.requested") PauseRequested("pause.requested"),
    @SerialName("reasoning.delta") ReasoningDelta("reasoning.delta"),
    @SerialName("session.ended") SessionEnded("session.ended"),
    @SerialName("session.started") SessionStarted("session.started"),
    @SerialName("state") State("state"),
    @SerialName("subagent.result") SubagentResult("subagent.result"),
    @SerialName("subagent.started") SubagentStarted("subagent.started"),
    @SerialName("tool_call.approved") ToolCallApproved("tool_call.approved"),
    @SerialName("tool_call.completed") ToolCallCompleted("tool_call.completed"),
    @SerialName("tool_call.denied") ToolCallDenied("tool_call.denied"),
    @SerialName("tool_call.requested") ToolCallRequested("tool_call.requested"),
    @SerialName("turn.completed") TurnCompleted("turn.completed"),
    @SerialName("usage") Usage("usage");
}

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
    val claudePid: Long? = null,
    val event: String,

    /**
     * The version of the hooks template that ran the hook (`subvisor hook
     * <Event> --template <n>`; see `HOOKS_TEMPLATE_VERSION`). Absent for a
     * session that loaded an M1-era template: the daemon then handles its
     * hooks as M1 did (no subagents, no holds).
     */
    val hooksTemplate: Long? = null,

    val payload: JsonElement?,
    val subvisorAgentId: String? = null
)

@Serializable
data class HookReportResult (
    /**
     * Set when the hook must wait: the client calls `hook.wait` with this hold id.
     */
    val hold: String? = null,

    val output: JsonElement? = null
)

@Serializable
data class HookWaitParams (
    val holdId: String
)

@Serializable
data class InjectParams (
    val agentId: String,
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
    val agentId: String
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
    /**
     * The subagent agent id, when this turn hands a subagent's result back to the parent.
     */
    val handback: String? = null,

    val text: String
)

/**
 * `reason` is `resumed`, `stopped`, `ceiling` or `ended`.
 */
@Serializable
data class PauseReleasedPayload (
    val reason: String
)

@Serializable
data class PauseRequestedPayload (
    /**
     * RFC 3339 UTC timestamp.
     */
    val deadline: String
)

@Serializable
data class RpcNotification (
    val jsonrpc: String,
    val method: String,
    val params: JsonElement?
)

@Serializable
data class RpcRequest (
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
data class RpcResponse (
    val error: RpcError? = null,

    /**
     * JSON-RPC id: a number, a string, or null (any JSON value in the schema for codegen).
     */
    val id: JsonElement? = null,

    val jsonrpc: String,
    val result: JsonElement? = null
)

@Serializable
data class RpcError (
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
    val sessionId: String,
    val tools: List<String>,
    val transcriptPath: String? = null
)

/**
 * Params and result of `settings.set`; result of `settings.get` (which takes `{}`).
 */
@Serializable
data class Settings (
    /**
     * Read-only: `true` when the hooks plugin is available, so Subvisor-run agents can ask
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
 * `status` is `completed`, `stopped` or `failed`.
 */
@Serializable
data class SubagentResultPayload (
    val status: String,
    val text: String
)

@Serializable
data class SubagentStartedPayload (
    val background: Boolean,
    val claudeAgentId: String,
    val description: String,
    val model: String? = null,
    val parentAgentId: String,
    val sessionAgentId: String,
    val subagentType: String? = null,
    val toolUseId: String? = null,
    val transcriptPath: String? = null
)

/**
 * Result of `events.subscribe` is the empty object `{}`.
 */
@Serializable
data class SubscribeParams (
    val afterSeq: Long? = null,
    val agentId: String? = null
)

@Serializable
data class TakeOverParams (
    val agentId: String,
    val message: String? = null
)

@Serializable
data class TakeOverResult (
    val newAgentId: String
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
    val callId: String,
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
    val callId: String,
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
 * Result of `sessions.unconnected` (which takes no params).
 */
@Serializable
data class UnconnectedSessionsResult (
    val sessions: List<UnconnectedSession>
)

/**
 * A Claude Code process running in a terminal that Subvisor has no hook connection to.
 */
@Serializable
data class UnconnectedSession (
    val cwd: String,
    val pid: Long,

    /**
     * RFC 3339 UTC timestamp.
     */
    val startedAt: String
)

/**
 * Result is the empty object `{}`.
 */
@Serializable
data class WorktreeRemoveParams (
    val agentId: String,
    val force: Boolean? = null
)
