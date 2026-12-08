//! JSON-RPC 2.0 envelope and M0 method params/results.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{AgentKind, AgentOrigin, AgentState, ApprovalDecision, Usage};

/// JSON-RPC request id: number or string.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum RequestId {
    Num(i64),
    Str(String),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RpcRequest {
    pub jsonrpc: String,
    /// JSON-RPC id: a number or a string (any JSON value in the schema for codegen).
    #[schemars(with = "serde_json::Value")]
    pub id: RequestId,
    pub method: String,
    #[serde(default)]
    pub params: Value,
}

/// Response envelope. `id` is always emitted (`null` when the request id is unknown).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RpcResponse {
    pub jsonrpc: String,
    /// JSON-RPC id: a number, a string, or null (any JSON value in the schema for codegen).
    #[schemars(with = "Option<serde_json::Value>")]
    pub id: Option<RequestId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<RpcError>,
}

impl RpcResponse {
    pub fn ok(id: RequestId, result: Value) -> Self {
        Self {
            jsonrpc: "2.0".into(),
            id: Some(id),
            result: Some(result),
            error: None,
        }
    }

    pub fn err(id: Option<RequestId>, error: RpcError) -> Self {
        Self {
            jsonrpc: "2.0".into(),
            id,
            result: None,
            error: Some(error),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RpcError {
    pub code: i32,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RpcNotification {
    pub jsonrpc: String,
    pub method: String,
    pub params: Value,
}

/// JSON-RPC error codes (standard and Helm-specific).
pub mod codes {
    pub const PARSE_ERROR: i32 = -32700;
    pub const INVALID_REQUEST: i32 = -32600;
    pub const METHOD_NOT_FOUND: i32 = -32601;
    pub const INVALID_PARAMS: i32 = -32602;
    pub const INTERNAL_ERROR: i32 = -32603;
    pub const AGENT_NOT_FOUND: i32 = -32001;
    pub const AGENT_NOT_RUNNING: i32 = -32002;
    pub const UNKNOWN_PROVIDER: i32 = -32003;
    pub const PROTOCOL_MISMATCH: i32 = -32004;
    pub const HELLO_REQUIRED: i32 = -32005;
    pub const INVALID_CWD: i32 = -32006;
    pub const APPROVAL_NOT_FOUND: i32 = -32007;
    pub const APPROVAL_RESOLVED: i32 = -32008;
    pub const NOT_SUPPORTED_FOR_ORIGIN: i32 = -32009;
    pub const NO_PROCESS: i32 = -32010;
    pub const TAKEOVER_FAILED: i32 = -32011;
    pub const WORKTREE_ERROR: i32 = -32012;
    pub const NOT_A_REPO: i32 = -32013;
    /// `agent.endSession`: the process outlived SIGINT and SIGTERM
    /// (`agent.takeOver` reports it as `TAKEOVER_FAILED`).
    pub const PROCESS_DID_NOT_EXIT: i32 = -32014;
    /// `agent.inject`: too many undelivered messages for this agent.
    pub const INBOX_FULL: i32 = -32015;
    /// The method does not apply to this kind of agent (e.g. `agent.inject` on a subagent).
    pub const NOT_SUPPORTED_FOR_KIND: i32 = -32016;
    /// `agent.result`: the subagent has produced no result yet.
    pub const NO_RESULT: i32 = -32017;
}

/// Method names.
pub mod methods {
    pub const SESSION_HELLO: &str = "session.hello";
    pub const TASK_DISPATCH: &str = "task.dispatch";
    pub const AGENT_KILL: &str = "agent.kill";
    pub const EVENTS_SUBSCRIBE: &str = "events.subscribe";
    pub const EVENT: &str = "event";
    pub const AGENTS_LIST: &str = "agents.list";
    pub const AGENT_INJECT: &str = "agent.inject";
    pub const AGENT_STOP: &str = "agent.stop";
    pub const AGENT_END_SESSION: &str = "agent.endSession";
    pub const AGENT_FINISH: &str = "agent.finish";
    pub const AGENT_TAKE_OVER: &str = "agent.takeOver";
    pub const APPROVAL_RESPOND: &str = "approval.respond";
    pub const APPROVALS_LIST: &str = "approvals.list";
    pub const WORKTREE_REMOVE: &str = "worktree.remove";
    pub const HOOK_REPORT: &str = "hook.report";
    pub const AGENT_PAUSE: &str = "agent.pause";
    pub const AGENT_RESUME: &str = "agent.resume";
    pub const AGENT_RESULT: &str = "agent.result";
    pub const SESSIONS_UNCONNECTED: &str = "sessions.unconnected";
    pub const HOOK_WAIT: &str = "hook.wait";
    pub const SETTINGS_GET: &str = "settings.get";
    pub const SETTINGS_SET: &str = "settings.set";
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct HelloParams {
    pub client: String,
    pub protocol: u32,
    #[serde(default)]
    pub approvals: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct HelloResult {
    pub daemon_version: String,
    pub protocol: u32,
}

fn default_provider() -> String {
    "claude-code".into()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DispatchParams {
    pub prompt: String,
    #[serde(default = "default_provider")]
    pub provider: String,
    #[serde(default)]
    pub model: Option<String>,
    pub cwd: String,
    #[serde(default)]
    pub context: Option<DispatchContext>,
    #[serde(default)]
    pub worktree: bool,
    #[serde(default)]
    pub finish_after_first_result: bool,
    #[serde(default)]
    pub resume_session_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DispatchContext {
    #[serde(default)]
    pub file: Option<String>,
    #[serde(default)]
    pub selection: Option<Selection>,
    #[serde(default)]
    pub diagnostics: Vec<Diagnostic>,
    #[serde(default)]
    pub branch: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Selection {
    pub start_line: u32,
    pub end_line: u32,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Diagnostic {
    pub severity: String,
    pub line: u32,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DispatchResult {
    pub task_id: String,
    pub agent_id: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KillParams {
    pub agent_id: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KillResult {
    pub state: AgentState,
}

/// Result of `events.subscribe` is the empty object `{}`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SubscribeParams {
    #[serde(default)]
    pub agent_id: Option<String>,
    #[serde(default)]
    pub after_seq: u64,
}

/// Fields at their default are omitted from the wire; clients treat absence as the default.
fn is_default<T: Default + PartialEq>(v: &T) -> bool {
    *v == T::default()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AgentSummary {
    pub agent_id: String,
    pub origin: AgentOrigin,
    pub state: AgentState,
    pub title: String,
    pub cwd: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_root: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    pub has_pid: bool,
    pub pending_approvals: u32,
    pub queued_messages: u32,
    /// RFC 3339 UTC timestamp.
    pub last_activity: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<Usage>,
    #[serde(default, skip_serializing_if = "is_default")]
    pub kind: AgentKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagent_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "is_default")]
    pub tool_calls: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_tool: Option<String>,
    /// RFC 3339 UTC timestamp.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<String>,
    #[serde(default, skip_serializing_if = "is_default")]
    pub background: bool,
    #[serde(default, skip_serializing_if = "is_default")]
    pub pausing: bool,
    /// RFC 3339 UTC timestamp.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pause_deadline: Option<String>,
    #[serde(default, skip_serializing_if = "is_default")]
    pub result_available: bool,
    #[serde(default, skip_serializing_if = "is_default")]
    pub running_subagents: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AgentsListResult {
    pub agents: Vec<AgentSummary>,
    pub last_seq: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Approval {
    pub approval_id: String,
    pub agent_id: String,
    pub tool_name: String,
    pub tool_input: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_path: Option<String>,
    pub origin: AgentOrigin,
    /// RFC 3339 UTC timestamp.
    pub requested_at: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ApprovalsListResult {
    pub approvals: Vec<Approval>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum InjectDelivery {
    Now,
    Queued,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct InjectParams {
    pub agent_id: String,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct InjectResult {
    pub delivered: InjectDelivery,
}

/// Params for `agent.stop`, `agent.endSession` and `agent.finish`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AgentIdParams {
    pub agent_id: String,
}

/// Result of `agent.stop`, `agent.endSession` and `agent.finish`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AgentStateResult {
    pub state: AgentState,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct TakeOverParams {
    pub agent_id: String,
    #[serde(default)]
    pub message: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct TakeOverResult {
    pub new_agent_id: String,
}

/// `decision` must be `allow` or `deny`; `none` is rejected with `INVALID_PARAMS`.
/// The result is the empty object `{}`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ApprovalRespondParams {
    pub approval_id: String,
    pub decision: ApprovalDecision,
    #[serde(default)]
    pub message: Option<String>,
}

/// Result is the empty object `{}`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct WorktreeRemoveParams {
    pub agent_id: String,
    #[serde(default)]
    pub force: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct HookReportParams {
    pub event: String,
    pub payload: Value,
    #[serde(default)]
    pub helm_agent_id: Option<String>,
    #[serde(default)]
    pub claude_pid: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct HookReportResult {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<Value>,
    /// Set when the hook must wait: the client calls `hook.wait` with this hold id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hold: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct HookWaitParams {
    pub hold_id: String,
}

/// Result of `agent.result`. `status` is `completed`, `stopped` or `failed`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AgentResult {
    pub text: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transcript_path: Option<String>,
}

/// A Claude Code process running in a terminal that Helm has no hook connection to.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct UnconnectedSession {
    pub pid: u32,
    pub cwd: String,
    /// RFC 3339 UTC timestamp.
    pub started_at: String,
}

/// Result of `sessions.unconnected` (which takes no params).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct UnconnectedSessionsResult {
    pub sessions: Vec<UnconnectedSession>,
}

/// Params and result of `settings.set`; result of `settings.get` (which takes `{}`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Settings {
    pub terminal_approval_timeout_secs: u32,
    /// Read-only: `true` when the hooks plugin is available, so Helm-run agents can ask
    /// for approvals. Ignored by `settings.set`.
    #[serde(default)]
    pub approvals_available: bool,
}
