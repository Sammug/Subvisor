// GENERATED — do not edit. Source: daemon/crates/helm-protocol

/**
 * Params for `agent.stop`, `agent.endSession` and `agent.finish`.
 */
export interface AgentIDParams {
    agentId: string;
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

export interface AgentSummary {
    agentId: string;
    branch?: null | string;
    cwd:     string;
    hasPid:  boolean;
    /**
     * RFC 3339 UTC timestamp.
     */
    lastActivity:     string;
    origin:           AgentOrigin;
    pendingApprovals: number;
    queuedMessages:   number;
    repoRoot?:        null | string;
    sessionId?:       null | string;
    state:            AgentState;
    title:            string;
    usage?:           null | AgentSummarySchema;
    worktreePath?:    null | string;
    [property: string]: unknown;
}

/**
 * Who owns the Claude Code process: Helm spawned it, or the user runs it in a terminal.
 */
export type AgentOrigin = "helm" | "terminal";

/**
 * Token and cost accounting attached to an event.
 */
export interface AgentSummarySchema {
    cacheTok: number;
    inTok:    number;
    outTok:   number;
    usd:      number;
    [property: string]: unknown;
}

export interface AgentsListResult {
    agents:  AgentElement[];
    lastSeq: number;
    [property: string]: unknown;
}

export interface AgentElement {
    agentId: string;
    branch?: null | string;
    cwd:     string;
    hasPid:  boolean;
    /**
     * RFC 3339 UTC timestamp.
     */
    lastActivity:     string;
    origin:           AgentOrigin;
    pendingApprovals: number;
    queuedMessages:   number;
    repoRoot?:        null | string;
    sessionId?:       null | string;
    state:            AgentState;
    title:            string;
    usage?:           null | UsageObject;
    worktreePath?:    null | string;
    [property: string]: unknown;
}

/**
 * Token and cost accounting attached to an event.
 */
export interface UsageObject {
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

export interface ApprovalsListResult {
    approvals: ApprovalsListResultSchema[];
    [property: string]: unknown;
}

export interface ApprovalsListResultSchema {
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
 * Contents of the discovery file `~/.helm/daemon.json` (mode 0600).
 */
export interface DaemonInfo {
    pid:     number;
    port:    number;
    token:   string;
    version: string;
    [property: string]: unknown;
}

export interface DispatchContext {
    branch?:      null | string;
    diagnostics?: DiagnosticElement[];
    file?:        null | string;
    selection?:   null | SelectionObject;
    [property: string]: unknown;
}

export interface DiagnosticElement {
    line:     number;
    message:  string;
    severity: string;
    [property: string]: unknown;
}

export interface SelectionObject {
    endLine:   number;
    startLine: number;
    text:      string;
    [property: string]: unknown;
}

export interface DispatchParams {
    context?:                null | ContextObject;
    cwd:                     string;
    finishAfterFirstResult?: boolean;
    model?:                  null | string;
    prompt:                  string;
    provider?:               string;
    resumeSessionId?:        null | string;
    worktree?:               boolean;
    [property: string]: unknown;
}

export interface ContextObject {
    branch?:      null | string;
    diagnostics?: DiagnosticObject[];
    file?:        null | string;
    selection?:   null | ContextSelection;
    [property: string]: unknown;
}

export interface DiagnosticObject {
    line:     number;
    message:  string;
    severity: string;
    [property: string]: unknown;
}

export interface ContextSelection {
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
 * Normalized agent event (`helm.event.v1`). Every agent action is one of these,
 * appended to the event log.
 */
export interface Event {
    agentId:  string;
    kind:     Kind;
    model?:   null | string;
    payload?: unknown;
    provider: string;
    seq:      number;
    taskId?:  null | string;
    /**
     * RFC 3339 UTC timestamp, e.g. `2026-01-01T00:00:00Z`.
     */
    ts:     string;
    usage?: null | EventSchema;
    v:      number;
    [property: string]: unknown;
}

export type Kind = "session.started" | "message.delta" | "reasoning.delta" | "tool_call.requested" | "tool_call.approved" | "tool_call.denied" | "tool_call.completed" | "file_edit.proposed" | "usage" | "state" | "error" | "approval.requested" | "approval.resolved" | "message.user" | "message.injected" | "turn.completed" | "session.ended";

/**
 * Token and cost accounting attached to an event.
 */
export interface EventSchema {
    cacheTok: number;
    inTok:    number;
    outTok:   number;
    usd:      number;
    [property: string]: unknown;
}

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
    claudePid?:   number | null;
    event:        string;
    helmAgentId?: null | string;
    payload:      unknown;
    [property: string]: unknown;
}

export interface HookReportResult {
    output?: unknown;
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
    text: string;
    [property: string]: unknown;
}

export interface RPCNotification {
    jsonrpc: string;
    method:  string;
    params:  unknown;
    [property: string]: unknown;
}

export interface RPCRequest {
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
export interface RPCResponse {
    error?: null | RPCResponseSchema;
    /**
     * JSON-RPC id: a number, a string, or null (any JSON value in the schema for codegen).
     */
    id?:     unknown;
    jsonrpc: string;
    result?: unknown;
    [property: string]: unknown;
}

export interface RPCResponseSchema {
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
     * Read-only: `true` when the hooks plugin is available, so Helm-run agents can ask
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
 * Result is the empty object `{}`.
 */
export interface WorktreeRemoveParams {
    agentId: string;
    force?:  boolean;
    [property: string]: unknown;
}
