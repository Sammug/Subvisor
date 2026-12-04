//! Supervisor: dispatches agents, relays their conversation, kills them, and
//! is the single owner of agent state.
//!
//! Every terminal transition goes through [`Supervisor::conclude`], which
//! decides the winner under the registry lock, so exactly one terminal `state`
//! event is ever published per agent regardless of how kill and completion race.
//! Non-terminal transitions (`running ⇄ idle`) and terminal ones are decided and
//! published under one async lock (`transitions`), so the log's state order
//! always matches the order the decisions were made in.

use std::collections::HashMap;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::task::Poll;
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use helm_adapters::{Adapter, AdapterError, AdapterInput, EventSink, RunContext};
use helm_protocol::payloads::{ErrorPayload, MessagePayload, StatePayload};
use helm_protocol::rpc::{AgentSummary, DispatchParams, DispatchResult, InjectDelivery, codes};
use helm_protocol::{AgentOrigin, AgentState, Event, EventKind, Usage};
use helm_store::{EventDraft, StoreError};
use serde_json::Value;
use tokio::sync::{mpsc, watch};
use tokio::task::{AbortHandle, JoinHandle};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::approvals::ApprovalBroker;
use crate::bus::EventBus;
use crate::fsm::can_transition;

const KILL_GRACE: Duration = Duration::from_secs(10);
/// How long [`Supervisor::finish`] waits for the agent to reach its terminal state.
const FINISH_WAIT: Duration = Duration::from_secs(10);
const IDLE_TIMEOUT: Duration = Duration::from_secs(2 * 60 * 60);
/// Undelivered messages an agent's inbox holds before `inject` is refused.
const INBOX_CAPACITY: usize = 64;
const TITLE_CHARS: usize = 80;

/// Daemon-wide settings for Helm-run agents.
#[derive(Debug, Clone)]
pub struct SupervisorConfig {
    /// Passed to every adapter as `RunContext::plugin_dir` (Helm's hooks plugin).
    pub plugin_dir: Option<PathBuf>,
    /// An agent idle (waiting for a message) this long is finished automatically.
    pub idle_timeout: Duration,
}

