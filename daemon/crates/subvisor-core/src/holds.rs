//! Holds: pause, resume and stop for subagents and sessions (terminal
//! sessions, and the main thread of Subvisor-run agents, whose Stop is a kill)
//! (spec G3, G4, §5.2; ADR-0003 finding 9).
//!
//! Claude Code waits for a `PreToolUse` hook, and a held one pauses only the
//! agent that made the call: a subagent, or a session's main thread.
//! - **Pause** marks the agent `pausing`. Its next `PreToolUse` registers a
//!   hold: the agent is `paused`, and `hook.report` answers `{hold}`. `subvisor
//!   hook` then waits on `hook.wait` until the hold is released. Parallel
//!   calls of a held agent are held too, and released with it.
//! - **Resume**, **Stop** or the **ceiling** ([`SupervisorConfig::hold_ceiling`],
//!   60 s before Claude Code's hook timeout) releases every hold of the agent:
//!   `state running`, then `pause.released {reason}`. Stop answers with a deny.
//! - A `hook.wait` whose connection closes drops its hold quietly, and the
//!   agent stays `pausing`: the call goes ahead (fail-open), the next one
//!   holds, until the deadline the pause was given at most.
//! - An agent that ends has its holds released at once (`{}`), and an open
//!   pause is closed in the log with `pause.released {reason: "ended"}`.
//! - **Across a restart**, a pause still open in the log is restored
//!   ([`Supervisor::restore_pauses`]): the agent, registered again by its next
//!   hook, is `pausing` with the deadline it was given, and its next tool call
//!   holds until then at most. A deadline past by the time the agent is
//!   registered is dropped; one that passes before its next tool call ends
//!   the pause there (`pause.released {reason: "ceiling"}`).
//!
//! Every decision about a hold is made under the supervisor's `transitions`
//! lock. The hold table has its own lock, taken last and never across an await.
//!
//! [`SupervisorConfig::hold_ceiling`]: crate::supervisor::SupervisorConfig::hold_ceiling

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use serde_json::Value;
use subvisor_protocol::payloads::{PauseReleasedPayload, PauseRequestedPayload, StatePayload};
use subvisor_protocol::rpc::HookReportResult;
use subvisor_protocol::{AgentState, EventKind};
use tokio::sync::oneshot;
use tokio::task::AbortHandle;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::fsm::can_transition;
use crate::hooks::tool_call;
use crate::subagents::SUBAGENT_AGENT_PREFIX;
use crate::supervisor::{Supervisor, SupervisorError, ToolUse};

/// How long a released hold's answer waits for its `hook.wait` (which
/// `subvisor hook` sends right after `hook.report`, on the same connection).
const UNCLAIMED_TTL: Duration = Duration::from_secs(60);

/// Why a hold ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Release {
    /// Resume: the call goes ahead.
    Resume,
    /// Stop: the call is denied with the stop instruction.
    Stop,
    /// The hold ceiling passed: the call goes ahead.
    Ceiling,
    /// The agent ended: the call goes ahead, nothing is logged.
    Ended,
}

impl Release {
    /// `pause.released.reason`.
    fn reason(self) -> &'static str {
        match self {
            Release::Resume => "resumed",
            Release::Stop => "stopped",
            Release::Ceiling => "ceiling",
            Release::Ended => "ended",
        }
    }
}

/// The tool call a hold holds.
#[derive(Clone)]
pub(crate) struct HeldCall {
    /// The session the call was made in.
    pub(crate) session: String,
    pub(crate) tool: ToolUse,
}

/// One held `PreToolUse`.
struct Waiter {
    tx: oneshot::Sender<Release>,
    /// Taken by `hook.wait`.
    rx: Option<oneshot::Receiver<Release>>,
    call: HeldCall,
}

/// A released hold whose `hook.wait` has not arrived yet: its answer is
/// kept for it.
struct Unclaimed {
    agent_id: String,
    rx: oneshot::Receiver<Release>,
    released_at: Instant,
}

