//! Supervisor: dispatches agents, relays their conversation, kills them, and
//! is the single owner of agent state.
//!
//! Every terminal transition goes through [`Supervisor::conclude`], which
//! decides the winner under the registry lock, so exactly one terminal `state`
//! event is ever published per agent regardless of how kill and completion race.
//! Non-terminal transitions (`running ⇄ idle`) and terminal ones are decided and
//! published under one async lock (`transitions`), so the log's state order
//! always matches the order the decisions were made in.
//!
//! Terminal sessions (the developer's own `claude`, origin `terminal`) are
//! registered and moved through the same states from their hooks (see
//! [`crate::hooks`]); Subvisor never owns their process.

use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::task::Poll;
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde_json::Value;
use subvisor_adapters::{Adapter, AdapterError, AdapterInput, EventSink, RunContext};
use subvisor_protocol::payloads::{
    ErrorPayload, MessagePayload, SessionEndedPayload, SessionStartedPayload, StatePayload,
    TurnCompletedPayload,
};
use subvisor_protocol::rpc::{
    AgentSummary, DispatchParams, DispatchResult, InjectDelivery, Settings, codes,
};
use subvisor_protocol::{
    AgentKind, AgentOrigin, AgentState, ApprovalResolver, Event, EventKind, Usage,
};
use subvisor_store::{EventDraft, StoreError};
use tokio::sync::{mpsc, watch};
use tokio::task::{AbortHandle, JoinHandle};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::approvals::{ApprovalBroker, NewApproval, RegisteredApproval, WaitPolicy};
use crate::bus::EventBus;
use crate::fsm::can_transition;
use crate::holds::{Control, HoldTable};
use crate::subagents::{SUBAGENT_AGENT_PREFIX, SubagentRegistry};

const KILL_GRACE: Duration = Duration::from_secs(10);
/// How long [`Supervisor::finish`] waits for the agent to reach its terminal state.
const FINISH_WAIT: Duration = Duration::from_secs(10);
const IDLE_TIMEOUT: Duration = Duration::from_secs(2 * 60 * 60);
/// SIGINT→SIGTERM grace (and the wait after SIGTERM) when ending a terminal session.
const END_SESSION_GRACE: Duration = Duration::from_secs(5);
/// Undelivered messages an agent's inbox holds before `inject` is refused.
const INBOX_CAPACITY: usize = 64;
const TITLE_CHARS: usize = 80;
/// A terminal session's agent id is this plus its Claude Code session id.
pub const TERMINAL_AGENT_PREFIX: &str = "term_";
/// Terminal sessions are Claude Code sessions.
pub(crate) const TERMINAL_PROVIDER: &str = "claude-code";
/// `settings` key of [`Settings::terminal_approval_timeout_secs`].
const TERMINAL_TIMEOUT_KEY: &str = "terminalApprovalTimeoutSecs";
/// How long a hold lasts at most: 60 s before `PreToolUse`'s 3600 s hook timeout.
const HOLD_CEILING: Duration = Duration::from_secs(3540);
/// A subagent silent this long, in a silent session, is `ended`.
const STALE_AFTER: Duration = Duration::from_secs(30 * 60);
/// How often subagents are checked for staleness.
const SWEEP_EVERY: Duration = Duration::from_secs(60);
/// How often the process table is scanned for unconnected sessions.
const SCAN_EVERY: Duration = Duration::from_secs(10);
/// `PreToolUse` calls a terminal session remembers, for matching a
/// `PermissionRequest` to the call (and the subagent) it is about.
const RECENT_PRE_TOOLS: usize = 16;
/// How long a terminal session's permission request waits for the IDE by default.
pub const DEFAULT_TERMINAL_APPROVAL_TIMEOUT_SECS: u32 = 30;
/// The longest IDE-first wait that can be set.
pub const MAX_TERMINAL_APPROVAL_TIMEOUT_SECS: u32 = 3600;

/// Daemon-wide settings for Subvisor-run agents.
#[derive(Debug, Clone)]
pub struct SupervisorConfig {
    /// Passed to every adapter as `RunContext::plugin_dir` (Subvisor's hooks plugin).
    pub plugin_dir: Option<PathBuf>,
    /// An agent idle (waiting for a message) this long is finished automatically.
    pub idle_timeout: Duration,
    /// End session waits this long after SIGINT before SIGTERM, and again after SIGTERM.
    pub end_session_grace: Duration,
    /// Claude Code's projects directory (`~/.claude/projects`): a subagent's
    /// `.meta.json` is read only from inside it.
    pub claude_projects_dir: PathBuf,
    /// A held `PreToolUse` is released after this long (see [`crate::holds`]).
    pub hold_ceiling: Duration,
    /// A subagent with no hook of its own and no event of its session for
    /// this long is `ended` (see [`crate::subagents`]).
    pub stale_after: Duration,
    /// How often subagents are checked for [`SupervisorConfig::stale_after`].
    pub sweep_every: Duration,
    /// How often `claude` processes that do not report are looked for, while
    /// an approvals-capable client is connected (see [`crate::procscan`]).
    pub scan_every: Duration,
}

impl Default for SupervisorConfig {
    fn default() -> Self {
        Self {
            plugin_dir: None,
            idle_timeout: IDLE_TIMEOUT,
            end_session_grace: END_SESSION_GRACE,
            claude_projects_dir: dirs::home_dir()
                .map(|h| h.join(".claude").join("projects"))
                .unwrap_or_default(),
            hold_ceiling: HOLD_CEILING,
            stale_after: STALE_AFTER,
            sweep_every: SWEEP_EVERY,
            scan_every: SCAN_EVERY,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SupervisorError {
    #[error("unknown provider: {0}")]
    UnknownProvider(String),
    #[error("agent not found: {0}")]
    AgentNotFound(String),
    #[error("agent is not running (state: {0:?})")]
    AgentNotRunning(AgentState),
    #[error("agent is finishing and accepts no more messages")]
    Finishing,
    #[error("too many undelivered messages for this agent")]
    InboxFull,
    #[error("invalid cwd: {0}")]
    InvalidCwd(String),
    #[error("invalid params: {0}")]
    InvalidParams(String),
    #[error("daemon is shutting down")]
    ShuttingDown,
    #[error("not supported for {}-origin agents", origin_name(.0))]
    NotSupportedForOrigin(AgentOrigin),
    #[error("not supported for {}-kind agents", kind_name(.0))]
    NotSupportedForKind(AgentKind),
    #[error("no result yet for agent: {0}")]
    NoResult(String),
    #[error("no claude process to signal: {0}")]
    NoProcess(String),
    #[error("claude process {0} did not exit after SIGINT and SIGTERM")]
    ProcessDidNotExit(u32),
    #[error("take over failed: {message}")]
    TakeoverFailed {
        message: String,
        /// The terminal session's id and directory, so a client can offer
        /// `claude --resume <sessionId>` there instead.
        session_id: Option<String>,
        cwd: Option<String>,
    },
    #[error("not a git repository: {0}")]
    NotARepo(String),
    #[error("worktree error: {message}")]
    Worktree {
        message: String,
        /// Uncommitted files, when the worktree is dirty.
        changed_files: Vec<String>,
    },
    #[error("internal error: {0}")]
    Internal(String),
    #[error("store error: {0}")]
    Store(#[from] StoreError),
}

/// `origin` as on the wire.
fn origin_name(origin: &AgentOrigin) -> &'static str {
    match origin {
        AgentOrigin::Subvisor => "subvisor",
        AgentOrigin::Terminal => "terminal",
    }
}

/// `kind` as on the wire.
fn kind_name(kind: &AgentKind) -> &'static str {
    match kind {
        AgentKind::Session => "session",
        AgentKind::Subagent => "subagent",
    }
}

impl SupervisorError {
    pub fn rpc_code(&self) -> i32 {
        match self {
            Self::UnknownProvider(_) => codes::UNKNOWN_PROVIDER,
            Self::AgentNotFound(_) => codes::AGENT_NOT_FOUND,
            Self::AgentNotRunning(_) | Self::Finishing => codes::AGENT_NOT_RUNNING,
            Self::InvalidCwd(_) => codes::INVALID_CWD,
            Self::InvalidParams(_) => codes::INVALID_PARAMS,
            Self::NotSupportedForOrigin(_) => codes::NOT_SUPPORTED_FOR_ORIGIN,
            Self::NotSupportedForKind(_) => codes::NOT_SUPPORTED_FOR_KIND,
            Self::NoResult(_) => codes::NO_RESULT,
            Self::NoProcess(_) => codes::NO_PROCESS,
            Self::TakeoverFailed { .. } => codes::TAKEOVER_FAILED,
            Self::NotARepo(_) => codes::NOT_A_REPO,
            Self::Worktree { .. } => codes::WORKTREE_ERROR,
            Self::InboxFull => codes::INBOX_FULL,
            Self::ProcessDidNotExit(_) => codes::PROCESS_DID_NOT_EXIT,
            Self::ShuttingDown | Self::Internal(_) | Self::Store(_) => codes::INTERNAL_ERROR,
        }
    }
}

impl SupervisorError {
    /// The JSON-RPC error `data`, when the error carries any.
    pub fn data(&self) -> Option<Value> {
        match self {
            Self::Worktree { changed_files, .. } if !changed_files.is_empty() => {
                Some(serde_json::json!({ "changedFiles": changed_files }))
            }
            Self::TakeoverFailed {
                session_id, cwd, ..
            } if session_id.is_some() || cwd.is_some() => {
                let mut data = serde_json::Map::new();
                if let Some(id) = session_id {
                    data.insert("sessionId".into(), Value::String(id.clone()));
                }
                if let Some(cwd) = cwd {
                    data.insert("cwd".into(), Value::String(cwd.clone()));
                }
                Some(Value::Object(data))
            }
            _ => None,
        }
    }
}

impl SupervisorError {
    /// `TakeoverFailed` with `message` (the session's facts are added later).
    fn takeover_failed(message: impl Into<String>) -> Self {
        Self::TakeoverFailed {
            message: message.into(),
            session_id: None,
            cwd: None,
        }
    }
}

impl From<subvisor_worktree::WorktreeError> for SupervisorError {
    fn from(e: subvisor_worktree::WorktreeError) -> Self {
        use subvisor_worktree::WorktreeError as W;
        match e {
            W::NotARepo(d) => Self::NotARepo(d),
            W::Dirty(files) => Self::Worktree {
                message: "worktree has uncommitted changes".into(),
                changed_files: files,
            },
            other => Self::Worktree {
                message: other.to_string(),
                changed_files: Vec::new(),
            },
        }
    }
}

struct AgentEntry {
    state: AgentState,
    /// `None` for terminal sessions.
    task_id: Option<String>,
    provider: String,
    model: Option<String>,
    cancel: CancellationToken,
    handle: Option<JoinHandle<()>>,
    /// Closed (sender dropped) once the agent task has fully ended.
    done: Option<watch::Receiver<()>>,
    /// The inner adapter task. A timed-out kill aborts only this, so the agent
    /// task itself still records the terminal state.
    adapter_abort: Option<AbortHandle>,
    origin: AgentOrigin,
    title: String,
    cwd: String,
    /// Git repository containing `cwd` (the original checkout for a worktree agent).
    repo_root: Option<String>,
    branch: Option<String>,
    /// Set while the agent's worktree exists.
    worktree_path: Option<String>,
    session_id: Option<String>,
    last_activity: DateTime<Utc>,
    usage: Option<Usage>,
    /// Sends later messages and `Finish`; `None` once finishing or ended.
    inbox: Option<mpsc::Sender<AdapterInput>>,
    /// `Finish` was requested (or the agent is one-shot): no more messages, never idle.
    finishing: bool,
    /// [`Supervisor::finish`] (or the idle timeout) is ending the agent: new
    /// permission requests are denied. Unlike `finishing`, not set for one-shot agents.
    finish_requested: bool,
    /// `reason` of the terminal state when the agent ends normally (e.g. idle timeout).
    finish_reason: Option<String>,
    /// Messages sent not yet answered by a completed turn (one turn may
    /// answer several, ADR-0003 finding 4b).
    outstanding: u32,
    /// Bumped on every `running ⇄ idle` change; a stale idle timer sees a new value.
    idle_epoch: u64,
    /// The pending idle timer, aborted when it is superseded.
    idle_timer: Option<AbortHandle>,
    /// `PermissionRequest` hooks in progress; `awaitingApproval` while non-zero.
    awaiting: u32,
    /// Subvisor-run: the dispatching client could answer approvals (see
    /// [`Supervisor::dispatch_from`]).
    dispatcher_approvals: bool,
    /// The `claude` process of a terminal session, as reported by `subvisor hook`.
    pid: Option<u32>,
    /// Hook correlation state; `Some` exactly for terminal sessions.
    terminal: Option<TerminalSession>,
    /// Subvisor-run: background tasks (e.g. background subagents) still running,
    /// as its stream last reported them (ADR-0003 finding 9c).
    background_tasks: u32,
    /// Subvisor-run: Pause All on its main thread (a terminal session keeps its
    /// own in [`TerminalSession`]).
    main_pause: MainThreadPause,
    /// When the session's latest hook arrived, from its main thread or any
    /// of its subagents (see [`crate::subagents`] on staleness).
    last_hook: Option<DateTime<Utc>>,
    /// The latest [`RECENT_PRE_TOOLS`] `PreToolUse` hooks of the session,
    /// oldest first, each with the subagent that made it (`None` for the
    /// main thread), for matching a `PermissionRequest` to its call.
    recent_pre_tools: VecDeque<(ToolUse, Option<String>)>,
}

/// Pause flags of a Subvisor-run agent's main thread, held at its next
/// `PreToolUse` like a terminal session's (see [`crate::holds`]). Stop on a
/// Subvisor-run agent kills it, so `stop_requested` stays false.
#[derive(Default)]
struct MainThreadPause {
    pausing: bool,
    pause_deadline: Option<DateTime<Utc>>,
    stop_requested: bool,
}

/// Git facts about a dispatch, resolved off the async runtime.
struct GitInfo {
    repo_root: Option<String>,
    branch: Option<String>,
    worktree_path: Option<String>,
    /// The worktree, when one was created.
    run_cwd: Option<PathBuf>,
}

impl GitInfo {
    fn resolve(cwd: &Path, agent_id: &str, worktree: bool) -> Result<Self, SupervisorError> {
        let s = |p: &Path| p.to_string_lossy().into_owned();
        if !worktree {
            // Informational only: not being in a repository is fine.
            return Ok(Self {
                repo_root: subvisor_worktree::repo_root(cwd).ok().map(|p| s(&p)),
                branch: subvisor_worktree::current_branch(cwd),
                worktree_path: None,
                run_cwd: None,
            });
        }
        let root = subvisor_worktree::repo_root(cwd)?;
        let wt = subvisor_worktree::add(&root, agent_id)?;
        let run_cwd = Self::worktree_cwd(cwd, &root, &wt);
        Ok(Self {
            repo_root: Some(s(&root)),
            branch: Some(format!("subvisor/{agent_id}")),
            worktree_path: Some(s(&wt)),
            run_cwd: Some(run_cwd),
        })
    }

    /// Where a worktree agent runs: `cwd`'s place in the worktree, so an IDE
    /// project in a subdirectory of the repository (and paths relative to it)
    /// maps onto the same subdirectory. Created if git doesn't track it (e.g.
    /// an empty or ignored directory); the worktree root when `cwd` can't be
    /// placed in the repository or the directory can't be created.
    fn worktree_cwd(cwd: &Path, root: &Path, wt: &Path) -> PathBuf {
        // `git rev-parse --show-toplevel` resolves symlinks; `cwd` may not have.
        let canonical = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
        let (cwd, root) = (canonical(cwd), canonical(root));
        let Ok(rel) = cwd.strip_prefix(&root) else {
            return wt.to_path_buf();
        };
        if rel.as_os_str().is_empty() {
            return wt.to_path_buf();
        }
        let dir = wt.join(rel);
        if std::fs::create_dir_all(&dir).is_ok() {
            dir
        } else {
            wt.to_path_buf()
        }
    }
}

/// One tool call as a hook reports it.
#[derive(Debug, Clone)]
pub(crate) struct ToolUse {
    /// `tool_use_id`: absent from `PermissionRequest` (ADR-0003 #8).
    pub(crate) id: Option<String>,
    pub(crate) name: String,
    pub(crate) input: Value,
}

impl ToolUse {
    /// The same call: equal ids when both have one, else equal name and input.
    fn same_call(&self, other: &ToolUse) -> bool {
        match (&self.id, &other.id) {
            (Some(a), Some(b)) => a == b,
            _ => self.name == other.name && self.input == other.input,
        }
    }
}

/// What a terminal session's hooks need to correlate a `PermissionRequest`
/// with the tool call it is about (ADR-0003 decisions 2 and 3), and the
/// control Subvisor has asked for (see [`crate::terminal`]).
#[derive(Default)]
struct TerminalSession {
    /// Approvals Subvisor is waiting on, with the call each is about.
    pending: Vec<(String, ToolUse)>,
    /// Messages to deliver at the next `Stop`, oldest first.
    queue: Vec<String>,
    /// Soft stop: deny every `PreToolUse` until the next `Stop` or prompt.
    stop_requested: bool,
    /// Pause requested: the main thread's next `PreToolUse` is held.
    pausing: bool,
    /// When the main thread's hold is released at the latest, while held.
    pause_deadline: Option<DateTime<Utc>>,
    /// End session (or Take over) is in progress: no second one, no new messages.
    ending: bool,
    /// The session's own directory: the `cwd` of the hook that registered it,
    /// or of a later `SessionStart` (a process starting it). Unlike the
    /// agent's `cwd` (the latest hook's, which follows a Bash `cd`), Take over
    /// resumes here: `--resume` needs the session's project directory
    /// (ADR-0003 #5b).
    session_cwd: String,
}

/// What [`Supervisor::begin_end`] reserved for ending a terminal session.
#[cfg_attr(not(unix), allow(dead_code))]
struct Ending {
    pid: Option<u32>,
    /// Fired by `terminal_end` once the session is recorded as ended.
    ended: CancellationToken,
    /// The messages still queued (frozen: `inject` is refused from now on).
    queued: Vec<String>,
    session_id: Option<String>,
    cwd: String,
    model: Option<String>,
}

/// Facts about a terminal session from one of its hooks.
pub(crate) struct TerminalInfo {
    pub(crate) cwd: String,
    pub(crate) transcript_path: Option<String>,
    pub(crate) pid: Option<u32>,
    /// From `SessionStart`.
    pub(crate) model: Option<String>,
    /// A `SessionStart` from a process starting (or resuming) the session:
    /// its `cwd` is the session's directory, and it is never a late hook of
    /// a process that already ended.
    pub(crate) starts_session: bool,
}

/// Counts a connected client that can answer approvals while it is alive.
pub struct ApprovalsClientGuard(Arc<AtomicUsize>);

impl Drop for ApprovalsClientGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// What a `PermissionRequest` hook needs to broker an agent's approval.
pub(crate) struct ApprovalTarget {
    pub(crate) task_id: Option<String>,
    pub(crate) provider: String,
    pub(crate) model: Option<String>,
    /// The agent's own cancel token (fired by kill).
    pub(crate) cancel: CancellationToken,
    /// Subvisor-run agents: how long the request waits for a client's answer
    /// (see [`Supervisor::dispatch_from`]).
    pub(crate) subvisor_wait: WaitPolicy,
}

/// Whether a `PermissionRequest` may ask a human.
pub(crate) enum ApprovalGate {
    /// Ask. Pair with [`Supervisor::end_approval`].
    Ask(ApprovalTarget),
    /// A Subvisor-run agent being finished: deny at once (no state change).
    Stopping(ApprovalTarget),
}

struct AbortOnDrop(AbortHandle);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Model ids are passed as an argv value to the provider CLI; keep them inert.
fn valid_model(m: &str) -> bool {
    !m.is_empty()
        && !m.starts_with('-')
        && m.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | ':' | '/' | '@' | '-'))
}

