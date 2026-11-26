// GENERATED — do not edit. Source: daemon/crates/helm-protocol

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

export interface DispatchParams {
    cwd:       string;
    model?:    null | string;
    prompt:    string;
    provider?: string;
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
    ts:       Date;
    usage?:   null | EventSchema;
    v:        number;
    [property: string]: unknown;
}

export type Kind = "session.started" | "message.delta" | "reasoning.delta" | "tool_call.requested" | "tool_call.approved" | "tool_call.denied" | "tool_call.completed" | "file_edit.proposed" | "usage" | "state" | "error";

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
    client:   string;
    protocol: number;
    [property: string]: unknown;
}

export interface HelloResult {
    daemonVersion: string;
    protocol:      number;
    [property: string]: unknown;
}

export interface KillParams {
    agentId: string;
    [property: string]: unknown;
}

export interface KillResult {
    state: AgentState;
    [property: string]: unknown;
}

/**
 * Agent lifecycle state (PLAN.md §3.2).
 */
export type AgentState = "created" | "running" | "awaitingApproval" | "paused" | "completed" | "failed" | "killed";

export interface RPCNotification {
    jsonrpc: string;
    method:  string;
    params:  unknown;
    [property: string]: unknown;
}

export interface RPCRequest {
    id:      number | string;
    jsonrpc: string;
    method:  string;
    params?: unknown;
    [property: string]: unknown;
}

/**
 * Response envelope. `id` is always emitted (`null` when the request id is unknown).
 */
export interface RPCResponse {
    error?:  null | RPCResponseSchema;
    id?:     number | null | string;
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

export interface SessionStartedPayload {
    cliVersion?: null | string;
    cwd:         string;
    model?:      null | string;
    sessionId:   string;
    tools:       string[];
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