/// The holds of one paused agent.
struct Paused {
    /// Tells this pause from a later one of the same agent.
    generation: u64,
    waiters: HashMap<String, Waiter>,
    /// The ceiling timer, aborted when the pause ends otherwise.
    timer: Option<AbortHandle>,
}

#[derive(Default)]
struct Table {
    agents: HashMap<String, Paused>,
    /// Hold id → agent id.
    owners: HashMap<String, String>,
    /// Released holds not claimed by a `hook.wait` yet, by hold id.
    unclaimed: HashMap<String, Unclaimed>,
    /// Pauses from before a restart, by agent id, until the agent is
    /// registered again: their deadlines.
    restored: HashMap<String, DateTime<Utc>>,
    next_generation: u64,
}

impl Table {
    /// Forget answers no `hook.wait` came for (its `subvisor hook` is gone).
    fn prune_unclaimed(&mut self) {
        self.unclaimed
            .retain(|_, u| u.released_at.elapsed() < UNCLAIMED_TTL);
    }
}

/// Held `PreToolUse` hooks, by agent.
#[derive(Default)]
pub(crate) struct HoldTable {
    inner: Mutex<Table>,
}

impl HoldTable {
    fn lock(&self) -> MutexGuard<'_, Table> {
        // Poisoning only means another thread panicked; the map is still usable.
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Register a hold of `call` for `agent_id`. Returns its id, and the
    /// generation of a new pause if this is the agent's first hold (else `None`).
    pub(crate) fn hold(&self, agent_id: &str, call: HeldCall) -> (String, Option<u64>) {
        let hold_id = format!("hold_{}", Uuid::now_v7().simple());
        let (tx, rx) = oneshot::channel();
        let mut t = self.lock();
        t.prune_unclaimed();
        let mut new_pause = None;
        if !t.agents.contains_key(agent_id) {
            t.next_generation += 1;
            let generation = t.next_generation;
            new_pause = Some(generation);
            t.agents.insert(
                agent_id.to_string(),
                Paused {
                    generation,
                    waiters: HashMap::new(),
                    timer: None,
                },
            );
        }
        if let Some(p) = t.agents.get_mut(agent_id) {
            p.waiters.insert(
                hold_id.clone(),
                Waiter {
                    tx,
                    rx: Some(rx),
                    call,
                },
            );
        }
        t.owners.insert(hold_id.clone(), agent_id.to_string());
        (hold_id, new_pause)
    }

    /// Keep a pause of `agent_id` from before a restart, until `deadline`.
    fn restore(&self, agent_id: String, deadline: DateTime<Utc>) {
        self.lock().restored.insert(agent_id, deadline);
    }

    /// The deadline of `agent_id`'s pause from before a restart, once (for
    /// the agent being registered), if not past.
    pub(crate) fn take_restored(&self, agent_id: &str) -> Option<DateTime<Utc>> {
        let mut t = self.lock();
        let now = Utc::now();
        t.restored.retain(|_, d| *d > now);
        t.restored.remove(agent_id)
    }

    /// Whether `agent_id` has a hold.
    pub(crate) fn is_held(&self, agent_id: &str) -> bool {
        self.lock().agents.contains_key(agent_id)
    }

    /// The generation of `agent_id`'s current pause, if held.
    fn generation(&self, agent_id: &str) -> Option<u64> {
        self.lock().agents.get(agent_id).map(|p| p.generation)
    }

    /// Keep the ceiling timer of pause `generation`, to abort it on release.
    fn set_timer(&self, agent_id: &str, generation: u64, timer: AbortHandle) {
        match self.lock().agents.get_mut(agent_id) {
            Some(p) if p.generation == generation => p.timer = Some(timer),
            _ => timer.abort(),
        }
    }

    /// The calls `agent_id` has held, oldest first.
    fn held_calls(&self, agent_id: &str) -> Vec<HeldCall> {
        let t = self.lock();
        let Some(p) = t.agents.get(agent_id) else {
            return Vec::new();
        };
        let mut calls: Vec<(&String, &Waiter)> = p.waiters.iter().collect();
        // Hold ids are UUIDv7: id order is creation order.
        calls.sort_by(|a, b| a.0.cmp(b.0));
        calls.into_iter().map(|(_, w)| w.call.clone()).collect()
    }

