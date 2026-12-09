//! Subagents of terminal sessions and Subvisor-run agents (spec §5.1, §5.3):
//! each Claude Code subagent a session starts with its Agent/Task tool is an
//! agent of its own, `sub_<Claude's agent_id>`, with its own event log. A
//! Subvisor-run agent's hooks reach here with the Subvisor agent as the session.
//!
//! A subagent is linked to the Agent call that started it:
//! - a background call's `PostToolUse` names it (`tool_response.agentId`);
//! - otherwise `SubagentStart` takes the session's pending call whose
//!   `tool_use_id` is the `toolUseId` in the subagent's `.meta.json`, or, with
//!   no readable `.meta.json`, the oldest pending call.
//!
//! A hook from a subagent Subvisor never saw start (the daemon started mid-run, or
//! `SubagentStart` was missed) registers it on the spot, linked only through
//! `.meta.json` or a background launch: by then, order says nothing.
//!
//! A subagent always ends (spec §5.3):
//! - `SubagentStop`: `completed` (`killed` if the developer stopped it);
//! - its foreground Agent call returns, or a handback turn (for a Subvisor-run
//!   agent, its stream's `task_notification`) reports a status other than
//!   `completed`, with no `SubagentStop`: `failed`;
//! - its session ends: `ended`, reason `"session ended"`;
//! - [`SupervisorConfig::stale_after`] passes with no hook from it and no
//!   hook or event of its session, a sibling's hooks included (checked every
//!   [`SupervisorConfig::sweep_every`]), unless the developer has it in hand
//!   (pausing, held, or with an approval waiting in Subvisor): `ended`, reason
//!   `"no activity"`.
//!
//! Claude may continue a subagent after its `SubagentStop`. It keeps its
//! state, its calls are still logged on it, and each later `SubagentStop`
//! publishes a newer `subagent.result`.
//!
//! The registry is behind its own `std::sync::Mutex`, never held across an
//! await and never together with the supervisor's `agents` lock. State
//! changes are decided and published under `transitions`, like the sessions'.
//!
//! [`SupervisorConfig::stale_after`]: crate::supervisor::SupervisorConfig::stale_after
//! [`SupervisorConfig::sweep_every`]: crate::supervisor::SupervisorConfig::sweep_every

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, MutexGuard};
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde_json::Value;
use subvisor_protocol::payloads::{
    StatePayload, SubagentResultPayload, SubagentStartedPayload, ToolResultPayload,
};
use subvisor_protocol::rpc::{AgentResult, AgentSummary};
use subvisor_protocol::{AgentKind, AgentOrigin, AgentState, EventKind};
use subvisor_store::EventDraft;

use crate::holds::Control;
use crate::hooks::{tool_call, tool_output};
use crate::supervisor::{
    Supervisor, SupervisorError, TERMINAL_PROVIDER, ToolUse, title_of, valid_session_id,
};

/// A subagent's agent id is this plus Claude's `agent_id`.
pub const SUBAGENT_AGENT_PREFIX: &str = "sub_";
/// Tools that start a subagent: `Agent` (2.1.337) and `Task` (older).
const AGENT_TOOLS: [&str; 2] = ["Agent", "Task"];
/// `tool_input` keys tried, in order, for the summary in `current_tool`.
const SUMMARY_KEYS: [&str; 5] = ["command", "file_path", "pattern", "url", "description"];
/// Chars of Claude's `agent_id` in the fallback description.
const SHORT_ID_CHARS: usize = 7;
/// A `.meta.json` larger than this is not read.
const META_MAX_BYTES: u64 = 64 * 1024;
/// Events read per page when a result is read back from the store.
const STORE_PAGE: u32 = 1000;
const COMPLETED: &str = "completed";
/// `subagent.result.status` of a subagent the developer stopped.
const STOPPED: &str = "stopped";
/// `subagent.result.status` of a foreground call that returned without a stop.
const FAILED: &str = "failed";
/// A handback turn's prompt starts with this (finding 9c).
const HANDBACK_MARKER: &str = "<task-notification>";
/// Reasons a subagent is `ended`.
const SESSION_ENDED: &str = "session ended";
const NO_ACTIVITY: &str = "no activity";

/// The agent id of Claude's subagent `claude_agent_id`, if that is a valid id.
pub(crate) fn subagent_id(claude_agent_id: &str) -> Option<String> {
    valid_session_id(claude_agent_id).then(|| format!("{SUBAGENT_AGENT_PREFIX}{claude_agent_id}"))
}

/// Whether a call of tool `name` starts a subagent.
pub(crate) fn is_agent_tool(name: &str) -> bool {
    AGENT_TOOLS.contains(&name)
}

