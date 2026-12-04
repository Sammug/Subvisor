//! Supervisor: dispatches agents, kills them, and is the single owner of
//! terminal agent state.
//!
//! Every terminal transition goes through [`Supervisor::finish`], which decides
//! the winner under the registry lock, so exactly one terminal `state` event is
//! ever published per agent regardless of how kill and completion race.

use std::collections::HashMap;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard};
use std::task::Poll;
use std::time::Duration;

use async_trait::async_trait;
use helm_adapters::{Adapter, AdapterError, EventSink, RunContext};
use helm_protocol::payloads::{ErrorPayload, StatePayload};
use helm_protocol::rpc::{DispatchParams, DispatchResult, codes};
use helm_protocol::{AgentState, EventKind, Usage};
use helm_store::{EventDraft, StoreError};
use serde_json::Value;
use tokio::sync::watch;
use tokio::task::{AbortHandle, JoinHandle};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::bus::EventBus;
use crate::fsm::can_transition;

const KILL_GRACE: Duration = Duration::from_secs(10);

#[derive(Debug, thiserror::Error)]
pub enum SupervisorError {
    #[error("unknown provider: {0}")]
    UnknownProvider(String),
    #[error("agent not found: {0}")]
    AgentNotFound(String),
    #[error("agent is not running (state: {0:?})")]
    AgentNotRunning(AgentState),
    #[error("invalid cwd: {0}")]
    InvalidCwd(String),
    #[error("invalid params: {0}")]
    InvalidParams(String),
    #[error("store error: {0}")]
    Store(#[from] StoreError),
}

impl SupervisorError {
    pub fn rpc_code(&self) -> i32 {
        match self {
            Self::UnknownProvider(_) => codes::UNKNOWN_PROVIDER,
            Self::AgentNotFound(_) => codes::AGENT_NOT_FOUND,
            Self::AgentNotRunning(_) => codes::AGENT_NOT_RUNNING,
            Self::InvalidCwd(_) => codes::INVALID_CWD,
            Self::InvalidParams(_) => codes::INVALID_PARAMS,
            Self::Store(_) => codes::INTERNAL_ERROR,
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

pub struct Supervisor {
    bus: Arc<EventBus>,
    adapters: HashMap<String, Arc<dyn Adapter>>,
    agents: Mutex<HashMap<String, AgentEntry>>,
    /// How long a kill waits for the adapter to stop before aborting it.
    kill_grace: Duration,
}

/// Stamps adapter events with the agent's identity and publishes them.
struct BusSink {
    bus: Arc<EventBus>,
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
        self.bus
            .publish(EventDraft {
                agent_id: self.agent_id.clone(),
                task_id: Some(self.task_id.clone()),
                provider: self.provider.clone(),
                model: self.model.clone(),
                kind,
                payload,
                usage,
            })
            .await?;
        Ok(())
    }
}

impl Supervisor {
    pub fn new(bus: Arc<EventBus>, adapters: Vec<Arc<dyn Adapter>>) -> Arc<Supervisor> {
        Self::with_kill_grace(bus, adapters, KILL_GRACE)
    }

    /// Like [`Supervisor::new`] with a custom kill grace (tests use a short one).
    pub fn with_kill_grace(
        bus: Arc<EventBus>,
        adapters: Vec<Arc<dyn Adapter>>,
        kill_grace: Duration,
    ) -> Arc<Supervisor> {
        let adapters = adapters
            .into_iter()
            .map(|a| (a.provider().to_string(), a))
            .collect();
        Arc::new(Supervisor {
            bus,
            adapters,
            agents: Mutex::new(HashMap::new()),
            kill_grace,
        })
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<String, AgentEntry>> {
        // Poisoning only means another thread panicked; the map is still usable.
        self.agents.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn state(&self, agent_id: &str) -> Option<AgentState> {
        self.lock().get(agent_id).map(|e| e.state)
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
        let cwd = PathBuf::from(&p.cwd);
        if !cwd.is_absolute() || !cwd.is_dir() {
            return Err(SupervisorError::InvalidCwd(p.cwd));
        }

        let agent_id = format!("ag_{}", Uuid::now_v7().simple());
        let task_id = format!("tk_{}", Uuid::now_v7().simple());
        let cancel = CancellationToken::new();
        self.lock().insert(
            agent_id.clone(),
            AgentEntry {
                state: AgentState::Created,
                task_id: task_id.clone(),
                provider: p.provider.clone(),
                model: p.model.clone(),
                cancel: cancel.clone(),
                handle: None,
                done: None,
            },
        );

        let sink = Arc::new(BusSink {
            bus: self.bus.clone(),
            agent_id: agent_id.clone(),
            task_id: task_id.clone(),
            provider: p.provider.clone(),
            model: p.model.clone(),
        });

        self.publish_state(&agent_id, AgentState::Created, None)
            .await?;

        let ctx = RunContext {
            agent_id: agent_id.clone(),
            prompt: p.prompt,
            model: p.model,
            cwd,
            sink,
            cancel,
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
                // Aborting this task (kill timeout) must also stop the adapter.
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

    /// Stop an agent and wait for its teardown. Every caller (not only the
    /// first) waits up to the kill grace (10 s) for the adapter task to end.
    /// The first caller takes the task handle and hands it to a detached
    /// teardown task, which aborts the agent on timeout and records `Killed`
    /// even if every caller's future is dropped mid-wait.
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
                    self.finish(agent_id, AgentState::Killed, Some("user"), None)
                        .await?;
                }
            },
            None => {
                if let Some(done) = done {
                    let _ = tokio::time::timeout(self.kill_grace, wait_done(done)).await;
                }
                self.finish(agent_id, AgentState::Killed, Some("user"), None)
                    .await?;
            }
        }
        // If completion won the race, report what actually happened.
        Ok(self.state(agent_id).unwrap_or(AgentState::Killed))
    }

    /// Wait up to the kill grace for the cancelled agent task to end, abort it
    /// if it has not, then record `Killed` (a no-op if it already ended).
    async fn teardown(
        &self,
        agent_id: &str,
        handle: JoinHandle<()>,
        done: Option<watch::Receiver<()>>,
    ) -> Result<(), SupervisorError> {
        let ended = match done {
            Some(done) => tokio::time::timeout(self.kill_grace, wait_done(done))
                .await
                .is_ok(),
            None => false,
        };
        if !ended {
            handle.abort();
            let _ = handle.await;
        }
        self.finish(agent_id, AgentState::Killed, Some("user"), None)
            .await
    }

    /// Kill every non-terminal agent concurrently.
    pub async fn shutdown(self: &Arc<Self>) {
        let ids: Vec<String> = self
            .lock()
            .iter()
            .filter(|(_, e)| !e.state.is_terminal())
            .map(|(id, _)| id.clone())
            .collect();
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
                self.finish(agent_id, AgentState::Completed, None, None)
                    .await
            }
            Err(AdapterError::Cancelled) => {
                self.finish(agent_id, AgentState::Killed, Some("user"), None)
                    .await
            }
            Err(e) => {
                self.finish(agent_id, AgentState::Failed, None, Some(e))
                    .await
            }
        };
        if let Err(e) = outcome {
            eprintln!("supervisor: failed to persist terminal state for {agent_id}: {e}");
        }
    }

    /// The only place a terminal state is decided. The registry lock picks the
    /// winner; losers return without publishing anything.
    async fn finish(
        &self,
        agent_id: &str,
        to: AgentState,
        reason: Option<&str>,
        err: Option<&AdapterError>,
    ) -> Result<(), SupervisorError> {
        {
            let mut agents = self.lock();
            let Some(e) = agents.get_mut(agent_id) else {
                return Ok(());
            };
            if e.state.is_terminal() || !can_transition(e.state, to) {
                return Ok(());
            }
            e.state = to;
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
        self.publish_state(agent_id, to, reason).await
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
        self.bus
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
