//! Provider adapters: Anthropic, OpenAI, Gemini (own loop) and Claude Code, Gemini CLI, Codex (wrapped).
//!
//! This crate defines the [`Adapter`] seam every provider implements. Adapters
//! emit `session.started`, `message.delta`, `reasoning.delta`, `tool_call.*`,
//! `usage` and `turn.completed` events; they never emit `state` (the supervisor
//! owns state). A run is a conversation: the first user message is
//! [`RunContext::prompt`], later ones arrive on [`RunContext::inbox`]. On
//! cancellation adapters return `Err(AdapterError::Cancelled)` once the agent
//! has stopped.

pub mod claude_code;
pub mod fake;

use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::Value;
use subvisor_protocol::{EventKind, Usage};
use tokio_util::sync::CancellationToken;

/// Receives events produced by an adapter.
#[async_trait]
pub trait EventSink: Send + Sync {
    async fn emit(
        &self,
        kind: EventKind,
        payload: Value,
        usage: Option<Usage>,
    ) -> anyhow::Result<()>;

    /// A `turn.completed` event for a turn that answered `messages` user
    /// messages. Claude Code can fold a message sent mid-turn into the current
    /// turn, so one turn may answer several messages, or none (ADR-0003
    /// finding 4b). The default emits it as an ordinary event, which the
    /// supervisor counts as one message.
    async fn turn_completed(&self, payload: Value, messages: u32) -> anyhow::Result<()> {
        let _ = messages;
        self.emit(EventKind::TurnCompleted, payload, None).await
    }

    /// The number of background tasks (e.g. background subagents) still
    /// running changed to `n`. Claude Code keeps working while they run, and
    /// hands each result back in a turn of its own (ADR-0003 finding 9c).
    /// The default ignores it.
    async fn background_tasks(&self, n: usize) {
        let _ = n;
    }

    /// Background task `task_id` (for a subagent, Claude's `agent_id`)
    /// ended with `status` (`completed`, or another status) and `summary`.
    /// The default ignores it.
    async fn task_notification(&self, task_id: &str, status: &str, summary: &str) {
        let _ = (task_id, status, summary);
    }
}

/// Input the supervisor sends to a running adapter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdapterInput {
    /// The next user message of the conversation.
    Message(String),
    /// No more messages: finish the current turn and end the run. A closed
    /// inbox means the same.
    Finish,
}

/// Everything an adapter needs to run one agent session.
pub struct RunContext {
    pub agent_id: String,
    /// The first user message.
    pub prompt: String,
    pub model: Option<String>,
    pub cwd: PathBuf,
    pub sink: Arc<dyn EventSink>,
    pub cancel: CancellationToken,
    /// Later user messages and `Finish`.
    pub inbox: tokio::sync::mpsc::Receiver<AdapterInput>,
    /// Continue this provider session instead of starting a new one.
    pub resume_session_id: Option<String>,
    /// Extra plugin directory (Claude Code `--plugin-dir`), e.g. Subvisor's hooks.
    pub plugin_dir: Option<PathBuf>,
    /// End the run after the first result, as if `Finish` had been sent then
    /// (`subvisor run`'s one-shot behaviour).
    pub finish_after_first_result: bool,
}

/// A provider integration.
#[async_trait]
pub trait Adapter: Send + Sync {
    fn provider(&self) -> &'static str;
    async fn run(&self, ctx: RunContext) -> Result<(), AdapterError>;
}

#[derive(Debug, thiserror::Error)]
pub enum AdapterError {
    #[error("cancelled")]
    Cancelled,
    #[error("{0}")]
    Unavailable(String),
    /// `stderr_tail` is deliberately not in `Display`; the supervisor appends it.
    #[error("agent process exited (code {})", exit_code.map_or_else(|| "unknown".to_string(), |c| c.to_string()))]
    Process {
        exit_code: Option<i32>,
        stderr_tail: String,
    },
    #[error("agent reported an error: {0}")]
    Agent(String),
    #[error("protocol error: {0}")]
    Protocol(String),
    #[error("internal error: {0}")]
    Internal(#[source] anyhow::Error),
}

impl From<anyhow::Error> for AdapterError {
    fn from(e: anyhow::Error) -> Self {
        Self::Internal(e)
    }
}

impl AdapterError {
    /// Stable machine-readable code.
    pub fn code(&self) -> &'static str {
        match self {
            Self::Cancelled => "cancelled",
            Self::Unavailable(_) => "unavailable",
            Self::Process { .. } => "process",
            Self::Agent(_) => "agent",
            Self::Protocol(_) => "protocol",
            Self::Internal(_) => "internal",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_codes_and_display() {
        assert_eq!(AdapterError::Cancelled.code(), "cancelled");
        let p = AdapterError::Process {
            exit_code: None,
            stderr_tail: "boom".into(),
        };
        assert_eq!(p.code(), "process");
        assert_eq!(p.to_string(), "agent process exited (code unknown)");
        let p = AdapterError::Process {
            exit_code: Some(2),
            stderr_tail: String::new(),
        };
        assert_eq!(p.to_string(), "agent process exited (code 2)");
        assert_eq!(
            AdapterError::Agent("x".into()).to_string(),
            "agent reported an error: x"
        );
        assert_eq!(
            AdapterError::Protocol("y".into()).to_string(),
            "protocol error: y"
        );
        assert_eq!(AdapterError::Unavailable("z".into()).to_string(), "z");
        assert_eq!(
            AdapterError::from(anyhow::anyhow!("e")).to_string(),
            "internal error: e"
        );
    }
}