#[derive(Default)]
pub(crate) struct SubagentRegistry {
    subagents: HashMap<String, Subagent>,
    /// Agent/Task calls that have not started a subagent yet, per session
    /// agent id, oldest first.
    pending: HashMap<String, Vec<AgentCall>>,
    /// Background calls whose `PostToolUse` named their subagent before its
    /// `SubagentStart`, by Claude's agent id, with their session's agent id.
    launched: HashMap<String, (String, AgentCall)>,
}

impl SubagentRegistry {
    /// The call that started Claude's subagent `claude_id`: its background
    /// launch, else the pending call `.meta.json` names, else (`by_order`)
    /// the oldest pending call.
    fn take_call(
        &mut self,
        session: &str,
        claude_id: &str,
        meta_tool_use_id: Option<&str>,
        by_order: bool,
    ) -> Option<AgentCall> {
        if let Some((_, call)) = self.launched.remove(claude_id) {
            return Some(call);
        }
        let queue = self.pending.get_mut(session)?;
        let i = match meta_tool_use_id {
            Some(id) => queue
                .iter()
                .position(|c| c.tool_use_id.as_deref() == Some(id))?,
            None if by_order && !queue.is_empty() => 0,
            None => return None,
        };
        let call = queue.remove(i);
        if queue.is_empty() {
            self.pending.remove(session);
        }
        Some(call)
    }

    /// Remove and return the pending call `tool_use_id`, which has returned.
    fn settle_call(&mut self, session: &str, tool_use_id: Option<&str>) -> Option<AgentCall> {
        let id = tool_use_id?;
        let queue = self.pending.get_mut(session)?;
        let i = queue
            .iter()
            .position(|c| c.tool_use_id.as_deref() == Some(id))?;
        let call = queue.remove(i);
        if queue.is_empty() {
            self.pending.remove(session);
        }
        Some(call)
    }
}

/// An Agent/Task tool call, as its `PreToolUse` reported it.
struct AgentCall {
    tool_use_id: Option<String>,
    description: Option<String>,
    subagent_type: Option<String>,
    model: Option<String>,
    background: bool,
    /// Claude's agent id of the subagent that made the call; `None` for the
    /// session's main thread.
    caller: Option<String>,
}

impl AgentCall {
    fn new(tool: &ToolUse, caller: Option<&str>) -> Self {
        let text = |key: &str| {
            tool.input
                .get(key)
                .and_then(Value::as_str)
                .filter(|v| !v.is_empty())
                .map(str::to_string)
        };
        AgentCall {
            tool_use_id: tool.id.clone(),
            description: text("description"),
            subagent_type: text("subagent_type"),
            model: text("model"),
            background: tool
                .input
                .get("run_in_background")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            caller: caller.map(str::to_string),
        }
    }
}

/// One subagent of a session.
struct Subagent {
    session_agent_id: String,
    /// Its session's origin.
    origin: AgentOrigin,
    /// `tool_use_id` of the Agent/Task call that started it, if known.
    tool_use_id: Option<String>,
    parent_agent_id: String,
    state: AgentState,
    description: String,
    subagent_type: Option<String>,
    model: Option<String>,
    /// The session's cwd when the subagent started.
    cwd: String,
    tool_calls: u32,
    /// `<tool_name> <summary>` of the call in progress.
    current_tool: Option<String>,
    started_at: DateTime<Utc>,
    last_activity: DateTime<Utc>,
    background: bool,
    transcript_path: Option<String>,
    /// Redacted, as stored.
    result: Option<AgentResult>,
    /// Pause requested: the next `PreToolUse` is held (see [`crate::holds`]).
    pausing: bool,
    /// When the hold is released at the latest, while held.
    pause_deadline: Option<DateTime<Utc>>,
    /// Stop requested: every `PreToolUse` is denied, and `SubagentStop`
    /// records `killed`.
    stop_requested: bool,
}

/// What a subagent's `.meta.json` says.
#[derive(Default)]
struct Meta {
    tool_use_id: Option<String>,
    description: Option<String>,
    model: Option<String>,
}

fn str_field<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str).filter(|s| !s.is_empty())
}

/// `<transcript without .jsonl>/subagents/agent-<id>.<ext>`.
fn subagent_file(transcript: Option<&str>, claude_id: &str, ext: &str) -> Option<PathBuf> {
    let base = transcript?.strip_suffix(".jsonl")?;
    Some(
        Path::new(base)
            .join("subagents")
            .join(format!("agent-{claude_id}.{ext}")),
    )
}