/// The first prompt, redacted like every event payload, cut to 80 chars.
pub(crate) fn title_of(prompt: &str) -> String {
    let mut v = Value::String(prompt.to_string());
    crate::redact::redact(&mut v);
    v.as_str()
        .unwrap_or_default()
        .chars()
        .take(TITLE_CHARS)
        .collect()
}

/// Session ids are passed as an argv value too (`--resume <id>`), and a
/// terminal session's id is part of its agent id.
pub(crate) fn valid_session_id(id: &str) -> bool {
    !id.is_empty()
        && !id.starts_with('-')
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
}

pub struct Supervisor {
    pub(crate) bus: Arc<EventBus>,
    approvals: ApprovalBroker,
    adapters: HashMap<String, Arc<dyn Adapter>>,
    agents: Mutex<HashMap<String, AgentEntry>>,
    /// How long a kill waits for the adapter to stop before aborting it.
    kill_grace: Duration,
    pub(crate) config: SupervisorConfig,
    /// Subagents of terminal sessions (see [`crate::subagents`]). Never
    /// locked while `agents` is held, nor the other way round.
    pub(crate) subagents: Mutex<SubagentRegistry>,
    /// Held `PreToolUse` hooks (see [`crate::holds`]).
    pub(crate) holds: HoldTable,
    /// Stops the stale-subagent sweep (see [`crate::subagents`]).
    pub(crate) sweep_stop: CancellationToken,
    /// Set by [`Supervisor::shutdown`]; new dispatches are refused from then on.
    shutting_down: AtomicBool,
    /// The last process scan's result (see [`crate::procscan`]).
    pub(crate) unconnected: Mutex<Vec<subvisor_protocol::UnconnectedSession>>,
    /// The `claude` pids of terminal sessions in the log, with when each
    /// session started (see [`Supervisor::seed_terminal_pids`]).
    pub(crate) logged_terminal_pids: Mutex<HashMap<u32, DateTime<Utc>>>,
    /// Test hook: fail `dispatch` right after its worktree was created.
    #[cfg(test)]
    fail_after_worktree: AtomicBool,
    /// Test hook: delay (ms) between resolving git (and creating the worktree)
    /// and registering the agent in `dispatch`.
    #[cfg(test)]
    dispatch_delay_ms: std::sync::atomic::AtomicU64,
    /// Held while a state change is decided and published (see module docs).
    pub(crate) transitions: tokio::sync::Mutex<()>,
    /// Connected clients whose `session.hello` said `approvals: true`.
    approvals_capable_clients: Arc<AtomicUsize>,
    /// For timers spawned from `&self` methods.
    me: Weak<Supervisor>,
    /// Test hook: delay (ms) between deciding a terminal state and publishing it.
    #[cfg(test)]
    conclude_delay_ms: std::sync::atomic::AtomicU64,
}

/// Stamps adapter events with the agent's identity and publishes them,
/// deriving `running → idle` from `turn.completed`.
struct BusSink {
    sup: Weak<Supervisor>,
    agent_id: String,
    task_id: String,
    provider: String,
    model: Option<String>,
}

impl BusSink {
    fn draft(&self, kind: EventKind, payload: Value, usage: Option<Usage>) -> EventDraft {
        EventDraft {
            agent_id: self.agent_id.clone(),
            task_id: Some(self.task_id.clone()),
            provider: self.provider.clone(),
            model: self.model.clone(),
            kind,
            payload,
            usage,
        }
    }
}

#[async_trait]
impl EventSink for BusSink {
    async fn emit(
        &self,
        kind: EventKind,
        payload: Value,
        usage: Option<Usage>,
    ) -> anyhow::Result<()> {
        if kind == EventKind::TurnCompleted {
            return self.turn_completed(payload, 1).await;
        }
        let Some(sup) = self.sup.upgrade() else {
            anyhow::bail!("supervisor is gone");
        };
        if kind == EventKind::SessionStarted
            && let Some(sid) = payload.get("sessionId").and_then(Value::as_str)
            && let Some(e) = sup.lock().get_mut(&self.agent_id)
        {
            e.session_id = Some(sid.to_string());
        }
        let ev = sup.bus.publish(self.draft(kind, payload, usage)).await?;
        sup.record(&ev);
        Ok(())
    }

    async fn turn_completed(&self, payload: Value, messages: u32) -> anyhow::Result<()> {
        let Some(sup) = self.sup.upgrade() else {
            anyhow::bail!("supervisor is gone");
        };
        let draft = self.draft(EventKind::TurnCompleted, payload, None);
        sup.turn_completed(&self.agent_id, draft, messages).await?;
        Ok(())
    }

    async fn background_tasks(&self, n: usize) {
        if let Some(sup) = self.sup.upgrade() {
            sup.background_tasks(&self.agent_id, u32::try_from(n).unwrap_or(u32::MAX));
        }
    }

    async fn task_notification(&self, task_id: &str, status: &str, summary: &str) {
        if let Some(sup) = self.sup.upgrade() {
            sup.subvisor_task_notification(&self.agent_id, task_id, status, summary)
                .await;
        }
    }
}

impl Supervisor {
    pub fn new(
        bus: Arc<EventBus>,
        adapters: Vec<Arc<dyn Adapter>>,
        config: SupervisorConfig,
    ) -> Arc<Supervisor> {
        Self::with_kill_grace(bus, adapters, config, KILL_GRACE)
    }

