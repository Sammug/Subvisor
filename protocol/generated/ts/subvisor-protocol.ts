// GENERATED — do not edit. Source: daemon/crates/subvisor-protocol

/**
 * Params for `agent.stop`, `agent.endSession` and `agent.finish`.
 */
export interface AgentIdParams {
    agentId: string;
    [property: string]: unknown;
}

/**
 * Result of `agent.result`. `status` is `completed`, `stopped` or `failed`.
 */
export interface AgentResult {
    status:          string;
    text:            string;
    transcriptPath?: null | string;
    [property: string]: unknown;
}

/**
 * Result of `agent.stop`, `agent.endSession` and `agent.finish`.
 */
export interface AgentStateResult {
    state: AgentState;
    [property: string]: unknown;
}

/**
 * Agent lifecycle state (PLAN.md §3.2).
 *
 * Waiting for the next user message (conversation turn finished).
 *
 * The session was closed (terminal session exited or was taken over).
 */
export type AgentState = "created" | "running" | "awaitingApproval" | "paused" | "completed" | "failed" | "killed" | "idle" | "ended";

export interface AgentsListResult {
    agents:  AgentSummary[];
    lastSeq: number;
    [property: string]: unknown;
}

export interface AgentSummary {
    agentId:      string;
    background?:  boolean;
    branch?:      null | string;
    currentTool?: null | string;
    cwd:          string;
    hasPid:       boolean;
    kind?:        AgentKind;
    /**
     * RFC 3339 UTC timestamp.
     */
    lastActivity:   string;
    model?:         null | string;
    origin:         AgentOrigin;
    parentAgentId?: null | string;
    /**
     * RFC 3339 UTC timestamp.
     */
    pauseDeadline?:    null | string;
    pausing?:          boolean;
    pendingApprovals:  number;
    queuedMessages:    number;
    repoRoot?:         null | string;
    resultAvailable?:  boolean;
    runningSubagents?: number;
    sessionId?:        null | string;
    /**
     * RFC 3339 UTC timestamp.
     */
    startedAt?:    null | string;
    state:         AgentState;
    subagentType?: null | string;
    title:         string;
    toolCalls?:    number;
    usage?:        null | Usage;
    worktreePath?: null | string;
    [property: string]: unknown;
}

/**
 * Whether an agent is a top-level Claude Code session or one of its subagents.
 */
export type AgentKind = "session" | "subagent";

/**
 * Who owns the Claude Code process: Subvisor spawned it, or the user runs it in a terminal.
 */
export type AgentOrigin = "subvisor" | "terminal";

/**
 * Token and cost accounting attached to an event.
 */
export interface Usage {
    cacheTok: number;
    inTok:    number;
    outTok:   number;
    usd:      number;
    [property: string]: unknown;
}

/**
 * Carries exactly the fields of `Approval` (what `approvals.list`
 * returns), so a client builds the same card from either. Unlike the listed
 * approval, `toolInput` is redacted here.
 */
export interface ApprovalRequestedPayload {
    agentId:    string;
    approvalId: string;
    filePath?:  null | string;
    origin:     AgentOrigin;
    /**
     * RFC 3339 UTC timestamp.
     */
    requestedAt: string;
    toolInput:   unknown;
    toolName:    string;
    [property: string]: unknown;
}

export interface ApprovalResolvedPayload {
    approvalId: string;
    by:         ApprovalResolver;
    decision:   ApprovalDecision;
    message?:   null | string;
    [property: string]: unknown;
}

export type ApprovalResolver = "client" | "answeredInTerminal" | "timedOut" | "agentStopped" | "hookDisconnected";

/**
 * `None` means no decision was returned to Claude Code.
 */
export type ApprovalDecision = "allow" | "deny" | "none";

/**
 * `decision` must be `allow` or `deny`; `none` is rejected with `INVALID_PARAMS`.
 * The result is the empty object `{}`.
 */
export interface ApprovalRespondParams {
    approvalId: string;
    decision:   ApprovalDecision;
    message?:   null | string;
    [property: string]: unknown;
}

export interface ApprovalsListResult {
    approvals: Approval[];
    [property: string]: unknown;
}