impl Default for SupervisorConfig {
    fn default() -> Self {
        Self {
            plugin_dir: None,
            idle_timeout: IDLE_TIMEOUT,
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
    #[error("store error: {0}")]
    Store(#[from] StoreError),
}

impl SupervisorError {
    pub fn rpc_code(&self) -> i32 {
        match self {
            Self::UnknownProvider(_) => codes::UNKNOWN_PROVIDER,
            Self::AgentNotFound(_) => codes::AGENT_NOT_FOUND,
            Self::AgentNotRunning(_) | Self::Finishing => codes::AGENT_NOT_RUNNING,
            Self::InvalidCwd(_) => codes::INVALID_CWD,
            Self::InvalidParams(_) => codes::INVALID_PARAMS,
            Self::InboxFull | Self::ShuttingDown | Self::Store(_) => codes::INTERNAL_ERROR,
        }
    }
}

struct AgentEntry {
    state: AgentState,
    task_id: String,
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
    session_id: Option<String>,
    last_activity: DateTime<Utc>,
    usage: Option<Usage>,
    /// Sends later messages and `Finish`; `None` once finishing or ended.
    inbox: Option<mpsc::Sender<AdapterInput>>,
    /// `Finish` was requested (or the agent is one-shot): no more messages, never idle.
    finishing: bool,
    /// `reason` of the terminal state when the agent ends normally (e.g. idle timeout).
    finish_reason: Option<String>,
    /// Messages sent whose turn has not completed yet.
    outstanding: u32,
    /// Bumped on every `running ⇄ idle` change; a stale idle timer sees a new value.
    idle_epoch: u64,
    /// The pending idle timer, aborted when it is superseded.
    idle_timer: Option<AbortHandle>,
    /// `PermissionRequest` hooks in progress; `awaitingApproval` while non-zero.
    awaiting: u32,
}

/// What a `PermissionRequest` hook needs to broker an agent's approval.
pub(crate) struct ApprovalTarget {
    pub(crate) task_id: String,
    pub(crate) provider: String,
    pub(crate) model: Option<String>,
    /// The agent's own cancel token (fired by kill).
    pub(crate) cancel: CancellationToken,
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
fn title_of(prompt: &str) -> String {
    let mut v = Value::String(prompt.to_string());
    crate::redact::redact(&mut v);
    v.as_str()
        .unwrap_or_default()
        .chars()
        .take(TITLE_CHARS)
        .collect()
}

/// Session ids are passed as an argv value too (`--resume <id>`).
fn valid_session_id(id: &str) -> bool {
    !id.is_empty()
        && !id.starts_with('-')
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
}

pub struct Supervisor {
    bus: Arc<EventBus>,
    approvals: ApprovalBroker,
    adapters: HashMap<String, Arc<dyn Adapter>>,
    agents: Mutex<HashMap<String, AgentEntry>>,
    /// How long a kill waits for the adapter to stop before aborting it.
    kill_grace: Duration,
    config: SupervisorConfig,
    /// Set by [`Supervisor::shutdown`]; new dispatches are refused from then on.
    shutting_down: AtomicBool,
    /// Held while a state change is decided and published (see module docs).
    transitions: tokio::sync::Mutex<()>,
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

#[async_trait]
impl EventSink for BusSink {
    async fn emit(
        &self,
        kind: EventKind,
        payload: Value,
        usage: Option<Usage>,
    ) -> anyhow::Result<()> {
        let Some(sup) = self.sup.upgrade() else {
            anyhow::bail!("supervisor is gone");
        };
        if kind == EventKind::SessionStarted
            && let Some(sid) = payload.get("sessionId").and_then(Value::as_str)
            && let Some(e) = sup.lock().get_mut(&self.agent_id)
        {
            e.session_id = Some(sid.to_string());
        }
        let draft = EventDraft {
            agent_id: self.agent_id.clone(),
            task_id: Some(self.task_id.clone()),
            provider: self.provider.clone(),
            model: self.model.clone(),
            kind,
            payload,
            usage,
        };
        if kind == EventKind::TurnCompleted {
            sup.turn_completed(&self.agent_id, draft).await?;
        } else {
            let ev = sup.bus.publish(draft).await?;
            sup.record(&ev);
        }
        Ok(())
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
        Arc::new_cyclic(|me| Supervisor {
            approvals: ApprovalBroker::new(bus.clone()),
            bus,
            adapters,
            agents: Mutex::new(HashMap::new()),
            kill_grace,
            config,
            shutting_down: AtomicBool::new(false),
            transitions: tokio::sync::Mutex::new(()),
            me: me.clone(),
            #[cfg(test)]
            conclude_delay_ms: std::sync::atomic::AtomicU64::new(0),
        })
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
    /// awaitingApproval` (if running). Returns `None` if the agent is unknown
    /// or already terminal. Every `Some` must be paired with
    /// [`Supervisor::end_approval`].
    pub(crate) async fn begin_approval(&self, agent_id: &str) -> Option<ApprovalTarget> {
        let _t = self.transitions.lock().await;
        let (target, publish) = {
            let mut agents = self.lock();
            let e = agents.get_mut(agent_id)?;
            if e.state.is_terminal() {
                return None;
            }
            e.awaiting += 1;
            let publish = e.state == AgentState::Running;
            if publish {
                e.state = AgentState::AwaitingApproval;
            }
            let target = ApprovalTarget {
                task_id: e.task_id.clone(),
                provider: e.provider.clone(),
                model: e.model.clone(),
                cancel: e.cancel.clone(),
            };
            (target, publish)
        };
        if publish
            && let Err(e) = self
                .publish_state(agent_id, AgentState::AwaitingApproval, None)
                .await
        {
            eprintln!("supervisor: failed to publish awaitingApproval for {agent_id}: {e}");
        }
        Some(target)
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

    /// A snapshot of every agent this daemon run knows, oldest first.
    pub fn list(&self) -> Vec<AgentSummary> {
        let agents = self.lock();
        let mut out: Vec<AgentSummary> = agents
            .iter()
            .map(|(id, e)| AgentSummary {
                agent_id: id.clone(),
                origin: e.origin,
                state: e.state,
                title: e.title.clone(),
                cwd: e.cwd.clone(),
                repo_root: None,
                branch: None,
                worktree_path: None,
                session_id: e.session_id.clone(),
                has_pid: false,
                pending_approvals: self.approvals.pending_for(id),
                queued_messages: 0,
                last_activity: e
                    .last_activity
                    .to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
                usage: e.usage.clone(),
            })
            .collect();
        // Agent ids are UUIDv7, so id order is creation order.
        out.sort_by(|a, b| a.agent_id.cmp(&b.agent_id));
        out
    }

    pub async fn dispatch(
        self: &Arc<Self>,
        p: DispatchParams,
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
        let cwd = PathBuf::from(&p.cwd);
        if !cwd.is_absolute() || !cwd.is_dir() {
            return Err(SupervisorError::InvalidCwd(p.cwd));
        }

        let agent_id = format!("ag_{}", Uuid::now_v7().simple());
        let task_id = format!("tk_{}", Uuid::now_v7().simple());
        let cancel = CancellationToken::new();
        let (inbox_tx, inbox) = mpsc::channel(INBOX_CAPACITY);
        {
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
                        task_id: task_id.clone(),
                        provider: p.provider.clone(),
                        model: p.model.clone(),
                        cancel: cancel.clone(),
                        handle: None,
                        done: None,
                        adapter_abort: None,
                        origin: AgentOrigin::Helm,
                        title: title_of(&p.prompt),
                        cwd: p.cwd.clone(),
                        session_id: None,
                        last_activity: Utc::now(),
                        usage: None,
                        inbox: Some(inbox_tx),
                        finishing: p.finish_after_first_result,
                        finish_reason: None,
                        outstanding: 1,
                        idle_epoch: 0,
                        idle_timer: None,
                        awaiting: 0,
                    },
                );
            }
            self.publish_state(&agent_id, AgentState::Created, None)
                .await?;
            self.publish(
                &agent_id,
                EventKind::MessageUser,
                to_value(&MessagePayload {
                    text: p.prompt.clone(),
                }),
            )
            .await?;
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
            prompt: p.prompt,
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

    /// Send a user message to a Helm-run agent. Claude Code queues a message
    /// sent mid-turn and answers it as the next turn, so a running agent
    /// accepts messages too. `message.user` is persisted before the adapter
    /// sees the message.
    pub async fn inject(
        &self,
        agent_id: &str,
        text: &str,
    ) -> Result<InjectDelivery, SupervisorError> {
        let _t = self.transitions.lock().await;
        let permit = {
            let agents = self.lock();
            let e = agents
                .get(agent_id)
                .ok_or_else(|| SupervisorError::AgentNotFound(agent_id.to_string()))?;
            if e.state.is_terminal() {
                return Err(SupervisorError::AgentNotRunning(e.state));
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

    /// Close a Helm-run agent's conversation: send `Finish`, then wait up to
    /// 10 s for its terminal state (`completed` if the last turn succeeded,
    /// else `failed`). Returns the state reached by then.
    pub async fn finish(&self, agent_id: &str) -> Result<AgentState, SupervisorError> {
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
            if e.finish_reason.is_none() {
                e.finish_reason = reason.map(str::to_string);
            }
            // Dropping the sender closes the inbox, which also means `Finish`
            // should the queue be full.
            if let Some(tx) = e.inbox.take() {
                let _ = tx.try_send(AdapterInput::Finish);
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

    /// Persist `turn.completed`; the last outstanding turn moves `running → idle`
    /// (unless the agent is finishing) and starts the idle timer.
    async fn turn_completed(
        &self,
        agent_id: &str,
        draft: EventDraft,
    ) -> Result<(), SupervisorError> {
        let _t = self.transitions.lock().await;
        let ev = self.bus.publish(draft).await?;
        self.record(&ev);
        let idle_epoch = {
            let mut agents = self.lock();
            let Some(e) = agents.get_mut(agent_id) else {
                return Ok(());
            };
            e.outstanding = e.outstanding.saturating_sub(1);
            if e.state == AgentState::Running && e.outstanding == 0 && !e.finishing {
                e.state = AgentState::Idle;
                e.idle_epoch += 1;
                Some(e.idle_epoch)
            } else {
                None
            }
        };
        if let Some(epoch) = idle_epoch {
            self.publish_state(agent_id, AgentState::Idle, None).await?;
            self.start_idle_timer(agent_id, epoch);
        }
        Ok(())
    }

    fn start_idle_timer(&self, agent_id: &str, epoch: u64) {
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
    pub async fn kill(self: &Arc<Self>, agent_id: &str) -> Result<AgentState, SupervisorError> {
        let (cancel, handle, done) = {
            let mut agents = self.lock();
            let e = agents
                .get_mut(agent_id)
                .ok_or_else(|| SupervisorError::AgentNotFound(agent_id.to_string()))?;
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

    /// Refuse new dispatches, then kill every non-terminal agent concurrently.
    pub async fn shutdown(self: &Arc<Self>) {
        let ids: Vec<String> = {
            let agents = self.lock();
            self.shutting_down.store(true, Ordering::SeqCst);
            agents
                .iter()
                .filter(|(_, e)| !e.state.is_terminal())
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
        let via_running;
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
            if let Some(t) = e.idle_timer.take() {
                t.abort();
            }
            reason
                .map(str::to_string)
                .or_else(|| e.finish_reason.clone())
        };
        self.approvals.cancel_agent(agent_id);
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
                task_id: Some(task_id),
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

/// Resolves once the agent task has ended (its `done` sender is dropped).
async fn wait_done(mut done: watch::Receiver<()>) {
    while done.changed().await.is_ok() {}
}

fn to_value<T: serde::Serialize>(v: &T) -> Value {
    serde_json::to_value(v).unwrap_or(Value::Null)
}

/// Minimal join-all so helm-core needn't depend on `futures`.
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
    use helm_store::Store;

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
            task_id: Some(task_id),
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
        sup.turn_completed(&id, turn_completed_draft(&sup, &id))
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