/// Read `path` only if it resolves inside `root` (both canonicalized, so a
/// `..` or a symlink cannot lead out of it).
fn read_meta_file(root: &Path, path: &Path) -> Option<Meta> {
    let root = root.canonicalize().ok()?;
    let path = path.canonicalize().ok()?;
    if !path.starts_with(&root) {
        return None;
    }
    let file = std::fs::File::open(&path).ok()?;
    if file.metadata().ok()?.len() > META_MAX_BYTES {
        return None;
    }
    let v: Value = serde_json::from_reader(std::io::BufReader::new(file)).ok()?;
    let text = |key: &str| str_field(&v, key).map(str::to_string);
    Some(Meta {
        tool_use_id: text("toolUseId"),
        description: text("description"),
        model: text("model"),
    })
}

/// `<tool_name> <summary>`: the first non-empty of [`SUMMARY_KEYS`],
/// redacted, then cut to 80 chars (see [`title_of`]).
fn current_tool(tool: &ToolUse) -> String {
    let summary = SUMMARY_KEYS
        .iter()
        .find_map(|k| str_field(&tool.input, k))
        .map(title_of);
    match summary {
        Some(s) if !s.is_empty() => format!("{} {s}", tool.name),
        _ => tool.name.clone(),
    }
}

/// A background call's `tool_response` (`isAsync`, `status: async_launched`).
/// A foreground call's carries `agentId` too, once its subagent is done.
fn launched_in_background(response: &Value) -> bool {
    response.get("isAsync").and_then(Value::as_bool) == Some(true)
        || str_field(response, "status") == Some("async_launched")
}

/// A handback turn: Claude Code hands a background subagent's result to the
/// session in a prompt of its own.
pub(crate) struct Handback {
    /// The subagent's agent id (`<task-id>` is Claude's `agent_id`).
    pub(crate) agent_id: String,
    /// `<status>`: `completed`, or another status.
    status: String,
    /// `<result>`, else `<summary>`.
    text: String,
}

/// Whether `prompt` is a handback turn's.
pub(crate) fn is_handback(prompt: &str) -> bool {
    prompt.starts_with(HANDBACK_MARKER)
}

/// The text between the first `<tag>` and the first `</tag>` after it.
fn tag_text<'a>(text: &'a str, tag: &str) -> Option<&'a str> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = text.find(&open)? + open.len();
    let end = start + text.get(start..)?.find(&close)?;
    text.get(start..end).map(str::trim)
}

/// The text between the first `<tag>` and the last `</tag>` of `text`: for
/// free text (a result), which may itself hold the closing tag.
fn outer_tag_text<'a>(text: &'a str, tag: &str) -> Option<&'a str> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = text.find(&open)? + open.len();
    let end = text.rfind(&close)?;
    text.get(start..end).map(str::trim)
}

/// The handback a prompt carries (finding 9c): it starts with
/// `<task-notification>` and names a valid `<task-id>`.
pub(crate) fn handback(prompt: &str) -> Option<Handback> {
    if !is_handback(prompt) {
        return None;
    }
    let agent_id = subagent_id(tag_text(prompt, "task-id")?)?;
    Some(Handback {
        agent_id,
        status: tag_text(prompt, "status").unwrap_or_default().to_string(),
        text: outer_tag_text(prompt, "result")
            .or_else(|| outer_tag_text(prompt, "summary"))
            .unwrap_or_default()
            .to_string(),
    })
}

/// Start `sup`'s stale-subagent sweep, every [`SupervisorConfig::sweep_every`].
/// It holds the supervisor weakly, and stops on [`Supervisor::shutdown`] or
/// once the supervisor is dropped. Not started outside a Tokio runtime.
///
/// [`SupervisorConfig::sweep_every`]: crate::supervisor::SupervisorConfig::sweep_every
pub(crate) fn start_sweep(sup: &Arc<Supervisor>) {
    let Ok(rt) = tokio::runtime::Handle::try_current() else {
        return;
    };
    let weak = Arc::downgrade(sup);
    let every = sup.config.sweep_every.max(Duration::from_millis(1));
    let stop = sup.sweep_stop.clone();
    rt.spawn(async move {
        let mut tick = tokio::time::interval(every);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        // The first tick is immediate.
        tick.tick().await;
        loop {
            tokio::select! {
                () = stop.cancelled() => return,
                _ = tick.tick() => {}
            }
            let Some(sup) = weak.upgrade() else {
                return;
            };
            sup.end_stale_subagents().await;
        }
    });
}

fn to_value<T: serde::Serialize>(v: &T) -> Value {
    serde_json::to_value(v).unwrap_or(Value::Null)
}