    /// Like [`Supervisor::new`] with a custom kill grace (tests use a short one).
    pub fn with_kill_grace(
        bus: Arc<EventBus>,
        adapters: Vec<Arc<dyn Adapter>>,
        config: SupervisorConfig,
        kill_grace: Duration,
    ) -> Arc<Supervisor> {
        let adapters = adapters
            .into_iter()
            .map(|a| (a.provider().to_string(), a))
            .collect();
        let sup = Arc::new_cyclic(|me| Supervisor {
            approvals: ApprovalBroker::new(bus.clone()),
            bus,
            adapters,
            agents: Mutex::new(HashMap::new()),
            kill_grace,
            config,
            subagents: Mutex::new(SubagentRegistry::default()),
            holds: HoldTable::default(),
            sweep_stop: CancellationToken::new(),
            shutting_down: AtomicBool::new(false),
            unconnected: Mutex::new(Vec::new()),
            logged_terminal_pids: Mutex::new(HashMap::new()),
            transitions: tokio::sync::Mutex::new(()),
            approvals_capable_clients: Arc::new(AtomicUsize::new(0)),
            me: me.clone(),
            #[cfg(test)]
            conclude_delay_ms: std::sync::atomic::AtomicU64::new(0),
            #[cfg(test)]
            fail_after_worktree: AtomicBool::new(false),
            #[cfg(test)]
            dispatch_delay_ms: std::sync::atomic::AtomicU64::new(0),
        });
        crate::subagents::start_sweep(&sup);
        crate::procscan::start_scan(
            &sup,
            sup.config.scan_every,
            crate::procscan::system_scanner(),
        );
        sup
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<String, AgentEntry>> {
        // Poisoning only means another thread panicked; the map is still usable.
        self.agents.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn state(&self, agent_id: &str) -> Option<AgentState> {
        self.lock().get(agent_id).map(|e| e.state)
    }

    /// `seq` of the newest event. Read it *before* [`Supervisor::list`] so a
    /// subscription from it replays anything newer than the snapshot.
    pub fn last_seq(&self) -> u64 {
        self.bus.last_seq()
    }

    /// The approval broker for every agent this supervisor knows.
    pub fn approvals(&self) -> &ApprovalBroker {
        &self.approvals
    }

    /// An owning handle, for work that must outlive a `&self` caller.
    pub(crate) fn arc(&self) -> Option<Arc<Supervisor>> {
        self.me.upgrade()
    }

    /// A `PermissionRequest` hook for a live agent starts: `running →
    /// awaitingApproval` (if running). Returns `None` if the agent is unknown,
    /// already terminal or being stopped (its cancel token fired), and
    /// [`ApprovalGate::Stopping`] while a Subvisor-run agent is being finished. Every
    /// [`ApprovalGate::Ask`] must be paired with [`Supervisor::end_approval`].
    pub(crate) async fn begin_approval(&self, agent_id: &str) -> Option<ApprovalGate> {
        let _t = self.transitions.lock().await;
        let (target, publish) = {
            let mut agents = self.lock();
            let e = agents.get_mut(agent_id)?;
            if e.state.is_terminal() || e.cancel.is_cancelled() {
                return None;
            }
            let target = self.approval_target(e);
            if e.finish_requested {
                return Some(ApprovalGate::Stopping(target));
            }
            e.awaiting += 1;
            let publish = e.state == AgentState::Running;
            if publish {
                e.state = AgentState::AwaitingApproval;
            }
            (target, publish)
        };
        if publish
            && let Err(e) = self
                .publish_state(agent_id, AgentState::AwaitingApproval, None)
                .await
        {
            eprintln!("supervisor: failed to publish awaitingApproval for {agent_id}: {e}");
        }
        Some(ApprovalGate::Ask(target))
    }

    /// What a Subvisor-run agent's permission request needs: its stamps, cancel
    /// token and wait policy.
    fn approval_target(&self, e: &AgentEntry) -> ApprovalTarget {
        // Nobody could answer: no decision, which the CLI turns into a denial.
        let subvisor_wait = if e.dispatcher_approvals || self.approvals_capable_clients() > 0 {
            WaitPolicy::UntilAnswered
        } else {
            WaitPolicy::NoWait
        };
        ApprovalTarget {
            task_id: e.task_id.clone(),
            provider: e.provider.clone(),
            model: e.model.clone(),
            cancel: e.cancel.clone(),
            subvisor_wait,
        }
    }

    /// A permission request of a subagent of Subvisor-run agent `agent_id`: as
    /// [`Supervisor::begin_approval`], but the agent's state is left alone
    /// (its main thread is not the one waiting), so there is no
    /// [`Supervisor::end_approval`] to pair with it.
    pub(crate) fn subagent_approval_gate(&self, agent_id: &str) -> Option<ApprovalGate> {
        let agents = self.lock();
        let e = agents.get(agent_id)?;
        if e.state.is_terminal() || e.cancel.is_cancelled() {
            return None;
        }
        let target = self.approval_target(e);
        Some(if e.finish_requested {
            ApprovalGate::Stopping(target)
        } else {
            ApprovalGate::Ask(target)
        })
    }

    /// A `PermissionRequest` hook ended. When it was the last one, leave
    /// `awaitingApproval`: back to `running`, or `idle` if the turn already
    /// completed meanwhile. A killed agent stays put until its terminal state.
    pub(crate) async fn end_approval(&self, agent_id: &str) {
        let _t = self.transitions.lock().await;
        let next = {
            let mut agents = self.lock();
            let Some(e) = agents.get_mut(agent_id) else {
                return;
            };
            e.awaiting = e.awaiting.saturating_sub(1);
            if e.awaiting > 0 || e.state != AgentState::AwaitingApproval || e.cancel.is_cancelled()
            {
                None
            } else if e.outstanding == 0 && !e.finishing {
                e.state = AgentState::Idle;
                e.idle_epoch += 1;
                Some((AgentState::Idle, Some(e.idle_epoch)))
            } else {
                e.state = AgentState::Running;
                Some((AgentState::Running, None))
            }
        };
        let Some((state, idle_epoch)) = next else {
            return;
        };
        if let Err(e) = self.publish_state(agent_id, state, None).await {
            eprintln!("supervisor: failed to publish {state:?} for {agent_id}: {e}");
        }
        if let Some(epoch) = idle_epoch {
            self.start_idle_timer(agent_id, epoch);
        }
    }

    /// Remove a finished agent's worktree (its branch is kept). A dirty
    /// worktree is refused unless `force`.
    pub async fn remove_worktree(
        &self,
        agent_id: &str,
        force: bool,
    ) -> Result<(), SupervisorError> {
        let (repo, wt) = {
            let agents = self.lock();
            let e = agents
                .get(agent_id)
                .ok_or_else(|| SupervisorError::AgentNotFound(agent_id.to_string()))?;
            if !e.state.is_terminal() {
                return Err(SupervisorError::InvalidParams("agent still active".into()));
            }
            match (&e.repo_root, &e.worktree_path) {
                (Some(r), Some(w)) => (PathBuf::from(r), PathBuf::from(w)),
                _ => {
                    return Err(SupervisorError::InvalidParams(
                        "agent has no worktree".into(),
                    ));
                }
            }
        };
        tokio::task::spawn_blocking(move || subvisor_worktree::remove(&repo, &wt, force))
            .await
            .map_err(|e| SupervisorError::Internal(format!("git task failed: {e}")))??;
        if let Some(e) = self.lock().get_mut(agent_id) {
            e.worktree_path = None;
        }
        Ok(())
    }

    /// A snapshot of every agent this daemon run knows, oldest first.
    pub fn list(&self) -> Vec<AgentSummary> {
        let (subagents, running) = self.subagent_summaries();
        let agents = self.lock();
        let mut out: Vec<AgentSummary> = agents
            .iter()
            .map(|(id, e)| AgentSummary {
                agent_id: id.clone(),
                origin: e.origin,
                state: e.state,
                title: e.title.clone(),
                cwd: e.cwd.clone(),
                repo_root: e.repo_root.clone(),
                branch: e.branch.clone(),
                worktree_path: e.worktree_path.clone(),
                session_id: e.session_id.clone(),
                has_pid: e.pid.is_some(),
                pending_approvals: self.approvals.pending_for(id),
                queued_messages: e
                    .terminal
                    .as_ref()
                    .map_or(0, |t| u32::try_from(t.queue.len()).unwrap_or(u32::MAX)),
                last_activity: e
                    .last_activity
                    .to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
                usage: e.usage.clone(),
                kind: AgentKind::Session,
                parent_agent_id: None,
                subagent_type: None,
                model: None,
                tool_calls: 0,
                current_tool: None,
                started_at: None,
                background: false,
                pausing: e
                    .terminal
                    .as_ref()
                    .map_or(e.main_pause.pausing, |t| t.pausing),
                pause_deadline: e
                    .terminal
                    .as_ref()
                    .map_or(e.main_pause.pause_deadline, |t| t.pause_deadline)
                    .map(|d| d.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)),
                result_available: false,
                // A Subvisor-run agent's stream also counts background subagents
                // whose hooks Subvisor has not seen (e.g. not started yet).
                running_subagents: running
                    .get(id)
                    .copied()
                    .unwrap_or(0)
                    .max(e.background_tasks),
            })
            .collect();
        // A subagent is in its session's project: a client filtering by
        // repository root (or cwd) shows it with its session.
        out.extend(subagents.into_iter().map(|(session, mut a)| {
            if let Some(e) = agents.get(&session) {
                a.repo_root.clone_from(&e.repo_root);
                if a.cwd.is_empty() {
                    a.cwd.clone_from(&e.cwd);
                }
            }
            a
        }));
        drop(agents);
        // Subvisor-run agent ids are UUIDv7, so id order is creation order;
        // `sub_`/`term_` ids sort after them (clients order the tree).
        out.sort_by(|a, b| a.agent_id.cmp(&b.agent_id));
        out
    }

    /// [`Supervisor::dispatch_from`] a client that cannot answer approvals.
    pub async fn dispatch(
        self: &Arc<Self>,
        p: DispatchParams,
    ) -> Result<DispatchResult, SupervisorError> {
        self.dispatch_from(p, false).await
    }

    /// Start a Subvisor-run agent. `approvals_capable` is the dispatching
    /// client's `session.hello` `approvals`: an agent dispatched by a client
    /// that cannot answer approvals (`subvisor run`) has its permission requests
    /// denied at once while no approvals-capable client is connected, as in
    /// M0; otherwise they wait for an answer.
    ///
    /// Runs detached: dropping the caller's future (e.g. its connection
    /// closed) cannot cut it short between creating a worktree and
    /// registering the agent, which would orphan the worktree.
    pub async fn dispatch_from(
        self: &Arc<Self>,
        p: DispatchParams,
        approvals_capable: bool,
    ) -> Result<DispatchResult, SupervisorError> {
        let sup = Arc::clone(self);
        tokio::spawn(async move { sup.dispatch_inner(p, approvals_capable).await })
            .await
            .unwrap_or_else(|e| Err(SupervisorError::Internal(format!("dispatch: {e}"))))
    }

    async fn dispatch_inner(
        self: &Arc<Self>,
        p: DispatchParams,
        approvals_capable: bool,
    ) -> Result<DispatchResult, SupervisorError> {
        let adapter = self
            .adapters
            .get(&p.provider)
            .cloned()
            .ok_or_else(|| SupervisorError::UnknownProvider(p.provider.clone()))?;
        if let Some(m) = &p.model
            && !valid_model(m)
        {
            return Err(SupervisorError::InvalidParams(format!(
                "invalid model {m:?}: must be non-empty, not start with '-', and use only [A-Za-z0-9._:/@-]"
            )));
        }
        if let Some(id) = &p.resume_session_id
            && !valid_session_id(id)
        {
            return Err(SupervisorError::InvalidParams(format!(
                "invalid resumeSessionId {id:?}: must be non-empty, not start with '-', and use only [A-Za-z0-9_-]"
            )));
        }
        // What Claude receives and what `message.user` records.
        let first_message = crate::ide_context::render_first_message(&p.prompt, p.context.as_ref());
        let cwd = PathBuf::from(&p.cwd);
        if !cwd.is_absolute() || !cwd.is_dir() {
            return Err(SupervisorError::InvalidCwd(p.cwd));
        }

        // Checked again under the registry lock below; this one avoids creating a worktree.
        if self.shutting_down.load(Ordering::SeqCst) {
            return Err(SupervisorError::ShuttingDown);
        }
        let agent_id = format!("ag_{}", Uuid::now_v7().simple());
        let git = {
            let (cwd, id, worktree) = (cwd.clone(), agent_id.clone(), p.worktree);
            tokio::task::spawn_blocking(move || GitInfo::resolve(&cwd, &id, worktree))
                .await
                .map_err(|e| SupervisorError::Internal(format!("git task failed: {e}")))??
        };
        #[cfg(test)]
        {
            let ms = self.dispatch_delay_ms.load(Ordering::SeqCst);
            if ms > 0 {
                tokio::time::sleep(Duration::from_millis(ms)).await;
            }
        }
        let cwd = git.run_cwd.clone().unwrap_or(cwd);
        let task_id = format!("tk_{}", Uuid::now_v7().simple());
        let cancel = CancellationToken::new();
        let (inbox_tx, inbox) = mpsc::channel(INBOX_CAPACITY);
        let registered: Result<(), SupervisorError> = async {
            // Holding `transitions` until `created` is persisted means a racing
            // kill (e.g. shutdown) cannot record `killed` before it.
            let _t = self.transitions.lock().await;
            {
                let mut agents = self.lock();
                // Checked under the registry lock that `shutdown` sets it under,
                // so every agent registered here is seen by `shutdown`.
                if self.shutting_down.load(Ordering::SeqCst) {
                    return Err(SupervisorError::ShuttingDown);
                }
                agents.insert(
                    agent_id.clone(),
                    AgentEntry {
                        state: AgentState::Created,
                        task_id: Some(task_id.clone()),
                        provider: p.provider.clone(),
                        model: p.model.clone(),
                        cancel: cancel.clone(),
                        handle: None,
                        done: None,
                        adapter_abort: None,
                        origin: AgentOrigin::Subvisor,
                        title: title_of(&p.prompt),
                        cwd: cwd.to_string_lossy().into_owned(),
                        repo_root: git.repo_root.clone(),
                        branch: git.branch.clone(),
                        worktree_path: git.worktree_path.clone(),
                        session_id: None,
                        last_activity: Utc::now(),
                        usage: None,
                        inbox: Some(inbox_tx),
                        finishing: p.finish_after_first_result,
                        finish_requested: false,
                        finish_reason: None,
                        outstanding: 1,
                        idle_epoch: 0,
                        idle_timer: None,
                        awaiting: 0,
                        dispatcher_approvals: approvals_capable,
                        pid: None,
                        terminal: None,
                        background_tasks: 0,
                        main_pause: MainThreadPause::default(),
                        last_hook: None,
                        recent_pre_tools: VecDeque::new(),
                    },
                );
            }
            #[cfg(test)]
            if git.worktree_path.is_some() && self.fail_after_worktree.load(Ordering::SeqCst) {
                return Err(SupervisorError::Internal("injected failure".into()));
            }
            self.publish_state(&agent_id, AgentState::Created, None)
                .await?;
            self.publish(
                &agent_id,
                EventKind::MessageUser,
                to_value(&MessagePayload {
                    text: first_message.clone(),
                    handback: None,
                }),
            )
            .await?;
            Ok(())
        }
        .await;
        if let Err(e) = registered {
            // Nothing can clean the worktree up through `worktree.remove` now.
            if let (Some(root), Some(wt)) = (&git.repo_root, &git.worktree_path) {
                if let Some(en) = self.lock().get_mut(&agent_id) {
                    en.worktree_path = None;
                }
                let (root, wt, id) = (PathBuf::from(root), PathBuf::from(wt), agent_id.clone());
                let _ = tokio::task::spawn_blocking(move || {
                    let _ = subvisor_worktree::remove(&root, &wt, true);
                    subvisor_worktree::delete_branch(&root, &id)
                })
                .await;
            }
            return Err(e);
        }

        let sink = Arc::new(BusSink {
            sup: Arc::downgrade(self),
            agent_id: agent_id.clone(),
            task_id: task_id.clone(),
            provider: p.provider.clone(),
            model: p.model.clone(),
        });
        let ctx = RunContext {
            agent_id: agent_id.clone(),
            prompt: first_message,
            model: p.model,
            cwd,
            sink,
            cancel,
            inbox,
            resume_session_id: p.resume_session_id,
            plugin_dir: self.config.plugin_dir.clone(),
            finish_after_first_result: p.finish_after_first_result,
        };

        // Created -> Running and spawn the task in one critical section, so a
        // concurrent kill either sees Created (and we skip spawning) or sees a
        // spawned task with a handle and completion signal.
        {
            let mut agents = self.lock();
            if let Some(e) = agents.get_mut(&agent_id)
                && can_transition(e.state, AgentState::Running)
            {
                e.state = AgentState::Running;
                let (done_tx, done_rx) = watch::channel(());
                let sup = Arc::clone(self);
                let id = agent_id.clone();
                let handle = tokio::spawn(async move {
                    // Dropped (signalling completion) when this task ends or is aborted.
                    let _done = done_tx;
                    sup.run_agent(&id, adapter, ctx).await;
                });
                e.handle = Some(handle);
                e.done = Some(done_rx);
            }
        }

        Ok(DispatchResult { task_id, agent_id })
    }

    /// Body of the per-agent task: publish `running`, run the adapter in an
    /// inner task (so a panic is observed), then decide the terminal state.
    async fn run_agent(&self, agent_id: &str, adapter: Arc<dyn Adapter>, ctx: RunContext) {
        let result = match self
            .publish_state(agent_id, AgentState::Running, None)
            .await
        {
            Err(e) => Err(AdapterError::Internal(anyhow::anyhow!(
                "failed to publish running state: {e}"
            ))),
            Ok(()) => {
                let inner = tokio::spawn(async move { adapter.run(ctx).await });
                if let Some(e) = self.lock().get_mut(agent_id) {
                    e.adapter_abort = Some(inner.abort_handle());
                }
                // Aborting this task (last-resort teardown) must also stop the adapter.
                let _guard = AbortOnDrop(inner.abort_handle());
                match inner.await {
                    Ok(r) => r,
                    Err(e) if e.is_panic() => {
                        Err(AdapterError::Internal(anyhow::anyhow!("adapter panicked")))
                    }
                    Err(_) => Err(AdapterError::Cancelled),
                }
            }
        };
        self.finish_from_result(agent_id, result).await;
    }

    /// Send a user message to an agent.
    ///
    /// Subvisor-run: delivered now. Claude Code takes a message sent mid-turn
    /// into the current turn or answers it as the next one (ADR-0003 findings
    /// 4 and 4b), so a running agent accepts messages too. `message.user` is persisted before the adapter sees the message.
    ///
    /// Terminal session: queued (nothing is emitted yet) and delivered by the
    /// session's next `Stop` hook, as `message.injected`.
    pub async fn inject(
        &self,
        agent_id: &str,
        text: &str,
    ) -> Result<InjectDelivery, SupervisorError> {
        self.session_only(agent_id)?;
        let _t = self.transitions.lock().await;
        let permit = {
            let mut agents = self.lock();
            let e = agents
                .get_mut(agent_id)
                .ok_or_else(|| SupervisorError::AgentNotFound(agent_id.to_string()))?;
            if e.state.is_terminal() {
                return Err(SupervisorError::AgentNotRunning(e.state));
            }
            if let Some(t) = e.terminal.as_mut() {
                if t.ending {
                    return Err(SupervisorError::Finishing);
                }
                if t.queue.len() >= INBOX_CAPACITY {
                    return Err(SupervisorError::InboxFull);
                }
                t.queue.push(text.to_string());
                return Ok(InjectDelivery::Queued);
            }
            if e.finishing {
                return Err(SupervisorError::Finishing);
            }
            let tx = e
                .inbox
                .clone()
                .ok_or(SupervisorError::AgentNotRunning(e.state))?;
            tx.try_reserve_owned().map_err(|err| match err {
                mpsc::error::TrySendError::Full(_) => SupervisorError::InboxFull,
                mpsc::error::TrySendError::Closed(_) => SupervisorError::AgentNotRunning(e.state),
            })?
        };
        self.publish(
            agent_id,
            EventKind::MessageUser,
            to_value(&MessagePayload {
                text: text.to_string(),
                handback: None,
            }),
        )
        .await?;
        // Terminal transitions need `transitions` too, so the agent is still live.
        let resumed = {
            let mut agents = self.lock();
            match agents.get_mut(agent_id) {
                Some(e) => {
                    e.outstanding += 1;
                    let resume = e.state == AgentState::Idle;
                    if resume {
                        e.state = AgentState::Running;
                        e.idle_epoch += 1;
                        if let Some(t) = e.idle_timer.take() {
                            t.abort();
                        }
                    }
                    resume
                }
                None => false,
            }
        };
        permit.send(AdapterInput::Message(text.to_string()));
        if resumed {
            self.publish_state(agent_id, AgentState::Running, None)
                .await?;
        }
        Ok(InjectDelivery::Now)
    }

    /// Close a Subvisor-run agent's conversation: send `Finish`, then wait up to
    /// 10 s for its terminal state (`completed` if the last turn succeeded,
    /// else `failed`). Returns the state reached by then. While background
    /// subagents run it returns the current state at once: the conversation
    /// closes once they are done (spec §5.3), and until then their permission
    /// requests are still asked.
    pub async fn finish(&self, agent_id: &str) -> Result<AgentState, SupervisorError> {
        self.session_only(agent_id)?;
        self.finish_inner(agent_id, None, None).await
    }

    /// `only_if_idle_epoch`: act only if the agent is still in that idle spell
    /// (the idle timer), checked under `transitions` so a racing message wins.
    async fn finish_inner(
        &self,
        agent_id: &str,
        reason: Option<&str>,
        only_if_idle_epoch: Option<u64>,
    ) -> Result<AgentState, SupervisorError> {
        let done = {
            let _t = self.transitions.lock().await;
            let mut agents = self.lock();
            let e = agents
                .get_mut(agent_id)
                .ok_or_else(|| SupervisorError::AgentNotFound(agent_id.to_string()))?;
            if e.origin != AgentOrigin::Subvisor {
                return Err(SupervisorError::NotSupportedForOrigin(e.origin));
            }
            if e.state.is_terminal() {
                return Err(SupervisorError::AgentNotRunning(e.state));
            }
            match only_if_idle_epoch {
                // The idle timer: a finish already in progress (with its own
                // reason) or a new turn wins.
                Some(epoch) => {
                    if e.finishing || e.state != AgentState::Idle || e.idle_epoch != epoch {
                        return Ok(e.state);
                    }
                    // This is that timer's own task; it ends by itself.
                    e.idle_timer = None;
                }
                None => {
                    if let Some(t) = e.idle_timer.take() {
                        t.abort();
                    }
                }
            }
            e.finishing = true;
            let background = e.background_tasks > 0;
            if !background {
                e.finish_requested = true;
            }
            if e.finish_reason.is_none() {
                e.finish_reason = reason.map(str::to_string);
            }
            // Dropping the sender closes the inbox, which also means `Finish`
            // should the queue be full.
            if let Some(tx) = e.inbox.take() {
                let _ = tx.try_send(AdapterInput::Finish);
            }
            if background {
                return Ok(e.state);
            }
            e.done.clone()
        };
        // A pending approval would block the agent from finishing.
        self.approvals.cancel_agent(agent_id);
        if let Some(done) = done {
            let _ = tokio::time::timeout(FINISH_WAIT, wait_done(done)).await;
        }
        Ok(self.state(agent_id).unwrap_or(AgentState::Completed))
    }

    /// Persist `turn.completed` for a turn that answered `messages` user
    /// messages (several when Claude Code folds a mid-turn message into the
    /// turn, ADR-0003 finding 4b; none for a background subagent's handback
    /// turn, finding 9c). Once every message sent is answered the agent moves
    /// `running → idle` (unless finishing) and the idle timer starts. An idle
    /// agent stays idle: a turn that answers no message never moves it. The
    /// main thread's Agent/Task calls that started no subagent by now never
    /// will (its stream reports no `PostToolUse` to settle them).
    async fn turn_completed(
        &self,
        agent_id: &str,
        draft: EventDraft,
        messages: u32,
    ) -> Result<(), SupervisorError> {
        let _t = self.transitions.lock().await;
        let ev = self.bus.publish(draft).await?;
        self.record(&ev);
        let idle_epoch = {
            let mut agents = self.lock();
            let Some(e) = agents.get_mut(agent_id) else {
                return Ok(());
            };
            e.outstanding = e.outstanding.saturating_sub(messages);
            if e.state == AgentState::Running && e.outstanding == 0 && !e.finishing {
                e.state = AgentState::Idle;
                e.idle_epoch += 1;
                Some(e.idle_epoch)
            } else {
                None
            }
        };
        self.forget_agent_calls(agent_id, false);
        if let Some(epoch) = idle_epoch {
            self.publish_state(agent_id, AgentState::Idle, None).await?;
            self.start_idle_timer(agent_id, epoch);
        }
        Ok(())
    }

    /// Subvisor-run agents only: a terminal session's idle spell is the
    /// developer's. Not while background tasks run: it starts once they are
    /// done (see [`Supervisor::background_tasks`]).
    fn start_idle_timer(&self, agent_id: &str, epoch: u64) {
        if self
            .lock()
            .get(agent_id)
            .is_none_or(|e| e.origin != AgentOrigin::Subvisor || e.background_tasks > 0)
        {
            return;
        }
        let me = self.me.clone();
        let id = agent_id.to_string();
        let after = self.config.idle_timeout;
        let timer = tokio::spawn({
            let id = id.clone();
            async move {
                tokio::time::sleep(after).await;
                if let Some(sup) = me.upgrade() {
                    let _ = sup
                        .finish_inner(&id, Some("idle timeout"), Some(epoch))
                        .await;
                }
            }
        });
        match self.lock().get_mut(&id) {
            Some(e) => {
                if let Some(old) = e.idle_timer.replace(timer.abort_handle()) {
                    old.abort();
                }
            }
            None => timer.abort(),
        }
    }

    /// A Subvisor-run agent's stream reports `n` background tasks running
    /// (ADR-0003 finding 9c). While any run its idle timer is off; once none
    /// do, it starts if the agent is idle.
    fn background_tasks(&self, agent_id: &str, n: u32) {
        let start = {
            let mut agents = self.lock();
            let Some(e) = agents.get_mut(agent_id) else {
                return;
            };
            e.background_tasks = n;
            if n > 0 {
                if let Some(t) = e.idle_timer.take() {
                    t.abort();
                }
                None
            } else {
                (e.state == AgentState::Idle && !e.finishing && e.idle_timer.is_none())
                    .then_some(e.idle_epoch)
            }
        };
        if let Some(epoch) = start {
            self.start_idle_timer(agent_id, epoch);
        }
    }

    /// Whether `agent_id` is a Subvisor-run agent that has not ended.
    pub(crate) fn subvisor_run_live(&self, agent_id: &str) -> bool {
        self.lock()
            .get(agent_id)
            .is_some_and(|e| e.origin == AgentOrigin::Subvisor && !e.state.is_terminal())
    }

    /// Track the agent's latest activity and cumulative usage.
    fn record(&self, ev: &Event) {
        if let Some(e) = self.lock().get_mut(&ev.agent_id) {
            e.last_activity = ev.ts;
            if let Some(u) = &ev.usage {
                let t = e.usage.get_or_insert_with(Usage::default);
                t.in_tok += u.in_tok;
                t.out_tok += u.out_tok;
                t.cache_tok += u.cache_tok;
                t.usd += u.usd;
            }
        }
    }

    /// Stop an agent and wait for its teardown. Every caller (not only the
    /// first) waits for the agent task to end: up to the kill grace (10 s),
    /// then, if the adapter had to be aborted, up to one more grace period for
    /// the agent task to record its state. The first caller takes the task
    /// handle and hands it to a detached teardown task, which aborts the
    /// adapter on timeout and makes sure `Killed` is recorded even if every
    /// caller's future is dropped mid-wait.
    ///
    /// Returns the agent's actual terminal state: `Killed` normally, but e.g.
    /// `Completed` if completion won the race with the cancel. Returns
    /// `AgentNotRunning(state)` if the agent was already terminal on entry.
    /// Terminal sessions are not Subvisor's to kill: see [`Supervisor::end_session`].
    pub async fn kill(self: &Arc<Self>, agent_id: &str) -> Result<AgentState, SupervisorError> {
        self.session_only(agent_id)?;
        let (cancel, handle, done) = {
            let mut agents = self.lock();
            let e = agents
                .get_mut(agent_id)
                .ok_or_else(|| SupervisorError::AgentNotFound(agent_id.to_string()))?;
            if e.origin != AgentOrigin::Subvisor {
                return Err(SupervisorError::NotSupportedForOrigin(e.origin));
            }
            if e.state.is_terminal() {
                return Err(SupervisorError::AgentNotRunning(e.state));
            }
            (e.cancel.clone(), e.handle.take(), e.done.clone())
        };
        // Before the cancel, so a waiting hook sees `agentStopped`, not a disconnect.
        self.approvals.cancel_agent(agent_id);
        cancel.cancel();
        let teardown = handle.map(|handle| {
            let sup = Arc::clone(self);
            let id = agent_id.to_string();
            let done = done.clone();
            // Detached: dropping this caller's future does not stop it.
            tokio::spawn(async move { sup.teardown(&id, handle, done).await })
        });
        match teardown {
            Some(t) => match t.await {
                Ok(r) => r?,
                // The teardown task panicked; record the kill here instead.
                Err(_) => {
                    self.conclude(agent_id, AgentState::Killed, Some("user"), None)
                        .await?;
                }
            },
            None => {
                if let Some(done) = done {
                    let _ = tokio::time::timeout(self.kill_grace, wait_done(done)).await;
                }
                self.conclude(agent_id, AgentState::Killed, Some("user"), None)
                    .await?;
            }
        }
        // If completion won the race, report what actually happened.
        Ok(self.state(agent_id).unwrap_or(AgentState::Killed))
    }

    /// Wait up to the kill grace for the cancelled agent task to end. On
    /// timeout abort only the inner adapter task, so the agent task records the
    /// terminal state itself (aborting the agent task could drop that publish
    /// half-way); it is aborted only if it then fails to end within another
    /// kill grace. Finally record `Killed` (a no-op if a state was recorded).
    async fn teardown(
        &self,
        agent_id: &str,
        mut handle: JoinHandle<()>,
        done: Option<watch::Receiver<()>>,
    ) -> Result<(), SupervisorError> {
        let ended = match done {
            Some(done) => tokio::time::timeout(self.kill_grace, wait_done(done))
                .await
                .is_ok(),
            None => false,
        };
        if !ended {
            let adapter = self
                .lock()
                .get(agent_id)
                .and_then(|e| e.adapter_abort.clone());
            if let Some(adapter) = adapter {
                adapter.abort();
            }
            if tokio::time::timeout(self.kill_grace, &mut handle)
                .await
                .is_err()
            {
                handle.abort();
                let _ = handle.await;
            }
        }
        self.conclude(agent_id, AgentState::Killed, Some("user"), None)
            .await
    }

    /// Refuse new dispatches and terminal-session registrations, then kill
    /// every non-terminal Subvisor-run agent concurrently, and stop the
    /// stale-subagent sweep. Terminal sessions are the developer's and keep
    /// running; the next start marks them ended.
    pub async fn shutdown(self: &Arc<Self>) {
        self.sweep_stop.cancel();
        let ids: Vec<String> = {
            let agents = self.lock();
            self.shutting_down.store(true, Ordering::SeqCst);
            agents
                .iter()
                .filter(|(_, e)| !e.state.is_terminal() && e.origin == AgentOrigin::Subvisor)
                .map(|(id, _)| id.clone())
                .collect()
        };
        join_all(
            ids.iter()
                .map(|id| Box::pin(self.kill(id)) as Pin<Box<dyn Future<Output = _> + Send + '_>>)
                .collect(),
        )
        .await;
    }

    async fn finish_from_result(&self, agent_id: &str, result: Result<(), AdapterError>) {
        let outcome = match &result {
            Ok(()) => {
                self.conclude(agent_id, AgentState::Completed, None, None)
                    .await
            }
            Err(AdapterError::Cancelled) => {
                self.conclude(agent_id, AgentState::Killed, Some("user"), None)
                    .await
            }
            Err(e) => {
                self.conclude(agent_id, AgentState::Failed, None, Some(e))
                    .await
            }
        };
        if let Err(e) = outcome {
            eprintln!("supervisor: failed to persist terminal state for {agent_id}: {e}");
        }
    }

    /// The only place a terminal state is decided. The registry lock picks the
    /// winner; losers return without publishing anything. Without an explicit
    /// `reason`, `completed`/`failed` carry the agent's finish reason, if any.
    async fn conclude(
        &self,
        agent_id: &str,
        to: AgentState,
        reason: Option<&str>,
        err: Option<&AdapterError>,
    ) -> Result<(), SupervisorError> {
        let _t = self.transitions.lock().await;
        self.conclude_locked(agent_id, to, reason, err).await
    }

    /// [`Supervisor::conclude`] for a caller already holding `transitions`.
    /// A Subvisor-run agent's subagents still running end with it (`ended`,
    /// reason `"session ended"`), and its main thread's pause is closed.
    async fn conclude_locked(
        &self,
        agent_id: &str,
        to: AgentState,
        reason: Option<&str>,
        err: Option<&AdapterError>,
    ) -> Result<(), SupervisorError> {
        let via_running;
        let subvisor_run;
        let reason = {
            let mut agents = self.lock();
            let Some(e) = agents.get_mut(agent_id) else {
                return Ok(());
            };
            if e.state.is_terminal() {
                return Ok(());
            }
            // Completing while a hook is still marked as waiting (it ended
            // without telling us) goes through `running`, which the FSM requires.
            via_running = e.state == AgentState::AwaitingApproval
                && !can_transition(e.state, to)
                && can_transition(AgentState::Running, to);
            if !via_running && !can_transition(e.state, to) {
                return Ok(());
            }
            e.state = to;
            e.inbox = None;
            e.background_tasks = 0;
            subvisor_run = e.terminal.is_none();
            if let Some(t) = e.idle_timer.take() {
                t.abort();
            }
            // An ended terminal session's queued messages can no longer be delivered.
            if let Some(t) = e.terminal.as_mut() {
                t.queue.clear();
                t.stop_requested = false;
                t.pausing = false;
                t.pause_deadline = None;
            }
            reason
                .map(str::to_string)
                .or_else(|| e.finish_reason.clone())
        };
        self.approvals.cancel_agent(agent_id);
        if subvisor_run {
            self.forget_agent_calls(agent_id, true);
            self.end_subagents_locked(agent_id).await;
            self.close_pause_locked(agent_id).await;
        }
        if via_running {
            self.publish_state(agent_id, AgentState::Running, None)
                .await?;
        }
        #[cfg(test)]
        {
            let ms = self.conclude_delay_ms.load(Ordering::SeqCst);
            if ms > 0 {
                tokio::time::sleep(Duration::from_millis(ms)).await;
            }
        }
        if to == AgentState::Failed
            && let Some(err) = err
        {
            let mut message = err.to_string();
            if let AdapterError::Process { stderr_tail, .. } = err
                && !stderr_tail.is_empty()
            {
                message.push('\n');
                message.push_str(stderr_tail);
            }
            let payload = ErrorPayload {
                message,
                code: Some(err.code().to_string()),
            };
            self.publish(agent_id, EventKind::Error, to_value(&payload))
                .await?;
        }
        self.publish_state(agent_id, to, reason.as_deref()).await
    }

    async fn publish_state(
        &self,
        agent_id: &str,
        state: AgentState,
        reason: Option<&str>,
    ) -> Result<(), SupervisorError> {
        let payload = StatePayload {
            state,
            reason: reason.map(str::to_string),
        };
        self.publish(agent_id, EventKind::State, to_value(&payload))
            .await
    }

    async fn publish(
        &self,
        agent_id: &str,
        kind: EventKind,
        payload: Value,
    ) -> Result<(), SupervisorError> {
        let (task_id, provider, model) = {
            let agents = self.lock();
            let Some(e) = agents.get(agent_id) else {
                return Ok(());
            };
            (e.task_id.clone(), e.provider.clone(), e.model.clone())
        };
        let ev = self
            .bus
            .publish(EventDraft {
                agent_id: agent_id.to_string(),
                task_id,
                provider,
                model,
                kind,
                payload,
                usage: None,
            })
            .await?;
        self.record(&ev);
        Ok(())
    }
}

/// Clients that can answer approvals, and daemon settings.
impl Supervisor {
    /// Count a connected client whose `session.hello` said `approvals: true`
    /// until the returned guard is dropped (when its connection closes).
    pub fn approvals_client_connected(&self) -> ApprovalsClientGuard {
        self.approvals_capable_clients
            .fetch_add(1, Ordering::SeqCst);
        ApprovalsClientGuard(self.approvals_capable_clients.clone())
    }

    pub fn approvals_capable_clients(&self) -> usize {
        self.approvals_capable_clients.load(Ordering::SeqCst)
    }

    /// `settings.get`.
    pub async fn settings(&self) -> Result<Settings, SupervisorError> {
        Ok(Settings {
            terminal_approval_timeout_secs: self.terminal_approval_timeout_secs().await?,
            approvals_available: self.config.plugin_dir.is_some(),
        })
    }

    /// `settings.set`: stores the timeout (capped at 3600 s) and returns the
    /// resulting settings. `approvalsAvailable` is read-only and ignored.
    pub async fn set_settings(&self, s: Settings) -> Result<Settings, SupervisorError> {
        let secs = s
            .terminal_approval_timeout_secs
            .min(MAX_TERMINAL_APPROVAL_TIMEOUT_SECS);
        self.bus
            .store()
            .set_setting(TERMINAL_TIMEOUT_KEY, &secs.to_string())
            .await?;
        self.settings().await
    }

    async fn terminal_approval_timeout_secs(&self) -> Result<u32, SupervisorError> {
        let stored = self.bus.store().get_setting(TERMINAL_TIMEOUT_KEY).await?;
        Ok(stored
            .and_then(|v| v.parse::<u32>().ok())
            .map_or(DEFAULT_TERMINAL_APPROVAL_TIMEOUT_SECS, |v| {
                v.min(MAX_TERMINAL_APPROVAL_TIMEOUT_SECS)
            }))
    }

    /// How long a terminal session's `PermissionRequest` waits for the IDE:
    /// not at all with no approvals-capable client connected or a timeout of
    /// 0, else the configured timeout. The terminal prompt is visible meanwhile.
    pub(crate) async fn terminal_wait_policy(&self) -> WaitPolicy {
        if self.approvals_capable_clients() == 0 {
            return WaitPolicy::NoWait;
        }
        let secs = self
            .terminal_approval_timeout_secs()
            .await
            .unwrap_or_else(|e| {
                eprintln!("supervisor: reading settings: {e}");
                DEFAULT_TERMINAL_APPROVAL_TIMEOUT_SECS
            });
        match secs {
            0 => WaitPolicy::NoWait,
            s => WaitPolicy::AtMost(Duration::from_secs(u64::from(s))),
        }
    }
}

/// Terminal sessions: the developer's own `claude`, observed through its hooks.
impl Supervisor {
    /// The agent id of terminal session `session_id`, registering it first if
    /// it is unknown or ended (`state created`, then `session.started`). A
    /// re-registered session keeps its agent id, so its history continues.
    /// A known session takes this hook's pid and cwd (its session directory
    /// only from `SessionStart`). `None` while shutting down, and for a late
    /// hook of an ended session's old process (no pid, or the pid it ended
    /// with, and not `SessionStart`).
    pub(crate) async fn terminal_session(
        &self,
        session_id: &str,
        info: TerminalInfo,
    ) -> Option<String> {
        let agent_id = format!("{TERMINAL_AGENT_PREFIX}{session_id}");
        // A hook still in flight from the process of a session that ended in
        // this daemon run (e.g. a `PostToolUse` or `Stop` racing End session or
        // Take over) must not bring it back as a ghost. A resumed session runs
        // in a new process (a new pid), or announces itself with `SessionStart`.
        let ghost = |e: &AgentEntry| {
            e.state.is_terminal()
                && !info.starts_session
                && (info.pid.is_none() || info.pid == e.pid)
        };
        if self.lock().get(&agent_id).is_some_and(ghost) {
            return None;
        }
        // Best effort, and off the async runtime; only needed when registering.
        let known = self
            .lock()
            .get(&agent_id)
            .is_some_and(|e| !e.state.is_terminal());
        let repo_root = if known || info.cwd.is_empty() {
            None
        } else {
            let cwd = PathBuf::from(&info.cwd);
            tokio::task::spawn_blocking(move || subvisor_worktree::repo_root(&cwd).ok())
                .await
                .ok()
                .flatten()
                .map(|p| p.to_string_lossy().into_owned())
        };
        let _t = self.transitions.lock().await;
        let started = {
            let mut agents = self.lock();
            if let Some(e) = agents.get_mut(&agent_id)
                && !e.state.is_terminal()
            {
                // The latest hook's direct parent is authoritative (ADR-0003
                // #6): the session may have been resumed in a new process.
                // A hook that could not identify it clears a possibly stale pid.
                e.pid = info.pid;
                if !info.cwd.is_empty() {
                    // A session registered from a hook without `cwd` takes the first one seen.
                    if let Some(t) = e.terminal.as_mut()
                        && (info.starts_session || t.session_cwd.is_empty())
                    {
                        t.session_cwd.clone_from(&info.cwd);
                    }
                    e.cwd = info.cwd;
                }
                if e.model.is_none() {
                    e.model = info.model;
                }
                return Some(agent_id);
            }
            // Checked again under the lock: it may have ended meanwhile.
            if agents.get(&agent_id).is_some_and(ghost) {
                return None;
            }
            if self.shutting_down.load(Ordering::SeqCst) {
                return None;
            }
            agents.insert(
                agent_id.clone(),
                AgentEntry {
                    state: AgentState::Created,
                    task_id: None,
                    provider: TERMINAL_PROVIDER.to_string(),
                    model: info.model.clone(),
                    cancel: CancellationToken::new(),
                    handle: None,
                    done: None,
                    adapter_abort: None,
                    origin: AgentOrigin::Terminal,
                    title: String::new(),
                    cwd: info.cwd.clone(),
                    repo_root,
                    branch: None,
                    worktree_path: None,
                    session_id: Some(session_id.to_string()),
                    last_activity: Utc::now(),
                    usage: None,
                    inbox: None,
                    finishing: false,
                    finish_requested: false,
                    finish_reason: None,
                    outstanding: 0,
                    idle_epoch: 0,
                    idle_timer: None,
                    awaiting: 0,
                    dispatcher_approvals: false,
                    pid: info.pid,
                    terminal: Some({
                        // A pause from before a daemon restart holds on.
                        let restored = self.holds.take_restored(&agent_id);
                        TerminalSession {
                            session_cwd: info.cwd.clone(),
                            pausing: restored.is_some(),
                            pause_deadline: restored,
                            ..TerminalSession::default()
                        }
                    }),
                    background_tasks: 0,
                    main_pause: MainThreadPause::default(),
                    last_hook: None,
                    recent_pre_tools: VecDeque::new(),
                },
            );
            SessionStartedPayload {
                session_id: session_id.to_string(),
                model: info.model,
                cwd: info.cwd,
                tools: Vec::new(),
                cli_version: None,
                origin: AgentOrigin::Terminal,
                pid: info.pid,
                transcript_path: info.transcript_path,
            }
        };
        let published = async {
            self.publish_state(&agent_id, AgentState::Created, None)
                .await?;
            self.publish(&agent_id, EventKind::SessionStarted, to_value(&started))
                .await
        };
        if let Err(e) = published.await {
            eprintln!("supervisor: failed to record terminal session {agent_id}: {e}");
        }
        Some(agent_id)
    }

    /// Run `f` on a session's [`Control`] (see [`crate::holds`]): a
    /// terminal session's, or a Subvisor-run agent's main thread's.
    pub(crate) fn session_control<R>(
        &self,
        agent_id: &str,
        f: impl FnOnce(Control<'_>) -> R,
    ) -> Option<R> {
        let mut agents = self.lock();
        let e = agents.get_mut(agent_id)?;
        let (pausing, pause_deadline, stop_requested) = match e.terminal.as_mut() {
            Some(t) => (&mut t.pausing, &mut t.pause_deadline, &mut t.stop_requested),
            None => (
                &mut e.main_pause.pausing,
                &mut e.main_pause.pause_deadline,
                &mut e.main_pause.stop_requested,
            ),
        };
        Some(f(Control {
            state: &mut e.state,
            pausing,
            pause_deadline,
            stop_requested,
        }))
    }

    /// A session's model, latest cwd and origin, for its subagents.
    pub(crate) fn session_model_cwd(
        &self,
        agent_id: &str,
    ) -> Option<(Option<String>, String, AgentOrigin)> {
        self.lock()
            .get(agent_id)
            .map(|e| (e.model.clone(), e.cwd.clone(), e.origin))
    }

    /// A hook of session `agent_id` (a terminal session or a Subvisor-run
    /// agent, from any of its threads) arrived.
    pub(crate) fn hook_seen(&self, agent_id: &str) {
        if let Some(e) = self.lock().get_mut(agent_id) {
            e.last_hook = Some(Utc::now());
        }
    }

    /// When session `agent_id` was last heard of: its latest event, or its
    /// latest hook (a subagent's included), whichever is later.
    pub(crate) fn session_last_seen(&self, agent_id: &str) -> Option<DateTime<Utc>> {
        self.lock().get(agent_id).map(|e| {
            e.last_hook
                .map_or(e.last_activity, |h| h.max(e.last_activity))
        })
    }

    /// The `claude` processes the process scan must not list: the pids of
    /// live terminal sessions, and those of terminal sessions in the log
    /// (see [`Supervisor::seed_terminal_pids`]).
    pub(crate) fn known_terminal_pids(&self) -> crate::procscan::KnownPids {
        let reporting = self
            .lock()
            .values()
            .filter(|e| e.origin == AgentOrigin::Terminal && !e.state.is_terminal())
            .filter_map(|e| e.pid)
            .collect();
        let logged = self
            .logged_terminal_pids
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        crate::procscan::KnownPids { reporting, logged }
    }

    /// At daemon start: the `claude` pid and start time of each terminal
    /// session in the log (`subvisor_store::Store::terminal_session_pids`).
    /// After a restart a session registers again only at its next hook; until
    /// then, a process with one of these pids that started no later than its
    /// session is that session, not an unconnected one.
    pub fn seed_terminal_pids(&self, pids: Vec<(u32, DateTime<Utc>)>) {
        let mut logged = self
            .logged_terminal_pids
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        for (pid, started) in pids {
            logged
                .entry(pid)
                .and_modify(|t| *t = (*t).max(started))
                .or_insert(started);
        }
    }

    /// The `claude` pid last reported by a terminal session's hooks.
    pub fn terminal_pid(&self, agent_id: &str) -> Option<u32> {
        self.lock().get(agent_id).and_then(|e| e.pid)
    }

    /// Publish an event of a terminal session as is.
    pub(crate) async fn terminal_event(&self, agent_id: &str, kind: EventKind, payload: Value) {
        if let Err(e) = self.publish(agent_id, kind, payload).await {
            eprintln!("supervisor: failed to publish {kind:?} for {agent_id}: {e}");
        }
    }

    /// `created`/`idle → running` of a terminal session, under
    /// `transitions`. Returns whether it moved. (A Subvisor-run agent's state
    /// follows its stream.)
    async fn terminal_running(&self, agent_id: &str) -> bool {
        let moved = {
            let mut agents = self.lock();
            match agents.get_mut(agent_id) {
                Some(e)
                    if e.terminal.is_some()
                        && matches!(e.state, AgentState::Created | AgentState::Idle) =>
                {
                    e.state = AgentState::Running;
                    e.outstanding = 1;
                    true
                }
                _ => false,
            }
        };
        if moved
            && let Err(e) = self
                .publish_state(agent_id, AgentState::Running, None)
                .await
        {
            eprintln!("supervisor: failed to publish running for {agent_id}: {e}");
        }
        moved
    }

    /// `UserPromptSubmit`: `message.user`, then `running`. The first prompt
    /// names the session, unless it hands a subagent's result back
    /// (`handback`: that subagent). A new turn starts, so a soft stop of the
    /// previous one (which may have ended without `Stop`, e.g. interrupted)
    /// is over.
    pub(crate) async fn terminal_prompt(
        &self,
        agent_id: &str,
        prompt: &str,
        handback: Option<String>,
    ) {
        let _t = self.transitions.lock().await;
        if let Some(e) = self.lock().get_mut(agent_id) {
            if e.title.is_empty() && !crate::subagents::is_handback(prompt) {
                e.title = title_of(prompt);
            }
            if let Some(t) = e.terminal.as_mut() {
                t.stop_requested = false;
            }
        }
        let msg = to_value(&MessagePayload {
            text: prompt.to_string(),
            handback,
        });
        self.terminal_event(agent_id, EventKind::MessageUser, msg)
            .await;
        self.terminal_running(agent_id).await;
    }

    /// A tool event: the session is working, whatever was missed before (e.g.
    /// the daemon started mid-turn).
    pub(crate) async fn terminal_activity(&self, agent_id: &str) {
        let _t = self.transitions.lock().await;
        self.terminal_running(agent_id).await;
    }

    /// A tool event of one of terminal session `agent_id`'s subagents. A
    /// session first registered by it (`created`) is working; an `idle` one
    /// stays idle, waiting on its background subagents (spec §5.3).
    pub(crate) async fn subagent_activity(&self, agent_id: &str) {
        let _t = self.transitions.lock().await;
        if self.state(agent_id) == Some(AgentState::Created) {
            self.terminal_running(agent_id).await;
        }
    }

    /// `PreToolUse` of session `agent_id` (a terminal session or a Subvisor-run
    /// agent), by `subagent` if any: remember the call, for correlating a
    /// following `PermissionRequest`. It settles no pending approval:
    /// parallel tool calls and subagents report `PreToolUse` under the same
    /// session. Returns whether a terminal session's soft stop is requested
    /// (the call is to be denied).
    pub(crate) fn record_pre_tool(
        &self,
        agent_id: &str,
        tool: ToolUse,
        subagent: Option<&str>,
    ) -> bool {
        let mut agents = self.lock();
        let Some(e) = agents.get_mut(agent_id) else {
            return false;
        };
        if e.recent_pre_tools.len() == RECENT_PRE_TOOLS {
            e.recent_pre_tools.pop_front();
        }
        e.recent_pre_tools
            .push_back((tool, subagent.map(str::to_string)));
        e.terminal.as_ref().is_some_and(|t| t.stop_requested)
    }

    /// The `PreToolUse` a session's `PermissionRequest` for `tool` (which
    /// has no id) is about: the newest remembered call with the same name and
    /// input (ADR-0003 decision 3). Returns `tool` with that call's id, and
    /// the subagent that made it (`None`: the main thread, or no match).
    pub(crate) fn pre_tool_of(
        &self,
        agent_id: &str,
        mut tool: ToolUse,
    ) -> (ToolUse, Option<String>) {
        let agents = self.lock();
        let found = agents.get(agent_id).and_then(|e| {
            e.recent_pre_tools
                .iter()
                .rev()
                .find(|(pre, _)| pre.name == tool.name && pre.input == tool.input)
        });
        let Some((pre, subagent)) = found else {
            return (tool, None);
        };
        tool.id.clone_from(&pre.id);
        (tool, subagent.clone())
    }

    /// What a subagent's `PermissionRequest` in terminal session `agent_id`
    /// needs: the session's stamps and cancel token. Unlike
    /// [`Supervisor::begin_approval`] it leaves the session's state alone: its
    /// main thread is not the one waiting. `None` if the session is unknown,
    /// ended or being stopped.
    pub(crate) fn terminal_approval_target(&self, agent_id: &str) -> Option<ApprovalTarget> {
        let agents = self.lock();
        let e = agents.get(agent_id)?;
        if e.state.is_terminal() || e.cancel.is_cancelled() {
            return None;
        }
        Some(ApprovalTarget {
            task_id: e.task_id.clone(),
            provider: e.provider.clone(),
            model: e.model.clone(),
            cancel: e.cancel.clone(),
            subvisor_wait: WaitPolicy::UntilAnswered,
        })
    }

    /// `PostToolUse`/`PermissionDenied`: the developer answered this call's
    /// prompt in the terminal.
    pub(crate) fn terminal_tool_settled(&self, agent_id: &str, tool: &ToolUse) {
        let answered = {
            let mut agents = self.lock();
            let Some(t) = agents.get_mut(agent_id).and_then(|e| e.terminal.as_mut()) else {
                return;
            };
            let (hit, keep) = std::mem::take(&mut t.pending)
                .into_iter()
                .partition(|(_, call)| call.same_call(tool));
            t.pending = keep;
            hit
        };
        self.answered_in_terminal(answered);
    }

    fn answered_in_terminal(&self, approvals: Vec<(String, ToolUse)>) {
        for (id, _) in approvals {
            self.approvals
                .resolve_external(&id, ApprovalResolver::AnsweredInTerminal);
        }
    }

    /// Register a terminal session's approval `req` (the session's, or a
    /// subagent's: `req.agent_id`) for `tool`, matched by
    /// [`Supervisor::pre_tool_of`]. The session correlates it with
    /// its terminal answers either way. Done under the registry lock, so a
    /// terminal answer arriving at any point after this finds the approval.
    pub(crate) fn terminal_register_approval(
        &self,
        agent_id: &str,
        req: NewApproval,
        tool: ToolUse,
    ) -> Option<RegisteredApproval> {
        let mut agents = self.lock();
        let t = agents.get_mut(agent_id)?.terminal.as_mut()?;
        let registered = self.approvals.register(req);
        t.pending.push((registered.id().to_string(), tool));
        Some(registered)
    }

    /// The approval's hook has its answer: stop correlating it.
    pub(crate) fn terminal_approval_done(&self, agent_id: &str, approval_id: &str) {
        if let Some(t) = self
            .lock()
            .get_mut(agent_id)
            .and_then(|e| e.terminal.as_mut())
        {
            t.pending.retain(|(id, _)| id != approval_id);
        }
    }

    /// `Stop`: pending approvals were settled in the terminal, and a soft
    /// stop is over. With messages queued, they are delivered (returns the
    /// hook output blocking the stop with them, and the turn goes on);
    /// otherwise `turn.completed`, then `idle` (once no `PermissionRequest`
    /// hook is still running).
    ///
    /// Each block takes the queue it delivers, so a chained `Stop`
    /// (`stop_hook_active: true`) blocks again only for messages queued since:
    /// at most one block per non-empty queue, never a loop.
    pub(crate) async fn terminal_stop(&self, agent_id: &str) -> Option<Value> {
        let answered = self
            .lock()
            .get_mut(agent_id)
            .and_then(|e| e.terminal.as_mut())
            .map(|t| std::mem::take(&mut t.pending))
            .unwrap_or_default();
        self.answered_in_terminal(answered);
        // Under `transitions`, like `inject`, so `message.injected` follows the queue order.
        let _t = self.transitions.lock().await;
        let queued = self
            .lock()
            .get_mut(agent_id)
            .and_then(|e| e.terminal.as_mut())
            .map(|t| {
                t.stop_requested = false;
                // A session being ended is not kept going; Take over sends its queue.
                if t.ending {
                    Vec::new()
                } else {
                    std::mem::take(&mut t.queue)
                }
            })
            .unwrap_or_default();
        if !queued.is_empty() {
            for text in &queued {
                let msg = to_value(&MessagePayload {
                    text: text.clone(),
                    handback: None,
                });
                self.terminal_event(agent_id, EventKind::MessageInjected, msg)
                    .await;
            }
            // E.g. registered mid-turn (still `created`): it is working now.
            self.terminal_running(agent_id).await;
            return Some(crate::terminal::stop_block_output(&queued));
        }
        let done = to_value(&TurnCompletedPayload {
            ok: true,
            subtype: "stop".into(),
        });
        self.terminal_event(agent_id, EventKind::TurnCompleted, done)
            .await;
        let idle = {
            let mut agents = self.lock();
            match agents.get_mut(agent_id) {
                Some(e) => {
                    e.outstanding = 0;
                    let idle = matches!(e.state, AgentState::Created | AgentState::Running);
                    if idle {
                        e.state = AgentState::Idle;
                        e.idle_epoch += 1;
                    }
                    idle
                }
                None => false,
            }
        };
        if idle && let Err(e) = self.publish_state(agent_id, AgentState::Idle, None).await {
            eprintln!("supervisor: failed to publish idle for {agent_id}: {e}");
        }
        None
    }

    /// `SessionEnd` (or End session without one): `session.ended {reason}`,
    /// its subagents still running `ended` (reason `"session ended"`), its
    /// main thread's hold released, then `ended`. Nothing if the session has
    /// ended already.
    pub(crate) async fn terminal_end(&self, agent_id: &str, reason: &str) {
        // Checked and recorded under `transitions`, so a `SessionEnd` racing
        // End session records one `session.ended`.
        let _t = self.transitions.lock().await;
        if self.state(agent_id).is_none_or(|s| s.is_terminal()) {
            return;
        }
        let ended = to_value(&SessionEndedPayload {
            reason: reason.to_string(),
            taken_over_by: None,
        });
        self.terminal_event(agent_id, EventKind::SessionEnded, ended)
            .await;
        self.forget_agent_calls(agent_id, true);
        self.end_subagents_locked(agent_id).await;
        self.close_pause_locked(agent_id).await;
        if let Err(e) = self
            .conclude_locked(agent_id, AgentState::Ended, Some(reason), None)
            .await
        {
            eprintln!("supervisor: failed to record ended for {agent_id}: {e}");
        }
        if let Some(e) = self.lock().get(agent_id)
            && e.state.is_terminal()
        {
            e.cancel.cancel();
        }
    }
}

/// Controlling agents from a client: `agent.stop`, `agent.endSession`, `agent.takeOver`.
impl Supervisor {
    /// `agent.stop`. Subvisor-run agents: [`Supervisor::kill`]. Terminal sessions:
    /// a soft stop, denying every `PreToolUse` until the turn ends (its next
    /// `Stop`), and a stop of every subagent still running. Subagents: denied
    /// at their next `PreToolUse`. Returns the current state; a session not
    /// in a turn (`idle`, or `created` before its first prompt) with no
    /// subagent running is `AgentNotRunning`. See [`crate::holds`].
    pub async fn stop(self: &Arc<Self>, agent_id: &str) -> Result<AgentState, SupervisorError> {
        if agent_id.starts_with(SUBAGENT_AGENT_PREFIX) {
            return self.stop_subagent(agent_id).await;
        }
        {
            // Under `transitions`, like the `Stop` hook: a stop decided after
            // that turn ended sees `idle`, never re-arms a finished turn.
            let _t = self.transitions.lock().await;
            let session = {
                let agents = self.lock();
                let e = agents
                    .get(agent_id)
                    .ok_or_else(|| SupervisorError::AgentNotFound(agent_id.to_string()))?;
                e.terminal.is_some().then_some(e.state)
            };
            if let Some(state) = session {
                return self.stop_session_locked(agent_id, state).await;
            }
        }
        self.kill(agent_id).await
    }

    /// `agent.endSession`: end a terminal session's `claude` process. It
    /// gets SIGINT (an interactive session ends gracefully on it), then, if
    /// neither its `SessionEnd` arrived nor it exited within the grace
    /// ([`SupervisorConfig::end_session_grace`], 5 s), SIGTERM and the grace
    /// again. Only one End session or Take over runs at a time per session
    /// (a second one gets `AgentNotRunning`). The pid is verified before each
    /// signal, so a pid reused by another process is never signalled. Returns
    /// `ended`, with the `SessionEnd` reason if it arrived, else `"signalled"`.
    ///
    /// Runs detached: dropping the caller's future (e.g. its connection
    /// closed) does not stop it half-way.
    pub async fn end_session(&self, agent_id: &str) -> Result<AgentState, SupervisorError> {
        self.session_only(agent_id)?;
        let sup = self.arc().ok_or(SupervisorError::ShuttingDown)?;
        let id = agent_id.to_string();
        tokio::spawn(async move { sup.end_session_inner(&id).await })
            .await
            .unwrap_or_else(|e| Err(SupervisorError::Internal(format!("end session: {e}"))))
    }

    async fn end_session_inner(&self, agent_id: &str) -> Result<AgentState, SupervisorError> {
        let ending = self.begin_end(agent_id)?;
        self.finish_end(agent_id, ending, false).await
    }

    /// Reserve ending terminal session `agent_id`: only one End session or
    /// Take over at a time (a second one gets `AgentNotRunning`). Pair with
    /// [`Supervisor::finish_end`] or [`Supervisor::abort_end`].
    fn begin_end(&self, agent_id: &str) -> Result<Ending, SupervisorError> {
        let mut agents = self.lock();
        let e = agents
            .get_mut(agent_id)
            .ok_or_else(|| SupervisorError::AgentNotFound(agent_id.to_string()))?;
        if e.origin != AgentOrigin::Terminal || cfg!(not(unix)) {
            return Err(SupervisorError::NotSupportedForOrigin(e.origin));
        }
        let state = e.state;
        let Some(t) = e
            .terminal
            .as_mut()
            .filter(|t| !t.ending && !state.is_terminal())
        else {
            return Err(SupervisorError::AgentNotRunning(state));
        };
        t.ending = true;
        Ok(Ending {
            pid: e.pid,
            ended: e.cancel.clone(),
            queued: t.queue.clone(),
            session_id: e.session_id.clone(),
            cwd: t.session_cwd.clone(),
            model: e.model.clone(),
        })
    }

    /// Release a [`Supervisor::begin_end`] reservation that did not end the session.
    fn abort_end(&self, agent_id: &str) {
        if let Some(t) = self
            .lock()
            .get_mut(agent_id)
            .and_then(|e| e.terminal.as_mut())
        {
            t.ending = false;
        }
    }

    /// Signal and wait (see [`Supervisor::end_session`]). With
    /// `until_exit`, `SessionEnd` alone is not enough: the process must also
    /// be gone (Take over must not resume a session its process still runs).
    /// On failure the reservation is released and the session is untouched.
    async fn finish_end(
        &self,
        agent_id: &str,
        ending: Ending,
        until_exit: bool,
    ) -> Result<AgentState, SupervisorError> {
        let r = self.signal_end(agent_id, &ending, until_exit).await;
        if r.is_err() {
            self.abort_end(agent_id);
        }
        r
    }

    #[cfg(unix)]
    async fn signal_end(
        &self,
        agent_id: &str,
        ending: &Ending,
        until_exit: bool,
    ) -> Result<AgentState, SupervisorError> {
        use crate::terminal::{EndSignal, PidCheck, check_pid_async, send, wait_gone};
        let grace = self.config.end_session_grace;
        let pid = ending.pid.ok_or_else(|| {
            SupervisorError::NoProcess("the session's hooks reported no claude pid".into())
        })?;
        if check_pid_async(pid).await != PidCheck::Claude || !send(pid, EndSignal::Interrupt) {
            return Err(SupervisorError::NoProcess(format!(
                "pid {pid} is not a claude process of this user"
            )));
        }
        let ended = (!until_exit).then_some(&ending.ended);
        if !wait_gone(pid, ended, grace).await {
            if check_pid_async(pid).await == PidCheck::Claude {
                send(pid, EndSignal::Terminate);
            }
            if !wait_gone(pid, ended, grace).await {
                return Err(SupervisorError::ProcessDidNotExit(pid));
            }
        }
        // A no-op if `SessionEnd` already ended it.
        self.terminal_end(agent_id, "signalled").await;
        Ok(self.state(agent_id).unwrap_or(AgentState::Ended))
    }

    #[cfg(not(unix))]
    async fn signal_end(
        &self,
        _agent_id: &str,
        _ending: &Ending,
        _until_exit: bool,
    ) -> Result<AgentState, SupervisorError> {
        Err(SupervisorError::NotSupportedForOrigin(
            AgentOrigin::Terminal,
        ))
    }

    /// `agent.takeOver`: end the session like [`Supervisor::end_session`]
    /// (but waiting for its process to exit), then resume it as a Subvisor-run
    /// conversation (`claude -p --resume`, same cwd, the session's model)
    /// whose first message is `message`, then the messages still queued for
    /// the session, else "Continue where you left off.". Records
    /// `session.ended {reason: "taken over", takenOverBy}` on the terminal
    /// session and returns the new agent's id.
    ///
    /// Unknown agents and Subvisor-run agents get their usual errors; every other
    /// failure (including another End session or Take over in progress) is
    /// `TakeoverFailed` with the cause. What resuming needs is checked first,
    /// and a failed End session leaves the session untouched.
    /// Runs detached, like [`Supervisor::end_session`].
    pub async fn take_over(
        self: &Arc<Self>,
        agent_id: &str,
        message: Option<String>,
    ) -> Result<String, SupervisorError> {
        self.take_over_from(agent_id, message, false).await
    }

    /// [`Supervisor::take_over`] for a client whose `session.hello` said
    /// `approvals: approvals_capable`; the new agent is dispatched for it
    /// (see [`Supervisor::dispatch_from`]).
    pub async fn take_over_from(
        self: &Arc<Self>,
        agent_id: &str,
        message: Option<String>,
        approvals_capable: bool,
    ) -> Result<String, SupervisorError> {
        self.session_only(agent_id)?;
        let sup = Arc::clone(self);
        let id = agent_id.to_string();
        let r =
            tokio::spawn(async move { sup.take_over_inner(&id, message, approvals_capable).await })
                .await
                .unwrap_or_else(|e| Err(SupervisorError::takeover_failed(e.to_string())));
        r.map_err(|e| match e {
            SupervisorError::TakeoverFailed { message, .. } => {
                let (session_id, cwd) = self.resume_target(agent_id);
                SupervisorError::TakeoverFailed {
                    message,
                    session_id,
                    cwd,
                }
            }
            other => other,
        })
    }

    /// A terminal session's id and own directory (see
    /// [`TerminalSession::session_cwd`]), as far as they are known.
    fn resume_target(&self, agent_id: &str) -> (Option<String>, Option<String>) {
        let agents = self.lock();
        let Some(e) = agents.get(agent_id) else {
            return (None, None);
        };
        let cwd = e
            .terminal
            .as_ref()
            .map(|t| t.session_cwd.clone())
            .filter(|c| !c.is_empty());
        (e.session_id.clone(), cwd)
    }

    async fn take_over_inner(
        self: &Arc<Self>,
        agent_id: &str,
        message: Option<String>,
        approvals_capable: bool,
    ) -> Result<String, SupervisorError> {
        let failed = |e: SupervisorError| SupervisorError::takeover_failed(e.to_string());
        let ending = self.begin_end(agent_id).map_err(|e| match e {
            SupervisorError::AgentNotFound(_) | SupervisorError::NotSupportedForOrigin(_) => e,
            other => failed(other),
        })?;
        let checked = (|| {
            let session_id = ending
                .session_id
                .clone()
                .filter(|s| valid_session_id(s))
                .ok_or_else(|| SupervisorError::takeover_failed("no valid session id"))?;
            if !self.adapters.contains_key(TERMINAL_PROVIDER) {
                return Err(failed(SupervisorError::UnknownProvider(
                    TERMINAL_PROVIDER.into(),
                )));
            }
            let dir = PathBuf::from(&ending.cwd);
            if !dir.is_absolute() || !dir.is_dir() {
                return Err(failed(SupervisorError::InvalidCwd(ending.cwd.clone())));
            }
            Ok(session_id)
        })();
        let session_id = match checked {
            Ok(id) => id,
            Err(e) => {
                self.abort_end(agent_id);
                return Err(e);
            }
        };
        let prompt = crate::terminal::take_over_prompt(message.as_deref(), &ending.queued);
        let model = ending.model.clone().filter(|m| valid_model(m));
        let cwd = ending.cwd.clone();
        self.finish_end(agent_id, ending, true)
            .await
            .map_err(failed)?;
        let new_agent_id = self
            .dispatch_from(
                DispatchParams {
                    prompt,
                    provider: TERMINAL_PROVIDER.into(),
                    model,
                    cwd,
                    context: None,
                    worktree: false,
                    finish_after_first_result: false,
                    resume_session_id: Some(session_id),
                },
                approvals_capable,
            )
            .await
            .map_err(failed)?
            .agent_id;
        let ended = to_value(&SessionEndedPayload {
            reason: "taken over".into(),
            taken_over_by: Some(new_agent_id.clone()),
        });
        self.terminal_event(agent_id, EventKind::SessionEnded, ended)
            .await;
        Ok(new_agent_id)
    }
}

/// At daemon start: agents a previous run left non-terminal can never finish
/// under this one. Terminal sessions (`term_*`) and their subagents (`sub_*`)
/// become `ended` (a later hook re-registers them), Subvisor-run agents `failed`,
/// both with reason `"daemon restarted"`. Returns the agent ids changed.
pub async fn reconcile(bus: &EventBus) -> Result<Vec<String>, StoreError> {
    let orphans = bus.store().agents_without_terminal_state().await?;
    let mut changed = Vec::with_capacity(orphans.len());
    for o in orphans {
        let state = if o.agent_id.starts_with(TERMINAL_AGENT_PREFIX)
            || o.agent_id.starts_with(SUBAGENT_AGENT_PREFIX)
        {
            AgentState::Ended
        } else {
            AgentState::Failed
        };
        let payload = StatePayload {
            state,
            reason: Some("daemon restarted".into()),
        };
        bus.publish(EventDraft {
            agent_id: o.agent_id.clone(),
            task_id: o.task_id,
            provider: o.provider,
            model: o.model,
            kind: EventKind::State,
            payload: to_value(&payload),
            usage: None,
        })
        .await?;
        changed.push(o.agent_id);
    }
    Ok(changed)
}

/// Resolves once the agent task has ended (its `done` sender is dropped).
async fn wait_done(mut done: watch::Receiver<()>) {
    while done.changed().await.is_ok() {}
}

fn to_value<T: serde::Serialize>(v: &T) -> Value {
    serde_json::to_value(v).unwrap_or(Value::Null)
}

/// Minimal join-all so subvisor-core needn't depend on `futures`.
async fn join_all<'a, T>(futs: Vec<Pin<Box<dyn Future<Output = T> + Send + 'a>>>) {
    let mut futs: Vec<_> = futs.into_iter().map(Some).collect();
    std::future::poll_fn(|cx| {
        let mut pending = false;
        for slot in &mut futs {
            if let Some(f) = slot {
                if f.as_mut().poll(cx).is_ready() {
                    *slot = None;
                } else {
                    pending = true;
                }
            }
        }
        if pending {
            Poll::Pending
        } else {
            Poll::Ready(())
        }
    })
    .await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use subvisor_store::Store;

    /// The M2a errors' JSON-RPC codes.
    #[test]
    fn subagent_errors_have_their_rpc_codes() {
        let kind = SupervisorError::NotSupportedForKind(AgentKind::Subagent);
        assert_eq!(kind.rpc_code(), codes::NOT_SUPPORTED_FOR_KIND);
        assert_eq!(kind.rpc_code(), -32016);
        let none = SupervisorError::NoResult("sub_x".into());
        assert_eq!(none.rpc_code(), codes::NO_RESULT);
        assert_eq!(none.rpc_code(), -32017);
    }

    /// Ignores cancel and completes successfully 100 ms after starting.
    struct LateOkAdapter;

    #[async_trait]
    impl Adapter for LateOkAdapter {
        fn provider(&self) -> &'static str {
            "lateok"
        }
        async fn run(&self, _ctx: RunContext) -> Result<(), AdapterError> {
            tokio::time::sleep(Duration::from_millis(100)).await;
            Ok(())
        }
    }

    /// Runs until cancelled.
    struct WaitAdapter;

    #[async_trait]
    impl Adapter for WaitAdapter {
        fn provider(&self) -> &'static str {
            "wait"
        }
        async fn run(&self, ctx: RunContext) -> Result<(), AdapterError> {
            ctx.cancel.cancelled().await;
            Err(AdapterError::Cancelled)
        }
    }