export interface Approval {
    agentId:    string;
    approvalId: string;
    filePath?:  null | string;
    origin:     AgentOrigin;
    /**
     * RFC 3339 UTC timestamp.
     */
    requestedAt: string;
    toolInput:   unknown;
    toolName:    string;
    [property: string]: unknown;
}

/**
 * Contents of the discovery file `~/.subvisor/daemon.json` (mode 0600).
 */
export interface DaemonInfo {
    pid:     number;
    port:    number;
    token:   string;
    version: string;
    [property: string]: unknown;
}

export interface DispatchParams {
    context?:                null | DispatchContext;
    cwd:                     string;
    finishAfterFirstResult?: boolean;
    model?:                  null | string;
    prompt:                  string;
    provider?:               string;
    resumeSessionId?:        null | string;
    worktree?:               boolean;
    [property: string]: unknown;
}

export interface DispatchContext {
    branch?:      null | string;
    diagnostics?: Diagnostic[];
    file?:        null | string;
    selection?:   null | Selection;
    [property: string]: unknown;
}

export interface Diagnostic {
    line:     number;
    message:  string;
    severity: string;
    [property: string]: unknown;
}

export interface Selection {
    endLine:   number;
    startLine: number;
    text:      string;
    [property: string]: unknown;
}

export interface DispatchResult {
    agentId: string;
    taskId:  string;
    [property: string]: unknown;
}

export interface ErrorPayload {
    code?:   null | string;
    message: string;
    [property: string]: unknown;
}

/**
 * Normalized agent event (`subvisor.event.v1`). Every agent action is one of these,
 * appended to the event log.
 */
export interface Event {
    agentId:  string;
    kind:     EventKind;
    model?:   null | string;
    payload?: unknown;
    provider: string;
    seq:      number;
    taskId?:  null | string;
    /**
     * RFC 3339 UTC timestamp, e.g. `2026-01-01T00:00:00Z`.
     */
    ts:     string;
    usage?: null | Usage;
    v:      number;
    [property: string]: unknown;
}

export type EventKind = "session.started" | "message.delta" | "reasoning.delta" | "tool_call.requested" | "tool_call.approved" | "tool_call.denied" | "tool_call.completed" | "file_edit.proposed" | "usage" | "state" | "error" | "approval.requested" | "approval.resolved" | "message.user" | "message.injected" | "turn.completed" | "session.ended" | "subagent.started" | "subagent.result" | "pause.requested" | "pause.released";

export interface HelloParams {
    approvals?: boolean;
    client:     string;
    protocol:   number;
    [property: string]: unknown;
}

export interface HelloResult {
    daemonVersion: string;
    protocol:      number;
    [property: string]: unknown;
}

export interface HookReportParams {
    claudePid?: number | null;
    event:      string;
    /**
     * The version of the hooks template that ran the hook (`subvisor hook
     * <Event> --template <n>`; see `HOOKS_TEMPLATE_VERSION`). Absent for a
     * session that loaded an M1-era template: the daemon then handles its
     * hooks as M1 did (no subagents, no holds).
     */
    hooksTemplate?:   number | null;
    payload:          unknown;
    subvisorAgentId?: null | string;
    [property: string]: unknown;
}

export interface HookReportResult {
    /**
     * Set when the hook must wait: the client calls `hook.wait` with this hold id.
     */
    hold?:   null | string;
    output?: unknown;
    [property: string]: unknown;
}

export interface HookWaitParams {
    holdId: string;
    [property: string]: unknown;
}

export interface InjectParams {
    agentId: string;
    text:    string;
    [property: string]: unknown;
}

export interface InjectResult {
    delivered: InjectDelivery;
    [property: string]: unknown;
}

export type InjectDelivery = "now" | "queued";

export interface KillParams {
    agentId: string;
    [property: string]: unknown;
}

export interface KillResult {
    state: AgentState;
    [property: string]: unknown;
}

/**
 * Payload for `message.user` and `message.injected`.
 */
export interface MessagePayload {
    /**
     * The subagent agent id, when this turn hands a subagent's result back to the parent.
     */
    handback?: null | string;
    text:      string;
    [property: string]: unknown;
}

/**
 * `reason` is `resumed`, `stopped`, `ceiling` or `ended`.
 */
export interface PauseReleasedPayload {
    reason: string;
    [property: string]: unknown;
}