    /// The agent of hold `hold_id` and the receiver its `hook.wait` awaits
    /// (once: a second wait on the same hold gets `None`). A hold released
    /// before its `hook.wait` came hands out its answer still.
    fn waiter(&self, hold_id: &str) -> Option<(String, oneshot::Receiver<Release>)> {
        let mut t = self.lock();
        if let Some(u) = t.unclaimed.remove(hold_id) {
            return Some((u.agent_id, u.rx));
        }
        let agent = t.owners.get(hold_id)?.clone();
        let rx = t
            .agents
            .get_mut(&agent)?
            .waiters
            .get_mut(hold_id)?
            .rx
            .take()?;
        Some((agent, rx))
    }

    /// Release every hold of `agent_id` with `release`. False if it had none.
    /// A hold whose `hook.wait` has not come yet keeps its answer for it.
    pub(crate) fn release(&self, agent_id: &str, release: Release) -> bool {
        let mut t = self.lock();
        t.prune_unclaimed();
        let Some(p) = t.agents.remove(agent_id) else {
            return false;
        };
        // The ceiling timer is the one releasing: it must not abort itself.
        if release != Release::Ceiling
            && let Some(timer) = &p.timer
        {
            timer.abort();
        }
        let released_at = Instant::now();
        for (hold_id, w) in p.waiters {
            t.owners.remove(&hold_id);
            let _ = w.tx.send(release);
            if let Some(rx) = w.rx {
                t.unclaimed.insert(
                    hold_id,
                    Unclaimed {
                        agent_id: agent_id.to_string(),
                        rx,
                        released_at,
                    },
                );
            }
        }
        true
    }

    /// Drop hold `hold_id` alone (its `hook.wait` is gone). Returns its agent,
    /// and whether that was the agent's last hold; `None` if already released.
    fn drop_hold(&self, hold_id: &str) -> Option<(String, bool)> {
        let mut t = self.lock();
        let agent = t.owners.remove(hold_id)?;
        let p = t.agents.get_mut(&agent)?;
        p.waiters.remove(hold_id);
        let last = p.waiters.is_empty();
        if last
            && let Some(p) = t.agents.remove(&agent)
            && let Some(timer) = p.timer
        {
            timer.abort();
        }
        Some((agent, last))
    }
}

/// An agent's state and its pause and stop flags, as stored for a subagent
/// or a session (see [`Supervisor::session_control`]).
pub(crate) struct Control<'a> {
    pub(crate) state: &'a mut AgentState,
    pub(crate) pausing: &'a mut bool,
    pub(crate) pause_deadline: &'a mut Option<DateTime<Utc>>,
    pub(crate) stop_requested: &'a mut bool,
}

/// What a `PreToolUse` gets.
pub(crate) enum PreTool {
    /// Answer at once, no decision.
    Proceed,
    /// Deny with the stop instruction.
    Stop,
    /// Hold: `hook.report` answers with this hold id.
    Hold(String),
}

fn is_subagent(agent_id: &str) -> bool {
    agent_id.starts_with(SUBAGENT_AGENT_PREFIX)
}

fn to_value<T: serde::Serialize>(v: &T) -> Value {
    serde_json::to_value(v).unwrap_or(Value::Null)
}

