//! Helm wire protocol (PLAN.md §4).
//!
//! These Rust types are the single source of truth. `cargo run -p helm-protocol
//! --bin export-schema` writes JSON Schemas to `protocol/schemas/`, from which
//! the Kotlin (plugin) and TypeScript (web, VS Code) types are generated.
//! Never hand-edit the generated files.

pub mod payloads;
pub mod rpc;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use schemars::{JsonSchema, Schema, schema_for};
use serde::{Deserialize, Serialize};

pub use payloads::*;
pub use rpc::{
    AgentIdParams, AgentStateResult, AgentSummary, AgentsListResult, Approval,
    ApprovalRespondParams, ApprovalsListResult, Diagnostic, DispatchContext, DispatchParams,
    DispatchResult, HelloParams, HelloResult, HookReportParams, HookReportResult, InjectDelivery,
    InjectParams, InjectResult, KillParams, KillResult, RequestId, RpcError, RpcNotification,
    RpcRequest, RpcResponse, Selection, Settings, SubscribeParams, TakeOverParams, TakeOverResult,
    WorktreeRemoveParams,
};

/// Major protocol version carried in every event's `v` field.
pub const PROTOCOL_VERSION: u32 = 1;

/// Normalized agent event (`helm.event.v1`). Every agent action is one of these,
/// appended to the event log.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Event {
    pub v: u32,
    pub seq: u64,
    /// RFC 3339 UTC timestamp, e.g. `2026-01-01T00:00:00Z`.
    #[schemars(with = "String")]
    pub ts: DateTime<Utc>,
    pub agent_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    pub provider: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub kind: EventKind,
    #[serde(default)]
    pub payload: serde_json::Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<Usage>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
pub enum EventKind {
    #[serde(rename = "session.started")]
    SessionStarted,
    #[serde(rename = "message.delta")]
    MessageDelta,
    #[serde(rename = "reasoning.delta")]
    ReasoningDelta,
    #[serde(rename = "tool_call.requested")]
    ToolCallRequested,
    #[serde(rename = "tool_call.approved")]
    ToolCallApproved,
    #[serde(rename = "tool_call.denied")]
    ToolCallDenied,
    #[serde(rename = "tool_call.completed")]
    ToolCallCompleted,
    #[serde(rename = "file_edit.proposed")]
    FileEditProposed,
    #[serde(rename = "usage")]
    Usage,
    #[serde(rename = "state")]
    State,
    #[serde(rename = "error")]
    Error,
    #[serde(rename = "approval.requested")]
    ApprovalRequested,
    #[serde(rename = "approval.resolved")]
    ApprovalResolved,
    #[serde(rename = "message.user")]
    MessageUser,
    #[serde(rename = "message.injected")]
    MessageInjected,
    #[serde(rename = "turn.completed")]
    TurnCompleted,
    #[serde(rename = "session.ended")]
    SessionEnded,
}

/// Who owns the Claude Code process: Helm spawned it, or the user runs it in a terminal.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum AgentOrigin {
    #[default]
    Helm,
    Terminal,
}

/// Token and cost accounting attached to an event.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Usage {
    pub in_tok: u64,
    pub out_tok: u64,
    pub cache_tok: u64,
    pub usd: f64,
}

/// Agent lifecycle state (PLAN.md §3.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum AgentState {
    Created,
    Running,
    AwaitingApproval,
    Paused,
    Completed,
    Failed,
    Killed,
    /// Waiting for the next user message (conversation turn finished).
    Idle,
    /// The session was closed (terminal session exited or was taken over).
    Ended,
}

impl AgentState {
    /// True once the agent can make no further progress.
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Completed | Self::Failed | Self::Killed | Self::Ended
        )
    }
}

/// Contents of the discovery file `~/.helm/daemon.json` (mode 0600).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DaemonInfo {
    pub port: u16,
    pub token: String,
    pub pid: u32,
    pub version: String,
}

/// All exported schemas, keyed by output file stem.
pub fn schemas() -> BTreeMap<&'static str, Schema> {
    BTreeMap::from([
        ("event", schema_for!(Event)),
        ("agent-state", schema_for!(AgentState)),
        ("daemon-info", schema_for!(DaemonInfo)),
        ("rpc-request", schema_for!(RpcRequest)),
        ("rpc-response", schema_for!(RpcResponse)),
        ("rpc-notification", schema_for!(RpcNotification)),
        ("hello-params", schema_for!(HelloParams)),
        ("hello-result", schema_for!(HelloResult)),
        ("dispatch-params", schema_for!(DispatchParams)),
        ("dispatch-result", schema_for!(DispatchResult)),
        ("kill-params", schema_for!(KillParams)),
        ("kill-result", schema_for!(KillResult)),
        ("subscribe-params", schema_for!(SubscribeParams)),
        ("state-payload", schema_for!(StatePayload)),
        ("text-delta-payload", schema_for!(TextDeltaPayload)),
        (
            "session-started-payload",
            schema_for!(SessionStartedPayload),
        ),
        ("tool-call-payload", schema_for!(ToolCallPayload)),
        ("tool-result-payload", schema_for!(ToolResultPayload)),
        ("error-payload", schema_for!(ErrorPayload)),
        ("agent-origin", schema_for!(AgentOrigin)),
        ("approval-decision", schema_for!(ApprovalDecision)),
        ("approval-resolver", schema_for!(ApprovalResolver)),
        ("inject-delivery", schema_for!(InjectDelivery)),
        (
            "approval-requested-payload",
            schema_for!(ApprovalRequestedPayload),
        ),
        (
            "approval-resolved-payload",
            schema_for!(ApprovalResolvedPayload),
        ),
        ("message-payload", schema_for!(MessagePayload)),
        ("turn-completed-payload", schema_for!(TurnCompletedPayload)),
        ("session-ended-payload", schema_for!(SessionEndedPayload)),
        ("dispatch-context", schema_for!(DispatchContext)),
        ("agent-summary", schema_for!(AgentSummary)),
        ("agents-list-result", schema_for!(AgentsListResult)),
        ("approval", schema_for!(Approval)),
        ("approvals-list-result", schema_for!(ApprovalsListResult)),
        ("inject-params", schema_for!(InjectParams)),
        ("inject-result", schema_for!(InjectResult)),
        ("agent-id-params", schema_for!(AgentIdParams)),
        ("agent-state-result", schema_for!(AgentStateResult)),
        ("take-over-params", schema_for!(TakeOverParams)),
        ("take-over-result", schema_for!(TakeOverResult)),
        (
            "approval-respond-params",
            schema_for!(ApprovalRespondParams),
        ),
        ("worktree-remove-params", schema_for!(WorktreeRemoveParams)),
        ("hook-report-params", schema_for!(HookReportParams)),
        ("hook-report-result", schema_for!(HookReportResult)),
        ("settings", schema_for!(Settings)),
    ])
}

/// `<repo>/protocol`, resolved from this crate's location.
pub fn protocol_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../protocol")
}

/// Render a schema exactly as it is written to disk.
pub fn render(schema: &Schema) -> anyhow::Result<String> {
    Ok(serde_json::to_string_pretty(schema)? + "\n")
}