export interface PauseRequestedPayload {
    /**
     * RFC 3339 UTC timestamp.
     */
    deadline: string;
    [property: string]: unknown;
}

export interface RpcNotification {
    jsonrpc: string;
    method:  string;
    params:  unknown;
    [property: string]: unknown;
}

export interface RpcRequest {
    /**
     * JSON-RPC id: a number or a string (any JSON value in the schema for codegen).
     */
    id:      unknown;
    jsonrpc: string;
    method:  string;
    params?: unknown;
    [property: string]: unknown;
}

/**
 * Response envelope. `id` is always emitted (`null` when the request id is unknown).
 */
export interface RpcResponse {
    error?: null | RpcError;
    /**
     * JSON-RPC id: a number, a string, or null (any JSON value in the schema for codegen).
     */
    id?:     unknown;
    jsonrpc: string;
    result?: unknown;
    [property: string]: unknown;
}

export interface RpcError {
    code:    number;
    data?:   unknown;
    message: string;
    [property: string]: unknown;
}

export interface SessionEndedPayload {
    reason:       string;
    takenOverBy?: null | string;
    [property: string]: unknown;
}

export interface SessionStartedPayload {
    cliVersion?:     null | string;
    cwd:             string;
    model?:          null | string;
    origin?:         AgentOrigin;
    pid?:            number | null;
    sessionId:       string;
    tools:           string[];
    transcriptPath?: null | string;
    [property: string]: unknown;
}

/**
 * Params and result of `settings.set`; result of `settings.get` (which takes `{}`).
 */
export interface Settings {
    /**
     * Read-only: `true` when the hooks plugin is available, so Subvisor-run agents can ask
     * for approvals. Ignored by `settings.set`.
     */
    approvalsAvailable?:         boolean;
    terminalApprovalTimeoutSecs: number;
    [property: string]: unknown;
}

export interface StatePayload {
    reason?: null | string;
    state:   AgentState;
    [property: string]: unknown;
}

/**
 * `status` is `completed`, `stopped` or `failed`.
 */
export interface SubagentResultPayload {
    status: string;
    text:   string;
    [property: string]: unknown;
}

export interface SubagentStartedPayload {
    background:      boolean;
    claudeAgentId:   string;
    description:     string;
    model?:          null | string;
    parentAgentId:   string;
    sessionAgentId:  string;
    subagentType?:   null | string;
    toolUseId?:      null | string;
    transcriptPath?: null | string;
    [property: string]: unknown;
}

/**
 * Result of `events.subscribe` is the empty object `{}`.
 */
export interface SubscribeParams {
    afterSeq?: number;
    agentId?:  null | string;
    [property: string]: unknown;
}

export interface TakeOverParams {
    agentId:  string;
    message?: null | string;
    [property: string]: unknown;
}

export interface TakeOverResult {
    newAgentId: string;
    [property: string]: unknown;
}

/**
 * Payload for `message.delta` and `reasoning.delta`.
 */
export interface TextDeltaPayload {
    text: string;
    [property: string]: unknown;
}

export interface ToolCallPayload {
    args:   unknown;
    callId: string;
    risk:   Risk;
    tool:   string;
    [property: string]: unknown;
}

export type Risk = "low" | "medium" | "high";

/**
 * `output` is truncated to 2048 chars plus `"…"` by the producer.
 */
export interface ToolResultPayload {
    callId: string;
    ok:     boolean;
    output: string;
    tool:   string;
    [property: string]: unknown;
}

export interface TurnCompletedPayload {
    ok:      boolean;
    subtype: string;
    [property: string]: unknown;
}

/**
 * Result of `sessions.unconnected` (which takes no params).
 */
export interface UnconnectedSessionsResult {
    sessions: UnconnectedSession[];
    [property: string]: unknown;
}

/**
 * A Claude Code process running in a terminal that Subvisor has no hook connection to.
 */
export interface UnconnectedSession {
    cwd: string;
    pid: number;
    /**
     * RFC 3339 UTC timestamp.
     */
    startedAt: string;
    [property: string]: unknown;
}

/**
 * Result is the empty object `{}`.
 */
export interface WorktreeRemoveParams {
    agentId: string;
    force?:  boolean;
    [property: string]: unknown;
}