    /// Ignores cancel and never ends by itself (only an abort stops it).
    struct DeafAdapter;

    #[async_trait]
    impl Adapter for DeafAdapter {
        fn provider(&self) -> &'static str {
            "deaf"
        }
        async fn run(&self, _ctx: RunContext) -> Result<(), AdapterError> {
            std::future::pending().await
        }
    }

    /// A running agent whose cancel token can fire while it stays live, as
    /// between a kill's cancel and the adapter stopping. Dispatched by an
    /// approvals-capable client, so its permission requests wait.
    async fn deaf_agent() -> (Arc<Supervisor>, Arc<EventBus>, String) {
        let store = Store::open_memory().await.unwrap();
        let bus = Arc::new(EventBus::new(store, 64));
        let sup = Supervisor::with_kill_grace(
            bus.clone(),
            vec![Arc::new(DeafAdapter)],
            SupervisorConfig::default(),
            Duration::from_millis(100),
        );
        let id = sup
            .dispatch_from(
                DispatchParams {
                    prompt: "p".into(),
                    provider: "deaf".into(),
                    model: None,
                    cwd: std::env::temp_dir().to_string_lossy().into_owned(),
                    context: None,
                    worktree: false,
                    finish_after_first_result: false,
                    resume_session_id: None,
                },
                true,
            )
            .await
            .unwrap()
            .agent_id;
        tokio::time::sleep(Duration::from_millis(20)).await;
        (sup, bus, id)
    }

    fn git(dir: &Path, args: &[&str]) -> String {
        let o = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
            .args(args)
            .output()
            .unwrap();
        assert!(o.status.success(), "{o:?}");
        String::from_utf8_lossy(&o.stdout).to_string()
    }

    fn git_repo() -> (tempfile::TempDir, PathBuf) {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().canonicalize().unwrap();
        git(&root, &["init", "-q"]);
        std::fs::write(root.join("a"), "a").unwrap();
        git(&root, &["add", "."]);
        git(&root, &["commit", "-q", "-m", "i"]);
        (d, root)
    }

    /// A caller dropped between `worktree add` and registration (e.g. its
    /// request aborted after the connection closed) does not orphan the
    /// worktree: the dispatch runs to completion on its own.
    #[tokio::test]
    async fn dropped_dispatch_caller_does_not_orphan_worktree() {
        let (_d, root) = git_repo();
        let store = Store::open_memory().await.unwrap();
        let bus = Arc::new(EventBus::new(store, 64));
        let sup = Supervisor::new(
            bus,
            vec![Arc::new(WaitAdapter)],
            SupervisorConfig::default(),
        );
        sup.dispatch_delay_ms.store(300, Ordering::SeqCst);
        let caller = {
            let sup = sup.clone();
            let cwd = root.to_string_lossy().into_owned();
            tokio::spawn(async move {
                sup.dispatch(DispatchParams {
                    prompt: "p".into(),
                    provider: "wait".into(),
                    model: None,
                    cwd,
                    context: None,
                    worktree: true,
                    finish_after_first_result: false,
                    resume_session_id: None,
                })
                .await
            })
        };
        // The worktree exists; the agent is not registered yet.
        let wts = root.join(".subvisor/worktrees");
        for _ in 0..500 {
            if wts.exists() && std::fs::read_dir(&wts).unwrap().next().is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(sup.list().is_empty());
        caller.abort();
        let _ = caller.await;
        tokio::time::sleep(Duration::from_millis(600)).await;
        let list = sup.list();
        assert_eq!(list.len(), 1, "the dispatch was cut short");
        let wt = list[0].worktree_path.clone().expect("worktree recorded");
        assert!(Path::new(&wt).is_dir());
        sup.kill(&list[0].agent_id).await.unwrap();
    }

    /// A worktree agent dispatched from a subdirectory of the repository runs
    /// in the same subdirectory of its worktree (created when git doesn't
    /// track it), not at the worktree's root.
    #[tokio::test]
    async fn worktree_agent_runs_in_the_matching_subdirectory() {
        let (d, root) = git_repo();
        std::fs::create_dir_all(root.join("app/src")).unwrap();
        std::fs::write(root.join("app/src/m.kt"), "m").unwrap();
        git(&root, &["add", "."]);
        git(&root, &["commit", "-q", "-m", "app"]);
        std::fs::create_dir_all(root.join("untracked")).unwrap();
        let store = Store::open_memory().await.unwrap();
        let bus = Arc::new(EventBus::new(store, 64));
        let sup = Supervisor::new(
            bus,
            vec![Arc::new(WaitAdapter)],
            SupervisorConfig::default(),
        );
        // Through the temp dir's non-canonical path when there is one (macOS: /var -> /private/var).
        let via = d.path().to_path_buf();
        for (sub, from) in [("app", &via), ("untracked", &via), ("", &root)] {
            let id = sup
                .dispatch(DispatchParams {
                    prompt: "p".into(),
                    provider: "wait".into(),
                    model: None,
                    cwd: from.join(sub).to_string_lossy().into_owned(),
                    context: None,
                    worktree: true,
                    finish_after_first_result: false,
                    resume_session_id: None,
                })
                .await
                .unwrap()
                .agent_id;
            let a = sup.list().into_iter().find(|a| a.agent_id == id).unwrap();
            let wt = PathBuf::from(a.worktree_path.clone().expect("worktree"));
            let expected = if sub.is_empty() {
                wt.clone()
            } else {
                wt.join(sub)
            };
            assert_eq!(PathBuf::from(&a.cwd), expected, "cwd for {sub:?}");
            assert!(expected.is_dir(), "{expected:?} exists");
            assert_eq!(
                a.repo_root.as_deref(),
                Some(root.to_string_lossy().as_ref())
            );
            sup.kill(&id).await.unwrap();
        }
    }

    #[tokio::test]
    async fn failed_dispatch_removes_its_worktree_and_branch() {
        let (_d, root) = git_repo();

        let store = Store::open_memory().await.unwrap();
        let bus = Arc::new(EventBus::new(store, 64));
        let sup = Supervisor::new(
            bus,
            vec![Arc::new(WaitAdapter)],
            SupervisorConfig::default(),
        );
        sup.fail_after_worktree.store(true, Ordering::SeqCst);
        let err = sup
            .dispatch(DispatchParams {
                prompt: "p".into(),
                provider: "wait".into(),
                model: None,
                cwd: root.to_string_lossy().into_owned(),
                context: None,
                worktree: true,
                finish_after_first_result: false,
                resume_session_id: None,
            })
            .await
            .unwrap_err();
        assert!(matches!(err, SupervisorError::Internal(_)));
        let wts = root.join(".subvisor/worktrees");
        assert!(!wts.exists() || std::fs::read_dir(&wts).unwrap().next().is_none());
        assert_eq!(git(&root, &["branch", "--list", "subvisor/*"]).trim(), "");
        assert_eq!(git(&root, &["worktree", "list"]).lines().count(), 1);
    }

    async fn waiting_agent() -> (Arc<Supervisor>, Arc<EventBus>, String) {
        let store = Store::open_memory().await.unwrap();
        let bus = Arc::new(EventBus::new(store, 64));
        let sup = Supervisor::new(
            bus.clone(),
            vec![Arc::new(WaitAdapter)],
            SupervisorConfig::default(),
        );
        let id = sup
            .dispatch(DispatchParams {
                prompt: "p".into(),
                provider: "wait".into(),
                model: None,
                cwd: std::env::temp_dir().to_string_lossy().into_owned(),
                context: None,
                worktree: false,
                finish_after_first_result: false,
                resume_session_id: None,
            })
            .await
            .unwrap()
            .agent_id;
        // Let the agent task publish `running`.
        tokio::time::sleep(Duration::from_millis(20)).await;
        (sup, bus, id)
    }

    async fn states(bus: &EventBus, id: &str) -> Vec<AgentState> {
        bus.store()
            .events_after(Some(id), 0, 100)
            .await
            .unwrap()
            .into_iter()
            .filter(|e| e.kind == EventKind::State)
            .map(|e| {
                serde_json::from_value::<StatePayload>(e.payload)
                    .unwrap()
                    .state
            })
            .collect()
    }

    fn turn_completed_draft(sup: &Supervisor, id: &str) -> EventDraft {
        let task_id = sup.lock().get(id).unwrap().task_id.clone();
        EventDraft {
            agent_id: id.to_string(),
            task_id,
            provider: "wait".into(),
            model: None,
            kind: EventKind::TurnCompleted,
            payload: serde_json::json!({"ok": true, "subtype": "success"}),
            usage: None,
        }
    }

    /// A turn that completes while a hook is still waiting leaves the agent
    /// `awaitingApproval`; when the hook ends it goes straight to `idle`.
    #[tokio::test]
    async fn turn_completed_while_awaiting_ends_idle() {
        let (sup, bus, id) = waiting_agent().await;
        assert!(sup.begin_approval(&id).await.is_some());
        sup.turn_completed(&id, turn_completed_draft(&sup, &id), 1)
            .await
            .unwrap();
        assert_eq!(sup.state(&id), Some(AgentState::AwaitingApproval));
        sup.end_approval(&id).await;
        assert_eq!(sup.state(&id), Some(AgentState::Idle));
        assert_eq!(
            states(&bus, &id).await,
            vec![
                AgentState::Created,
                AgentState::Running,
                AgentState::AwaitingApproval,
                AgentState::Idle
            ]
        );
        sup.kill(&id).await.unwrap();
    }

    /// Completion decided while still `awaitingApproval` is recorded via
    /// `running` (the FSM has no `awaitingApproval → completed`).
    #[tokio::test]
    async fn completion_while_awaiting_is_recorded() {
        let (sup, bus, id) = waiting_agent().await;
        assert!(sup.begin_approval(&id).await.is_some());
        sup.conclude(&id, AgentState::Completed, None, None)
            .await
            .unwrap();
        assert_eq!(
            states(&bus, &id).await,
            vec![
                AgentState::Created,
                AgentState::Running,
                AgentState::AwaitingApproval,
                AgentState::Running,
                AgentState::Completed
            ]
        );
        // The hook ending afterwards changes nothing.
        sup.end_approval(&id).await;
        assert_eq!(sup.state(&id), Some(AgentState::Completed));
        assert!(sup.begin_approval(&id).await.is_none());
    }

    fn permission_request(agent_id: &str) -> subvisor_protocol::rpc::HookReportParams {
        subvisor_protocol::rpc::HookReportParams {
            event: "PermissionRequest".into(),
            payload: serde_json::json!({"tool_name": "Bash", "tool_input": {"command": "ls"}}),
            subvisor_agent_id: Some(agent_id.to_string()),
            claude_pid: None,
            hooks_template: Some(subvisor_protocol::HOOKS_TEMPLATE_VERSION),
        }
    }

    fn hook_ctx() -> crate::RequestCtx {
        crate::RequestCtx {
            conn_closed: CancellationToken::new(),
            approvals_capable: false,
        }
    }

    async fn resolved(bus: &EventBus, id: &str) -> Vec<Value> {
        bus.store()
            .events_after(Some(id), 0, 100)
            .await
            .unwrap()
            .into_iter()
            .filter(|e| e.kind == EventKind::ApprovalResolved)
            .map(|e| e.payload)
            .collect()
    }

    /// A Subvisor-run agent whose cancel token fired is not asked anything.
    #[tokio::test]
    async fn permission_request_after_cancel_is_refused() {
        let (sup, bus, id) = deaf_agent().await;
        let cancel = sup.lock().get(&id).unwrap().cancel.clone();
        cancel.cancel();
        let out = tokio::time::timeout(
            Duration::from_secs(1),
            crate::hooks::handle_hook(&sup, permission_request(&id), hook_ctx()),
        )
        .await
        .expect("must not wait");
        assert_eq!(out.output, None);
        assert!(sup.approvals().pending().is_empty());
        assert!(resolved(&bus, &id).await.is_empty());
        assert_eq!(sup.state(&id), Some(AgentState::Running));
        sup.kill(&id).await.unwrap();
    }

    /// The agent's cancel firing while a hook waits resolves it as `agentStopped`.
    #[tokio::test]
    async fn agent_cancel_while_waiting_is_agent_stopped() {
        let (sup, bus, id) = deaf_agent().await;
        let h = {
            let sup = sup.clone();
            let id = id.clone();
            tokio::spawn(async move {
                crate::hooks::handle_hook(&sup, permission_request(&id), hook_ctx()).await
            })
        };
        for _ in 0..500 {
            if !sup.approvals().pending().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let cancel = sup.lock().get(&id).unwrap().cancel.clone();
        cancel.cancel();
        let out = tokio::time::timeout(Duration::from_secs(5), h)
            .await
            .unwrap()
            .unwrap()
            .output
            .unwrap();
        assert_eq!(out["hookSpecificOutput"]["decision"]["behavior"], "deny");
        let r = resolved(&bus, &id).await;
        assert_eq!(r.len(), 1);
        assert_eq!(r[0]["by"], "agentStopped");
        sup.kill(&id).await.unwrap();
    }

    /// While a Subvisor-run agent is finishing, new permission requests are
    /// denied at once with an agent-stopping message.
    #[tokio::test]
    async fn permission_request_while_finishing_is_denied() {
        let (sup, bus, id) = waiting_agent().await;
        // `WaitAdapter` ignores `Finish`, so the agent stays finishing.
        let finishing = {
            let sup = sup.clone();
            let id = id.clone();
            tokio::spawn(async move { sup.finish(&id).await })
        };
        for _ in 0..500 {
            if sup.lock().get(&id).unwrap().finish_requested {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let out = tokio::time::timeout(
            Duration::from_secs(1),
            crate::hooks::handle_hook(&sup, permission_request(&id), hook_ctx()),
        )
        .await
        .expect("must not wait")
        .output
        .unwrap();
        assert_eq!(
            out["hookSpecificOutput"]["decision"],
            serde_json::json!({"behavior": "deny",
                "message": "Subvisor is ending this agent; no further actions are allowed."})
        );
        let r = resolved(&bus, &id).await;
        assert_eq!(r.len(), 1);
        assert_eq!(r[0]["by"], "agentStopped");
        assert_eq!(r[0]["decision"], "deny");
        sup.kill(&id).await.unwrap();
        let _ = finishing.await;
    }

    /// The agent task decides `completed` before the kill grace ends but is still
    /// publishing it when the grace runs out. Teardown must abort only the
    /// adapter task: aborting the agent task would drop the publish after the
    /// state was decided, leaving no terminal event at all.
    #[tokio::test]
    async fn timed_out_teardown_keeps_the_terminal_publish() {
        let store = Store::open_memory().await.unwrap();
        let bus = Arc::new(EventBus::new(store, 64));
        let grace = Duration::from_millis(300);
        let sup = Supervisor::with_kill_grace(
            bus.clone(),
            vec![Arc::new(LateOkAdapter)],
            SupervisorConfig::default(),
            grace,
        );
        // Decided at ~100 ms, published at ~450 ms: after the first grace
        // (~320 ms), within the second (~620 ms).
        sup.conclude_delay_ms.store(350, Ordering::SeqCst);
        let id = sup
            .dispatch(DispatchParams {
                prompt: "p".into(),
                provider: "lateok".into(),
                model: None,
                cwd: std::env::temp_dir().to_string_lossy().into_owned(),
                context: None,
                worktree: false,
                finish_after_first_result: true,
                resume_session_id: None,
            })
            .await
            .unwrap()
            .agent_id;
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(sup.kill(&id).await.unwrap(), AgentState::Completed);
        let evs = bus.store().events_after(Some(&id), 0, 100).await.unwrap();
        let last = evs.last().unwrap();
        assert_eq!(last.kind, EventKind::State, "{evs:?}");
        assert_eq!(last.payload["state"], "completed", "{evs:?}");
    }
}