fn rfc3339(t: &DateTime<Utc>) -> String {
    t.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

fn empty() -> HookReportResult {
    HookReportResult {
        output: None,
        hold: None,
    }
}

impl Supervisor {
    /// At daemon start, before any hook: the pauses the log left open
    /// (agent id and `pause.requested.deadline`, see
    /// `subvisor_store::Store::unreleased_pauses`). Each agent is `pausing` with
    /// that deadline once a hook registers it again. A deadline that is past
    /// or unreadable is ignored.
    pub fn restore_pauses(&self, pauses: Vec<(String, String)>) {
        let now = Utc::now();
        for (agent_id, deadline) in pauses {
            match DateTime::parse_from_rfc3339(&deadline) {
                Ok(d) if d.with_timezone(&Utc) > now => {
                    self.holds.restore(agent_id, d.with_timezone(&Utc));
                }
                _ => {}
            }
        }
    }

    /// Run `f` on the [`Control`] of a subagent or session.
    fn control<R>(&self, agent_id: &str, f: impl FnOnce(Control<'_>) -> R) -> Option<R> {
        if is_subagent(agent_id) {
            self.subagent_control(agent_id, f)
        } else {
            self.session_control(agent_id, f)
        }
    }

    /// Publish an event of a subagent or session.
    async fn publish_for(&self, agent_id: &str, kind: EventKind, payload: Value) {
        if is_subagent(agent_id) {
            self.publish_subagent(agent_id, kind, payload).await;
        } else {
            self.terminal_event(agent_id, kind, payload).await;
        }
    }

    async fn publish_state_for(&self, agent_id: &str, state: AgentState) {
        let payload = StatePayload {
            state,
            reason: None,
        };
        self.publish_for(agent_id, EventKind::State, to_value(&payload))
            .await;
    }

    async fn publish_released(&self, agent_id: &str, release: Release) {
        let payload = PauseReleasedPayload {
            reason: release.reason().to_string(),
        };
        self.publish_for(agent_id, EventKind::PauseReleased, to_value(&payload))
            .await;
    }

    /// The state of session `agent_id` (terminal or Subvisor-run), for Pause
    /// All, Resume All and Stop: else not found.
    fn session_state(&self, agent_id: &str) -> Result<AgentState, SupervisorError> {
        self.session_control(agent_id, |c| *c.state)
            .ok_or_else(|| SupervisorError::AgentNotFound(agent_id.to_string()))
    }

    /// `agent.pause`. A subagent becomes `pausing` (`pause.requested
    /// {deadline}`), and is held at its next tool call. A session is
    /// Pause All: its main thread and every subagent still running. Returns
    /// the agent's state; a finished one is `AgentNotRunning`.
    pub async fn pause(&self, agent_id: &str) -> Result<AgentState, SupervisorError> {
        let _t = self.transitions.lock().await;
        if is_subagent(agent_id) {
            return self
                .pause_one(agent_id)
                .await
                .unwrap_or_else(|| Err(SupervisorError::AgentNotFound(agent_id.to_string())));
        }
        let state = self.session_state(agent_id)?;
        if state.is_terminal() {
            return Err(SupervisorError::AgentNotRunning(state));
        }
        self.pause_one(agent_id).await;
        for sub in self.live_subagents(agent_id) {
            self.pause_one(&sub).await;
        }
        Ok(self.state(agent_id).unwrap_or(state))
    }

    /// Mark one agent `pausing`, unless it is already pausing or held.
    /// `None` if unknown. Under `transitions`.
    async fn pause_one(&self, agent_id: &str) -> Option<Result<AgentState, SupervisorError>> {
        let held = self.holds.is_held(agent_id);
        let (state, newly) = self.control(agent_id, |c| {
            let newly = !c.state.is_terminal() && !*c.pausing && !held;
            if newly {
                *c.pausing = true;
            }
            (*c.state, newly)
        })?;
        if state.is_terminal() {
            return Some(Err(SupervisorError::AgentNotRunning(state)));
        }
        if newly {
            let payload = PauseRequestedPayload {
                deadline: rfc3339(&(Utc::now() + self.config.hold_ceiling)),
            };
            self.publish_for(agent_id, EventKind::PauseRequested, to_value(&payload))
                .await;
        }
        Some(Ok(state))
    }

    /// `agent.resume`: release a held agent, or clear `pausing` if no hold
    /// has started yet. A session is Resume All. An agent that is
    /// neither paused nor pausing (nor, for a session, any of its
    /// subagents) is `AgentNotRunning`.
    pub async fn resume(&self, agent_id: &str) -> Result<AgentState, SupervisorError> {
        let _t = self.transitions.lock().await;
        let state = if is_subagent(agent_id) {
            self.subagent_control(agent_id, |c| *c.state)
                .ok_or_else(|| SupervisorError::AgentNotFound(agent_id.to_string()))?
        } else {
            self.session_state(agent_id)?
        };
        let mut any = self.unpause(agent_id, Release::Resume).await;
        if !is_subagent(agent_id) {
            for sub in self.live_subagents(agent_id) {
                any |= self.unpause(&sub, Release::Resume).await;
            }
        }
        if !any {
            return Err(SupervisorError::AgentNotRunning(state));
        }
        Ok(self.control(agent_id, |c| *c.state).unwrap_or(state))
    }

    /// End an agent's pause with `release` (`Resume` or `Stop`): release its
    /// holds, or clear `pausing`. Either way `pause.released {reason}` is
    /// logged. False if it was neither held nor pausing. Under `transitions`.
    async fn unpause(&self, agent_id: &str, release: Release) -> bool {
        if self.holds.is_held(agent_id) {
            self.release_held(agent_id, release).await;
            return true;
        }
        let was = self
            .control(agent_id, |c| {
                // Set while pausing only for a pause restored after a restart.
                *c.pause_deadline = None;
                std::mem::take(c.pausing)
            })
            .unwrap_or(false);
        if was {
            self.publish_released(agent_id, release).await;
        }
        was
    }

    /// Release every hold of `agent_id`: `state running`, `pause.released
    /// {reason}`, for Stop `tool_call.denied` for each held call, then the
    /// waiting hooks get their answer. Under `transitions`.
    async fn release_held(&self, agent_id: &str, release: Release) {
        let denied = if release == Release::Stop {
            self.holds.held_calls(agent_id)
        } else {
            Vec::new()
        };
        let resumed = self
            .control(agent_id, |c| {
                *c.pausing = false;
                *c.pause_deadline = None;
                let resumed = *c.state == AgentState::Paused;
                if resumed {
                    *c.state = AgentState::Running;
                }
                resumed
            })
            .unwrap_or(false);
        if resumed {
            self.publish_state_for(agent_id, AgentState::Running).await;
        }
        self.publish_released(agent_id, release).await;
        for call in denied {
            self.deny_held(agent_id, call).await;
        }
        self.holds.release(agent_id, release);
    }

    /// Agent `agent_id` ends: its holds answer at once with no output, and a
    /// pause still open (held or pausing) is logged as `pause.released
    /// {reason: "ended"}`, so a restart does not restore it. Under
    /// `transitions`, before the agent's terminal state is published.
    pub(crate) async fn close_pause_locked(&self, agent_id: &str) {
        let pausing = self
            .control(agent_id, |c| {
                *c.pause_deadline = None;
                std::mem::take(c.pausing)
            })
            .unwrap_or(false);
        let held = self.holds.release(agent_id, Release::Ended);
        if pausing || held {
            self.publish_released(agent_id, Release::Ended).await;
        }
    }

    /// A held call of `agent_id` is denied by Stop: logged as the immediate
    /// deny is (a subagent's call in progress is over), and an Agent/Task
    /// call is no longer pending.
    async fn deny_held(&self, agent_id: &str, call: HeldCall) {
        let HeldCall { session, tool } = call;
        if is_subagent(agent_id) {
            self.subagent_tool(&session, agent_id, EventKind::ToolCallDenied, &tool, None)
                .await;
        } else {
            self.terminal_event(agent_id, EventKind::ToolCallDenied, tool_call(&tool))
                .await;
        }
        self.agent_call_returned(&session, &tool, &Value::Null);
    }

    /// Stop subagent `agent_id`: its next `PreToolUse` is denied (a held one
    /// at once), an approval it waits on is denied with the stop instruction,
    /// and its `SubagentStop` records it `killed`.
    pub(crate) async fn stop_subagent(
        &self,
        agent_id: &str,
    ) -> Result<AgentState, SupervisorError> {
        let _t = self.transitions.lock().await;
        self.stop_subagent_locked(agent_id)
            .await
            .unwrap_or_else(|| Err(SupervisorError::AgentNotFound(agent_id.to_string())))
    }

    /// [`Supervisor::stop_subagent`] under `transitions`; `None` if unknown.
    async fn stop_subagent_locked(
        &self,
        agent_id: &str,
    ) -> Option<Result<AgentState, SupervisorError>> {
        let state = self.subagent_control(agent_id, |c| {
            if !c.state.is_terminal() {
                *c.stop_requested = true;
            }
            *c.state
        })?;
        if state.is_terminal() {
            return Some(Err(SupervisorError::AgentNotRunning(state)));
        }
        // Its approvals waiting in Subvisor are denied with the stop instruction,
        // a terminal session's too: a terminal prompt left open would keep
        // the subagent waiting there, out of the IDE's sight.
        self.approvals()
            .deny_agent(agent_id, crate::terminal::SUBAGENT_STOP_REASON);
        self.unpause(agent_id, Release::Stop).await;
        Some(Ok(self
            .subagent_control(agent_id, |c| *c.state)
            .unwrap_or(state)))
    }

    /// `agent.stop` on terminal session `agent_id` (in `state`), under
    /// `transitions`: stops everything in it (spec G4). In a turn, its main
    /// thread is soft-stopped (a held call is denied at once); every subagent
    /// still running is stopped. A session not in a turn with no subagent
    /// running is `AgentNotRunning`, as in M1.
    pub(crate) async fn stop_session_locked(
        &self,
        agent_id: &str,
        state: AgentState,
    ) -> Result<AgentState, SupervisorError> {
        let in_turn = matches!(
            state,
            AgentState::Running | AgentState::AwaitingApproval | AgentState::Paused
        );
        let subs = self.live_subagents(agent_id);
        if state.is_terminal() || (!in_turn && subs.is_empty()) {
            return Err(SupervisorError::AgentNotRunning(state));
        }
        if in_turn {
            self.session_control(agent_id, |c| *c.stop_requested = true);
        }
        self.unpause(agent_id, Release::Stop).await;
        for sub in subs {
            self.stop_subagent_locked(&sub).await;
        }
        Ok(self.state(agent_id).unwrap_or(state))
    }

    /// A `PreToolUse` of `agent_id` (a subagent, or a session's main thread)
    /// for `tool`, in session `session`; `caller` is Claude's id of
    /// the subagent. Denied while a stop is requested, held while pausing or
    /// already held. The first hold of a pause makes the agent `paused` and
    /// starts the ceiling timer. A held Agent/Task call is pending (see
    /// [`Supervisor::agent_call`]) like any call that may go ahead; a Stop
    /// that denies it settles it.
    pub(crate) async fn pre_tool_control(
        &self,
        agent_id: &str,
        session: &str,
        caller: Option<&str>,
        tool: &ToolUse,
    ) -> PreTool {
        enum Decision {
            Proceed,
            Stop,
            Hold {
                first: bool,
                paused: bool,
                deadline: DateTime<Utc>,
            },
            /// A pause restored after a restart whose deadline passed.
            Expired,
        }
        let _t = self.transitions.lock().await;
        let held = self.holds.is_held(agent_id);
        let now = Utc::now();
        let decision = self.control(agent_id, |c| {
            if c.state.is_terminal() {
                Decision::Proceed
            } else if *c.stop_requested {
                Decision::Stop
            } else if held {
                // Joins the pause under way: no new deadline or timer.
                Decision::Hold {
                    first: false,
                    paused: false,
                    deadline: now,
                }
            } else if *c.pausing && c.pause_deadline.is_some_and(|d| d <= now) {
                *c.pausing = false;
                *c.pause_deadline = None;
                Decision::Expired
            } else if *c.pausing {
                // A restored pause, or one whose hold was dropped, keeps its
                // deadline; a new one gets the ceiling.
                let deadline = c.pause_deadline.unwrap_or(now + self.config.hold_ceiling);
                *c.pausing = false;
                *c.pause_deadline = Some(deadline);
                // E.g. a session awaiting a parallel call's approval is held
                // but keeps that state.
                let paused = can_transition(*c.state, AgentState::Paused);
                if paused {
                    *c.state = AgentState::Paused;
                }
                Decision::Hold {
                    first: true,
                    paused,
                    deadline,
                }
            } else {
                Decision::Proceed
            }
        });
        match decision.unwrap_or(Decision::Proceed) {
            Decision::Proceed => PreTool::Proceed,
            Decision::Stop => PreTool::Stop,
            Decision::Expired => {
                self.publish_released(agent_id, Release::Ceiling).await;
                PreTool::Proceed
            }
            Decision::Hold {
                first,
                paused,
                deadline,
            } => {
                self.agent_call(session, caller, tool);
                let call = HeldCall {
                    session: session.to_string(),
                    tool: tool.clone(),
                };
                let (hold_id, generation) = self.holds.hold(agent_id, call);
                if first && paused {
                    self.publish_state_for(agent_id, AgentState::Paused).await;
                }
                if let Some(generation) = generation {
                    let after = (deadline - now).to_std().unwrap_or(Duration::ZERO);
                    self.start_ceiling(agent_id, generation, after);
                }
                PreTool::Hold(hold_id)
            }
        }
    }

    /// Release pause `generation` of `agent_id` at its deadline, `after`
    /// from now (the hold ceiling, or what is left of a restored pause's).
    fn start_ceiling(&self, agent_id: &str, generation: u64, after: Duration) {
        let Some(sup) = self.arc() else {
            return;
        };
        let sup = Arc::downgrade(&sup);
        let id = agent_id.to_string();
        let timer = tokio::spawn(async move {
            tokio::time::sleep(after).await;
            let Some(sup) = sup.upgrade() else {
                return;
            };
            let _t = sup.transitions.lock().await;
            if sup.holds.generation(&id) == Some(generation) {
                sup.release_held(&id, Release::Ceiling).await;
            }
        });
        self.holds
            .set_timer(agent_id, generation, timer.abort_handle());
    }

    /// `hook.wait`: wait for hold `hold_id` to be released. Stop answers with
    /// the deny for the held agent; everything else with no output. When
    /// `conn_closed` fires first, the hold is dropped and the agent stays
    /// `pausing` (see the module docs). An unknown hold answers at once.
    pub async fn hook_wait(
        &self,
        hold_id: &str,
        conn_closed: CancellationToken,
    ) -> HookReportResult {
        let Some((agent_id, rx)) = self.holds.waiter(hold_id) else {
            return empty();
        };
        tokio::select! {
            r = rx => match r {
                Ok(Release::Stop) => HookReportResult {
                    output: Some(if is_subagent(&agent_id) {
                        crate::terminal::subagent_stop_output()
                    } else {
                        crate::terminal::soft_stop_output()
                    }),
                    hold: None,
                },
                _ => empty(),
            },
            () = conn_closed.cancelled() => {
                // Detached: the server may abort this request now.
                if let Some(sup) = self.arc() {
                    let hold_id = hold_id.to_string();
                    let _ = tokio::spawn(async move { sup.hold_dropped(&hold_id).await }).await;
                }
                empty()
            }
        }
    }

    /// A hold's `hook.wait` is gone. If it was the agent's last hold, the
    /// agent runs again (`state running`), still `pausing` with the deadline
    /// it was given: the next hold waits until then at most, not a new
    /// ceiling.
    async fn hold_dropped(&self, hold_id: &str) {
        let _t = self.transitions.lock().await;
        let Some((agent_id, true)) = self.holds.drop_hold(hold_id) else {
            return;
        };
        let resumed = self
            .control(&agent_id, |c| {
                if c.state.is_terminal() {
                    *c.pause_deadline = None;
                    return false;
                }
                *c.pausing = true;
                let resumed = *c.state == AgentState::Paused;
                if resumed {
                    *c.state = AgentState::Running;
                }
                resumed
            })
            .unwrap_or(false);
        if resumed {
            self.publish_state_for(&agent_id, AgentState::Running).await;
        }
    }
}