fn rfc3339(t: &DateTime<Utc>) -> String {
    t.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

impl Supervisor {
    fn registry(&self) -> MutexGuard<'_, SubagentRegistry> {
        // Poisoning only means another thread panicked; the map is still usable.
        self.subagents.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// `PreToolUse` of a tool call in session `session_agent_id` (by
    /// subagent `caller`, if any): an Agent/Task call is pending until a
    /// subagent takes it or it returns.
    pub(crate) fn agent_call(&self, session_agent_id: &str, caller: Option<&str>, tool: &ToolUse) {
        if !is_agent_tool(&tool.name) {
            return;
        }
        self.registry()
            .pending
            .entry(session_agent_id.to_string())
            .or_default()
            .push(AgentCall::new(tool, caller));
    }

    /// `PostToolUse` (or `PermissionDenied`, with a null `response`) of an
    /// Agent/Task call: it is no longer pending. A background launch names
    /// its subagent, which is marked `background` (now, or at its
    /// `SubagentStart` if that comes later).
    pub(crate) fn agent_call_returned(
        &self,
        session_agent_id: &str,
        tool: &ToolUse,
        response: &Value,
    ) {
        if !is_agent_tool(&tool.name) {
            return;
        }
        let mut reg = self.registry();
        let call = reg.settle_call(session_agent_id, tool.id.as_deref());
        if !launched_in_background(response) {
            return;
        }
        let Some(claude_id) = str_field(response, "agentId") else {
            return;
        };
        let Some(sub_id) = subagent_id(claude_id) else {
            return;
        };
        match reg.subagents.get_mut(&sub_id) {
            Some(s) => s.background = true,
            None => {
                let mut call = call.unwrap_or_else(|| AgentCall::new(tool, None));
                call.background = true;
                reg.launched
                    .insert(claude_id.to_string(), (session_agent_id.to_string(), call));
            }
        }
    }

    /// `SubagentStart`: register the subagent, linked to its Agent call.
    pub(crate) async fn subagent_start(&self, session_agent_id: &str, payload: &Value) {
        self.register_subagent(session_agent_id, payload, true)
            .await;
    }

    /// Any other hook from a subagent: its agent id, registering it first if
    /// Subvisor never saw it start.
    pub(crate) async fn subagent_seen(
        &self,
        session_agent_id: &str,
        payload: &Value,
    ) -> Option<String> {
        self.register_subagent(session_agent_id, payload, false)
            .await
    }

    /// Register the subagent of hook `payload` (Claude's `agent_id`) unless
    /// known: `state running`, then `subagent.started`. Returns its agent id.
    async fn register_subagent(
        &self,
        session: &str,
        payload: &Value,
        by_order: bool,
    ) -> Option<String> {
        let claude_id = str_field(payload, "agent_id")?;
        let sub_id = subagent_id(claude_id)?;
        if self.registry().subagents.contains_key(&sub_id) {
            return Some(sub_id);
        }
        let transcript = str_field(payload, "transcript_path");
        let meta = match subagent_file(transcript, claude_id, "meta.json") {
            Some(path) => {
                let root = self.config.claude_projects_dir.clone();
                tokio::task::spawn_blocking(move || read_meta_file(&root, &path))
                    .await
                    .ok()
                    .flatten()
                    .unwrap_or_default()
            }
            None => Meta::default(),
        };
        // A subagent of a session Subvisor does not know is not registered.
        let (session_model, cwd, origin) = self.session_model_cwd(session)?;
        let _t = self.transitions.lock().await;
        let started = {
            let mut reg = self.registry();
            if reg.subagents.contains_key(&sub_id) {
                return Some(sub_id);
            }
            let call = reg.take_call(session, claude_id, meta.tool_use_id.as_deref(), by_order);
            let call = call.as_ref();
            let description = meta
                .description
                .or_else(|| call.and_then(|c| c.description.clone()))
                .map_or_else(
                    || {
                        let short: String = claude_id.chars().take(SHORT_ID_CHARS).collect();
                        format!("Subagent {short}")
                    },
                    |d| title_of(&d),
                );
            let parent = call
                .and_then(|c| c.caller.as_deref())
                .and_then(subagent_id)
                .unwrap_or_else(|| session.to_string());
            let subagent_type = call
                .and_then(|c| c.subagent_type.clone())
                .or_else(|| str_field(payload, "agent_type").map(str::to_string));
            let model = meta
                .model
                .or_else(|| call.and_then(|c| c.model.clone()))
                .or(session_model);
            let transcript_path = subagent_file(transcript, claude_id, "jsonl")
                .map(|p| p.to_string_lossy().into_owned());
            let background = call.is_some_and(|c| c.background);
            let restored = self.holds.take_restored(&sub_id);
            let now = Utc::now();
            reg.subagents.insert(
                sub_id.clone(),
                Subagent {
                    session_agent_id: session.to_string(),
                    origin,
                    tool_use_id: call.and_then(|c| c.tool_use_id.clone()),
                    parent_agent_id: parent.clone(),
                    state: AgentState::Running,
                    description: description.clone(),
                    subagent_type: subagent_type.clone(),
                    model: model.clone(),
                    cwd,
                    tool_calls: 0,
                    current_tool: None,
                    started_at: now,
                    last_activity: now,
                    background,
                    transcript_path: transcript_path.clone(),
                    result: None,
                    // A pause from before a daemon restart holds on.
                    pausing: restored.is_some(),
                    pause_deadline: restored,
                    stop_requested: false,
                },
            );
            SubagentStartedPayload {
                parent_agent_id: parent,
                session_agent_id: session.to_string(),
                claude_agent_id: claude_id.to_string(),
                subagent_type,
                description,
                model,
                background,
                tool_use_id: call.and_then(|c| c.tool_use_id.clone()),
                transcript_path,
            }
        };
        let running = StatePayload {
            state: AgentState::Running,
            reason: None,
        };
        self.publish_subagent(&sub_id, EventKind::State, to_value(&running))
            .await;
        self.publish_subagent(&sub_id, EventKind::SubagentStarted, to_value(&started))
            .await;
        Some(sub_id)
    }

    /// A tool hook from subagent `sub_id`: `tool_call.requested` (one more
    /// tool call, now in progress), `tool_call.completed` or
    /// `tool_call.denied`, logged on the subagent.
    pub(crate) async fn subagent_tool(
        &self,
        session_agent_id: &str,
        sub_id: &str,
        kind: EventKind,
        tool: &ToolUse,
        response: Option<&Value>,
    ) {
        let payload = if kind == EventKind::ToolCallCompleted {
            to_value(&ToolResultPayload {
                call_id: tool.id.clone().unwrap_or_default(),
                tool: tool.name.clone(),
                ok: true,
                output: tool_output(response),
            })
        } else {
            tool_call(tool)
        };
        {
            let mut reg = self.registry();
            let Some(s) = reg
                .subagents
                .get_mut(sub_id)
                .filter(|s| s.session_agent_id == session_agent_id)
            else {
                return;
            };
            if kind == EventKind::ToolCallRequested {
                s.tool_calls += 1;
                s.current_tool = Some(current_tool(tool));
            } else {
                s.current_tool = None;
            }
        }
        self.publish_subagent(sub_id, kind, payload).await;
    }

    /// `SubagentStop`: `subagent.result` (the last assistant message,
    /// redacted), then `state completed`, or, for a subagent the developer
    /// stopped, `status: stopped` and `state killed`. Registers an unknown
    /// subagent first. A subagent that already ended (Claude continued it)
    /// keeps its state and gets the newer result.
    pub(crate) async fn subagent_stop(&self, session_agent_id: &str, payload: &Value) {
        let Some(sub_id) = self.subagent_seen(session_agent_id, payload).await else {
            return;
        };
        let text = str_field(payload, "last_assistant_message").unwrap_or_default();
        let _t = self.transitions.lock().await;
        let (status, state) = {
            let mut reg = self.registry();
            let Some(s) = reg.subagents.get_mut(&sub_id) else {
                return;
            };
            if let Some(path) = str_field(payload, "agent_transcript_path") {
                s.transcript_path = Some(path.to_string());
            }
            let status = if s.stop_requested { STOPPED } else { COMPLETED };
            let state = if s.state.is_terminal() {
                None
            } else if s.stop_requested {
                Some(AgentState::Killed)
            } else {
                Some(AgentState::Completed)
            };
            (status, state)
        };
        let reason = (state == Some(AgentState::Killed)).then(|| "user".to_string());
        self.finish_subagent_locked(&sub_id, state, reason, Some((text, status)))
            .await;
    }

    /// Subagent `sub_id` finishes, under `transitions`: a pause still open
    /// is closed (see [`Supervisor::close_pause_locked`]) and its approvals
    /// are cancelled, then `subagent.result {text, status}` (redacted) if
    /// `result` is given, then `state` (with `reason`) if `state` is given.
    /// Nothing if `state` is given but the subagent has already finished.
    async fn finish_subagent_locked(
        &self,
        sub_id: &str,
        state: Option<AgentState>,
        reason: Option<String>,
        result: Option<(&str, &str)>,
    ) {
        if state.is_some() {
            let live = self
                .registry()
                .subagents
                .get(sub_id)
                .is_some_and(|s| !s.state.is_terminal());
            if !live {
                return;
            }
            // A subagent that ended makes no more calls; nothing may stay
            // held or wait for an answer.
            self.close_pause_locked(sub_id).await;
            self.approvals().cancel_agent(sub_id);
        }
        let published = {
            let mut reg = self.registry();
            let Some(s) = reg.subagents.get_mut(sub_id) else {
                return;
            };
            if let Some(state) = state {
                s.state = state;
                s.current_tool = None;
            }
            result.map(|(text, status)| {
                let mut payload = to_value(&SubagentResultPayload {
                    text: text.to_string(),
                    status: status.to_string(),
                });
                crate::redact::redact(&mut payload);
                s.result = Some(AgentResult {
                    text: payload["text"].as_str().unwrap_or_default().to_string(),
                    status: status.to_string(),
                    transcript_path: s.transcript_path.clone(),
                });
                payload
            })
        };
        if let Some(payload) = published {
            self.publish_subagent(sub_id, EventKind::SubagentResult, payload)
                .await;
        }
        if let Some(state) = state {
            let done = StatePayload { state, reason };
            self.publish_subagent(sub_id, EventKind::State, to_value(&done))
                .await;
        }
    }

    /// Subagent `sub_id` failed (unless it already finished):
    /// `subagent.result {text, status}`, then `state failed`.
    async fn fail_subagent(&self, sub_id: &str, text: &str, status: &str) {
        let _t = self.transitions.lock().await;
        self.finish_subagent_locked(sub_id, Some(AgentState::Failed), None, Some((text, status)))
            .await;
    }

    /// `PostToolUse` of an Agent/Task call in session `session_agent_id`:
    /// a foreground call returns once its subagent is done, so a subagent
    /// still running never stopped (an error, or the turn was interrupted).
    /// It failed, with the call's output as its result. The subagent is the
    /// one `tool_response.agentId` names, else the one the call started.
    pub(crate) async fn agent_call_finished(
        &self,
        session_agent_id: &str,
        tool: &ToolUse,
        response: &Value,
    ) {
        if !is_agent_tool(&tool.name) || launched_in_background(response) {
            return;
        }
        let named = str_field(response, "agentId").and_then(subagent_id);
        let sub_id = {
            let reg = self.registry();
            let of_session = |s: &Subagent| s.session_agent_id == session_agent_id;
            match named {
                Some(id) => reg.subagents.get(&id).filter(|s| of_session(s)).map(|_| id),
                None => tool.id.as_ref().and_then(|call| {
                    reg.subagents
                        .iter()
                        .find(|(_, s)| of_session(s) && s.tool_use_id.as_ref() == Some(call))
                        .map(|(id, _)| id.clone())
                }),
            }
        };
        if let Some(sub_id) = sub_id {
            self.fail_subagent(&sub_id, &tool_output(Some(response)), FAILED)
                .await;
        }
    }

    /// A handback turn's prompt in session `session_agent_id` (see
    /// [`handback`]): a status other than `completed` fails its subagent,
    /// with that status and the notification's result.
    pub(crate) async fn subagent_handback(&self, session_agent_id: &str, h: &Handback) {
        if h.status == COMPLETED {
            return;
        }
        let ours = self
            .registry()
            .subagents
            .get(&h.agent_id)
            .is_some_and(|s| s.session_agent_id == session_agent_id);
        if ours {
            self.fail_subagent(&h.agent_id, &h.text, &h.status).await;
        }
    }

    /// A Subvisor-run agent's stream reports background subagent `task_id`
    /// ended with `status` (finding 9c). A status other than `completed`
    /// fails the subagent (ruling R12): `subagent.result {status: "failed"}`
    /// with `summary` as its text, prefixed with the reported status unless
    /// that is `failed` itself. `completed` needs nothing: `SubagentStop`
    /// records it.
    pub(crate) async fn subvisor_task_notification(
        &self,
        session_agent_id: &str,
        task_id: &str,
        status: &str,
        summary: &str,
    ) {
        if status == COMPLETED {
            return;
        }
        let Some(agent_id) = subagent_id(task_id) else {
            return;
        };
        let text = if status == FAILED {
            summary.to_string()
        } else {
            format!("{status}: {summary}")
        };
        let h = Handback {
            agent_id,
            status: FAILED.to_string(),
            text,
        };
        self.subagent_handback(session_agent_id, &h).await;
    }

    /// End every subagent of session `session_agent_id` still running
    /// (`ended`, reason `"session ended"`). Under `transitions`.
    pub(crate) async fn end_subagents_locked(&self, session_agent_id: &str) {
        for sub_id in self.live_subagents(session_agent_id) {
            self.finish_subagent_locked(
                &sub_id,
                Some(AgentState::Ended),
                Some(SESSION_ENDED.to_string()),
                None,
            )
            .await;
        }
    }

    /// Forget session `session_agent_id`'s Agent/Task calls that will never
    /// start a subagent: at its main thread's `Stop`, the main thread's
    /// pending calls (answered in the terminal or interrupted, with no
    /// `PostToolUse`); at its end (`all`), every call and background launch.
    pub(crate) fn forget_agent_calls(&self, session_agent_id: &str, all: bool) {
        let mut reg = self.registry();
        if all {
            reg.pending.remove(session_agent_id);
            reg.launched
                .retain(|_, (session, _)| session != session_agent_id);
            return;
        }
        if let Some(queue) = reg.pending.get_mut(session_agent_id) {
            queue.retain(|c| c.caller.is_some());
            if queue.is_empty() {
                reg.pending.remove(session_agent_id);
            }
        }
    }

    /// End every subagent with no hook of its own and no hook (from any of
    /// its threads) or event of its session for
    /// [`SupervisorConfig::stale_after`]: `ended`, reason `"no activity"`. A
    /// subagent pausing, held or with an approval pending in Subvisor is waiting
    /// for the developer, not stale.
    ///
    /// [`SupervisorConfig::stale_after`]: crate::supervisor::SupervisorConfig::stale_after
    async fn end_stale_subagents(&self) {
        let Ok(stale_after) = chrono::TimeDelta::from_std(self.config.stale_after) else {
            return;
        };
        let _t = self.transitions.lock().await;
        let live: Vec<(String, String, DateTime<Utc>)> = self
            .registry()
            .subagents
            .iter()
            .filter(|(_, s)| !s.state.is_terminal() && !s.pausing)
            .map(|(id, s)| (id.clone(), s.session_agent_id.clone(), s.last_activity))
            .collect();
        let now = Utc::now();
        for (sub_id, session, last) in live {
            let latest = self
                .session_last_seen(&session)
                .map_or(last, |session_last| session_last.max(last));
            let in_hand = self.holds.is_held(&sub_id) || self.approvals().pending_for(&sub_id) > 0;
            if now - latest < stale_after || in_hand {
                continue;
            }
            self.finish_subagent_locked(
                &sub_id,
                Some(AgentState::Ended),
                Some(NO_ACTIVITY.to_string()),
                None,
            )
            .await;
        }
    }

    /// The model of subagent `sub_id`, if known.
    pub(crate) fn subagent_model(&self, sub_id: &str) -> Option<String> {
        self.registry()
            .subagents
            .get(sub_id)
            .and_then(|s| s.model.clone())
    }

    /// Run `f` on subagent `sub_id`'s [`Control`] (see [`crate::holds`]).
    pub(crate) fn subagent_control<R>(
        &self,
        sub_id: &str,
        f: impl FnOnce(Control<'_>) -> R,
    ) -> Option<R> {
        let mut reg = self.registry();
        let s = reg.subagents.get_mut(sub_id)?;
        Some(f(Control {
            state: &mut s.state,
            pausing: &mut s.pausing,
            pause_deadline: &mut s.pause_deadline,
            stop_requested: &mut s.stop_requested,
        }))
    }

    /// For a method that acts on sessions only: `NotSupportedForKind` if
    /// `agent_id` is a subagent this daemon run knows.
    pub(crate) fn session_only(&self, agent_id: &str) -> Result<(), SupervisorError> {
        if self.registry().subagents.contains_key(agent_id) {
            return Err(SupervisorError::NotSupportedForKind(AgentKind::Subagent));
        }
        Ok(())
    }

    /// The subagents of session `session_agent_id` that have not finished.
    pub(crate) fn live_subagents(&self, session_agent_id: &str) -> Vec<String> {
        let mut ids: Vec<String> = self
            .registry()
            .subagents
            .iter()
            .filter(|(_, s)| s.session_agent_id == session_agent_id && !s.state.is_terminal())
            .map(|(id, _)| id.clone())
            .collect();
        ids.sort();
        ids
    }

    /// Publish an event of subagent `sub_id` and track its latest activity.
    pub(crate) async fn publish_subagent(&self, sub_id: &str, kind: EventKind, payload: Value) {
        let Some(model) = self
            .registry()
            .subagents
            .get(sub_id)
            .map(|s| s.model.clone())
        else {
            return;
        };
        let draft = EventDraft {
            agent_id: sub_id.to_string(),
            task_id: None,
            provider: TERMINAL_PROVIDER.to_string(),
            model,
            kind,
            payload,
            usage: None,
        };
        match self.bus.publish(draft).await {
            Ok(ev) => {
                if let Some(s) = self.registry().subagents.get_mut(sub_id) {
                    s.last_activity = ev.ts;
                }
            }
            Err(e) => eprintln!("subagents: failed to publish {kind:?} for {sub_id}: {e}"),
        }
    }

    /// Every subagent's summary with its session's agent id, and each
    /// session's count of subagents still running.
    pub(crate) fn subagent_summaries(&self) -> (Vec<(String, AgentSummary)>, HashMap<String, u32>) {
        let mut running: HashMap<String, u32> = HashMap::new();
        let mut out: Vec<(String, AgentSummary)> = {
            let reg = self.registry();
            reg.subagents
                .iter()
                .map(|(id, s)| {
                    if !s.state.is_terminal() {
                        *running.entry(s.session_agent_id.clone()).or_default() += 1;
                    }
                    let summary = AgentSummary {
                        agent_id: id.clone(),
                        origin: s.origin,
                        state: s.state,
                        title: s.description.clone(),
                        cwd: s.cwd.clone(),
                        repo_root: None,
                        branch: None,
                        worktree_path: None,
                        session_id: None,
                        has_pid: false,
                        pending_approvals: 0,
                        queued_messages: 0,
                        last_activity: rfc3339(&s.last_activity),
                        usage: None,
                        kind: AgentKind::Subagent,
                        parent_agent_id: Some(s.parent_agent_id.clone()),
                        subagent_type: s.subagent_type.clone(),
                        model: s.model.clone(),
                        tool_calls: s.tool_calls,
                        current_tool: s.current_tool.clone(),
                        started_at: Some(rfc3339(&s.started_at)),
                        background: s.background,
                        pausing: s.pausing,
                        pause_deadline: s.pause_deadline.as_ref().map(rfc3339),
                        result_available: s.result.is_some(),
                        running_subagents: 0,
                    };
                    (s.session_agent_id.clone(), summary)
                })
                .collect()
        };
        for (_, a) in &mut out {
            a.pending_approvals = self.approvals().pending_for(&a.agent_id);
        }
        (out, running)
    }

    /// `agent.result`: a subagent's result, from memory or, for one this
    /// daemon run does not know (e.g. after a restart), from the log.
    pub async fn result(&self, agent_id: &str) -> Result<AgentResult, SupervisorError> {
        let known = self
            .registry()
            .subagents
            .get(agent_id)
            .map(|s| s.result.clone());
        match known {
            Some(Some(r)) => return Ok(r),
            Some(None) => return Err(SupervisorError::NoResult(agent_id.to_string())),
            None => {}
        }
        let store = self.bus.store();
        if self.state(agent_id).is_some() {
            return Err(SupervisorError::NotSupportedForKind(AgentKind::Session));
        }
        if !agent_id.starts_with(SUBAGENT_AGENT_PREFIX) {
            return if store.events_after(Some(agent_id), 0, 1).await?.is_empty() {
                Err(SupervisorError::AgentNotFound(agent_id.to_string()))
            } else {
                Err(SupervisorError::NotSupportedForKind(AgentKind::Session))
            };
        }
        let (mut any, mut after) = (false, 0);
        let (mut started, mut result) = (None::<SubagentStartedPayload>, None);
        loop {
            let page = store
                .events_after(Some(agent_id), after, STORE_PAGE)
                .await?;
            for ev in &page {
                any = true;
                after = ev.seq;
                match ev.kind {
                    EventKind::SubagentStarted => {
                        started = serde_json::from_value(ev.payload.clone()).ok();
                    }
                    EventKind::SubagentResult => {
                        result =
                            serde_json::from_value::<SubagentResultPayload>(ev.payload.clone())
                                .ok();
                    }
                    _ => {}
                }
            }
            if page.len() < STORE_PAGE as usize {
                break;
            }
        }
        if !any {
            return Err(SupervisorError::AgentNotFound(agent_id.to_string()));
        }
        let r = result.ok_or_else(|| SupervisorError::NoResult(agent_id.to_string()))?;
        Ok(AgentResult {
            text: r.text,
            status: r.status,
            transcript_path: started.and_then(|s| s.transcript_path),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::handback;

    /// `<task-id>` and `<status>` end at their first closing tag: a result
    /// that quotes `</status>` (or `</task-id>`) does not stretch them.
    #[test]
    fn handback_tags_end_at_their_first_close() {
        let prompt = "<task-notification>\n<task-id>abc123</task-id>\n<status>completed</status>\n\
            <summary>Agent \"x\" completed</summary>\n<result>The XML had </status> and \
            </task-id> in it.</result>\n</task-notification>";
        let h = handback(prompt).expect("a handback");
        assert_eq!(h.agent_id, "sub_abc123");
        assert_eq!(h.status, "completed");
        assert_eq!(h.text, "The XML had </status> and </task-id> in it.");
    }
}
