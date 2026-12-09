//! Subvisor wire protocol (PLAN.md §4).
//!
//! These Rust types are the single source of truth. `cargo run -p subvisor-protocol
//! --bin export-schema` writes JSON Schemas to `protocol/schemas/`, from which
//! the Kotlin (plugin) and TypeScript (web, VS Code) types are generated.
//! Never hand-edit the generated files.

pub mod payloads;
pub mod rpc;

use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use schemars::generate::SchemaSettings;
use schemars::{JsonSchema, Schema, json_schema};
use serde::{Deserialize, Serialize};

pub use payloads::*;
pub use rpc::{
    AgentIdParams, AgentResult, AgentStateResult, AgentSummary, AgentsListResult, Approval,
    ApprovalRespondParams, ApprovalsListResult, Diagnostic, DispatchContext, DispatchParams,
    DispatchResult, HelloParams, HelloResult, HookReportParams, HookReportResult, HookWaitParams,
    InjectDelivery, InjectParams, InjectResult, KillParams, KillResult, RequestId, RpcError,
    RpcNotification, RpcRequest, RpcResponse, Selection, Settings, SubscribeParams, TakeOverParams,
    TakeOverResult, UnconnectedSession, UnconnectedSessionsResult, WorktreeRemoveParams,
};

/// Major protocol version carried in every event's `v` field.
pub const PROTOCOL_VERSION: u32 = 1;

/// Version of the Claude Code hooks template (`hooks.json`) Subvisor installs.
/// Each hook command passes it as `subvisor hook <Event> --template <n>`, and
/// `subvisor hook` forwards it in `HookReportParams.hooksTemplate`. Version 2
/// (M2a) added `SubagentStart`/`SubagentStop` and the long `PreToolUse`
/// timeout; M1's template passed none.
pub const HOOKS_TEMPLATE_VERSION: u32 = 2;

/// Normalized agent event (`subvisor.event.v1`). Every agent action is one of these,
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
    #[serde(rename = "subagent.started")]
    SubagentStarted,
    #[serde(rename = "subagent.result")]
    SubagentResult,
    #[serde(rename = "pause.requested")]
    PauseRequested,
    #[serde(rename = "pause.released")]
    PauseReleased,
}

/// Who owns the Claude Code process: Subvisor spawned it, or the user runs it in a terminal.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum AgentOrigin {
    #[default]
    Subvisor,
    Terminal,
}

/// Whether an agent is a top-level Claude Code session or one of its subagents.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum AgentKind {
    #[default]
    Session,
    Subagent,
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

/// Contents of the discovery file `~/.subvisor/daemon.json` (mode 0600).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DaemonInfo {
    pub port: u16,
    pub token: String,
    pub pid: u32,
    pub version: String,
}

/// File name of the bundled schema in `protocol/schemas/`.
pub const SCHEMA_FILE: &str = "subvisor-protocol.schema.json";

/// Every exported type, as one JSON Schema bundle: each type is a `$defs` entry
/// named after the Rust type, and types that use another type `$ref` it.
///
/// One bundle (rather than one file per type, each with its own copy of the
/// types it uses) lets the code generators emit exactly one type per Rust type.
pub fn schema() -> Schema {
    let mut generator = SchemaSettings::default().into_generator();
    macro_rules! export {
        ($($ty:ty),* $(,)?) => { $( generator.subschema_for::<$ty>(); )* };
    }
    export!(
        Event,
        EventKind,
        Usage,
        AgentState,
        AgentOrigin,
        AgentKind,
        DaemonInfo,
        // JSON-RPC envelope and method params/results.
        RpcRequest,
        RpcResponse,
        RpcError,
        RpcNotification,
        HelloParams,
        HelloResult,
        DispatchParams,
        DispatchContext,
        Selection,
        Diagnostic,
        DispatchResult,
        KillParams,
        KillResult,
        SubscribeParams,
        AgentSummary,
        AgentsListResult,
        Approval,
        ApprovalsListResult,
        InjectDelivery,
        InjectParams,
        InjectResult,
        AgentIdParams,
        AgentStateResult,
        TakeOverParams,
        TakeOverResult,
        ApprovalRespondParams,
        WorktreeRemoveParams,
        HookReportParams,
        HookReportResult,
        HookWaitParams,
        AgentResult,
        UnconnectedSession,
        UnconnectedSessionsResult,
        Settings,
        // Event payloads.
        StatePayload,
        TextDeltaPayload,
        SessionStartedPayload,
        Risk,
        ToolCallPayload,
        ToolResultPayload,
        ErrorPayload,
        ApprovalRequestedPayload,
        ApprovalDecision,
        ApprovalResolver,
        ApprovalResolvedPayload,
        MessagePayload,
        TurnCompletedPayload,
        SessionEndedPayload,
        SubagentStartedPayload,
        SubagentResultPayload,
        PauseRequestedPayload,
        PauseReleasedPayload,
    );
    let meta_schema = generator.settings().meta_schema.clone();
    let definitions = generator.take_definitions(true);
    json_schema!({
        "$schema": meta_schema,
        "title": "SubvisorProtocol",
        "description": "Subvisor wire protocol. Every type is a `$defs` entry; generate code from `#/$defs/<Name>`.",
        "$defs": definitions,
    })
}

/// `<repo>/protocol`, resolved from this crate's location.
pub fn protocol_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../protocol")
}

/// Render a schema exactly as it is written to disk.
pub fn render(schema: &Schema) -> anyhow::Result<String> {
    Ok(serde_json::to_string_pretty(schema)? + "\n")
}
