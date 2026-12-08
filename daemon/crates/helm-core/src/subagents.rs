//! Subagents of terminal sessions (spec §5.1, §5.3): each Claude Code
//! subagent a session starts with its Agent/Task tool is an agent of its own,
//! `sub_<Claude's agent_id>`, with its own event log.
//!
//! A subagent is linked to the Agent call that started it:
//! - a background call's `PostToolUse` names it (`tool_response.agentId`);
//! - otherwise `SubagentStart` takes the session's pending call whose
//!   `tool_use_id` is the `toolUseId` in the subagent's `.meta.json`, or, with
//!   no readable `.meta.json`, the oldest pending call.
//!
//! A hook from a subagent Helm never saw start (helmd started mid-run, or
//! `SubagentStart` was missed) registers it on the spot, linked only through
//! `.meta.json` or a background launch: by then, order says nothing.
//!
//! The registry is behind its own `std::sync::Mutex`, never held across an
//! await and never together with the supervisor's `agents` lock. State
//! changes are decided and published under `transitions`, like the sessions'.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::MutexGuard;

use chrono::{DateTime, Utc};
use helm_protocol::payloads::{
    StatePayload, SubagentResultPayload, SubagentStartedPayload, ToolResultPayload,
};
use helm_protocol::rpc::{AgentResult, AgentSummary};
use helm_protocol::{AgentKind, AgentOrigin, AgentState, EventKind};
use helm_store::EventDraft;
use serde_json::Value;

use crate::holds::{Control, Release};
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
    /// `SubagentStart`, by Claude's agent id.
    launched: HashMap<String, AgentCall>,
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
        if let Some(call) = self.launched.remove(claude_id) {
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

/// One subagent of a terminal session.
struct Subagent {
    session_agent_id: String,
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
                reg.launched.insert(claude_id.to_string(), call);
            }
        }
    }

    /// `SubagentStart`: register the subagent, linked to its Agent call.
    pub(crate) async fn subagent_start(&self, session_agent_id: &str, payload: &Value) {
        self.register_subagent(session_agent_id, payload, true)
            .await;
    }

    /// Any other hook from a subagent: its agent id, registering it first if
    /// Helm never saw it start.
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
        let (session_model, cwd) = self.session_model_cwd(session).unwrap_or_default();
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
            let now = Utc::now();
            reg.subagents.insert(
                sub_id.clone(),
                Subagent {
                    session_agent_id: session.to_string(),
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
                    pausing: false,
                    pause_deadline: None,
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
    /// subagent first.
    pub(crate) async fn subagent_stop(&self, session_agent_id: &str, payload: &Value) {
        let Some(sub_id) = self.subagent_seen(session_agent_id, payload).await else {
            return;
        };
        let text = str_field(payload, "last_assistant_message").unwrap_or_default();
        let _t = self.transitions.lock().await;
        let (result, state) = {
            let mut reg = self.registry();
            let Some(s) = reg.subagents.get_mut(&sub_id) else {
                return;
            };
            if s.state.is_terminal() {
                return;
            }
            let (status, state) = if s.stop_requested {
                (STOPPED, AgentState::Killed)
            } else {
                (COMPLETED, AgentState::Completed)
            };
            let mut result = to_value(&SubagentResultPayload {
                text: text.to_string(),
                status: status.to_string(),
            });
            crate::redact::redact(&mut result);
            if let Some(path) = str_field(payload, "agent_transcript_path") {
                s.transcript_path = Some(path.to_string());
            }
            s.state = state;
            s.current_tool = None;
            s.pausing = false;
            s.pause_deadline = None;
            s.result = Some(AgentResult {
                text: result["text"].as_str().unwrap_or_default().to_string(),
                status: status.to_string(),
                transcript_path: s.transcript_path.clone(),
            });
            (result, state)
        };
        // A subagent that ended makes no more calls; nothing may stay held.
        self.holds.release(&sub_id, Release::Ended);
        let done = StatePayload {
            state,
            reason: (state == AgentState::Killed).then(|| "user".to_string()),
        };
        self.publish_subagent(&sub_id, EventKind::SubagentResult, result)
            .await;
        self.publish_subagent(&sub_id, EventKind::State, to_value(&done))
            .await;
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

    /// Every subagent's summary, and each session's count of subagents
    /// still running.
    pub(crate) fn subagent_summaries(&self) -> (Vec<AgentSummary>, HashMap<String, u32>) {
        let mut running: HashMap<String, u32> = HashMap::new();
        let mut out: Vec<AgentSummary> = {
            let reg = self.registry();
            reg.subagents
                .iter()
                .map(|(id, s)| {
                    if !s.state.is_terminal() {
                        *running.entry(s.session_agent_id.clone()).or_default() += 1;
                    }
                    AgentSummary {
                        agent_id: id.clone(),
                        origin: AgentOrigin::Terminal,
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
                    }
                })
                .collect()
        };
        for a in &mut out {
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
