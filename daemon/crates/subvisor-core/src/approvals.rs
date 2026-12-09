//! Approval broker: one place where every permission request waits for a
//! human's answer.
//!
//! An approval is resolved exactly once, by whoever gets there first: a client
//! (`approval.respond`), the agent stopping ([`ApprovalBroker::cancel_agent`]),
//! an outside observation such as an answer given in the terminal
//! ([`ApprovalBroker::resolve_external`]), the wait timing out, or the hook's
//! connection closing. The decision is made under the broker's lock, so racing
//! resolvers have exactly one winner; the losers get
//! [`ApprovalError::AlreadyResolved`].
//!
//! Only the requester publishes events: one `approval.requested` before it
//! waits and one `approval.resolved` after, so the log holds exactly one of
//! each per approval, in that order, even if the requester is dropped
//! mid-wait. [`ApprovalBroker::request`] does both steps;
//! [`ApprovalBroker::register`] and [`RegisteredApproval::wait`] split them for
//! callers that must know the approval id before anyone can answer it.
//!
//! The approval a client lists (`approvals.list`) carries the unredacted
//! `toolInput`, held in memory only; the `approval.requested` event that is
//! stored is redacted (spec §5.10).

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use chrono::Utc;
use serde_json::Value;
use subvisor_protocol::payloads::{ApprovalRequestedPayload, ApprovalResolvedPayload};
use subvisor_protocol::rpc::codes;
use subvisor_protocol::{AgentOrigin, Approval, ApprovalDecision, ApprovalResolver, EventKind};
use subvisor_store::EventDraft;
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::bus::EventBus;
use crate::redact::redact;

/// How long a resolved approval is remembered, so a late answer gets
/// `APPROVAL_RESOLVED` rather than `APPROVAL_NOT_FOUND`.
const RETENTION: Duration = Duration::from_secs(10 * 60);

/// Claude Code's deny message when Subvisor stops an agent with a pending (or new)
/// permission request.
pub const AGENT_STOPPING_MESSAGE: &str =
    "Subvisor is ending this agent; no further actions are allowed.";

/// Tools whose `tool_input.file_path` names the file they change.
const FILE_TOOLS: [&str; 4] = ["Edit", "MultiEdit", "Write", "NotebookEdit"];

/// A permission request to broker.
#[derive(Debug, Clone)]
pub struct NewApproval {
    pub agent_id: String,
    pub tool_name: String,
    /// Kept as is in memory (`approvals.list`); redacted in the stored event.
    pub tool_input: Value,
    /// Derived from `tool_input` (see [`file_path_for`]) when `None`.
    pub file_path: Option<String>,
    pub origin: AgentOrigin,
    /// Stamped on the approval's events, like the agent's other events.
    pub task_id: Option<String>,
    pub provider: String,
    pub model: Option<String>,
}

/// How long [`ApprovalBroker::request`] waits for an answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaitPolicy {
    UntilAnswered,
    /// Resolved as `timedOut` (no decision) after this long.
    AtMost(Duration),
    /// Resolved as `timedOut` (no decision) at once.
    NoWait,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalOutcome {
    pub decision: ApprovalDecision,
    pub by: ApprovalResolver,
    pub message: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ApprovalError {
    #[error("approval not found")]
    NotFound,
    #[error("approval already resolved")]
    AlreadyResolved,
}

impl ApprovalError {
    pub fn rpc_code(&self) -> i32 {
        match self {
            Self::NotFound => codes::APPROVAL_NOT_FOUND,
            Self::AlreadyResolved => codes::APPROVAL_RESOLVED,
        }
    }
}

/// `tool_input.file_path` for tools that edit a file, else `None`.
/// (`NotebookEdit` names its file `notebook_path`; that is accepted too.)
pub fn file_path_for(tool_name: &str, tool_input: &Value) -> Option<String> {
    if !FILE_TOOLS.contains(&tool_name) {
        return None;
    }
    let path = match tool_input.get("file_path") {
        None if tool_name == "NotebookEdit" => tool_input.get("notebook_path"),
        p => p,
    };
    path.and_then(Value::as_str).map(str::to_string)
}

struct Entry {
    approval: Approval,
    outcome: Option<ApprovalOutcome>,
    resolved_at: Option<Instant>,
    /// Wakes the waiting requester; taken when the approval is resolved.
    wake: Option<oneshot::Sender<()>>,
    /// Duplicate requests that joined this one (see [`ApprovalBroker::register_or_join`]).
    joiners: Vec<oneshot::Sender<ApprovalOutcome>>,
}

type Entries = Arc<Mutex<HashMap<String, Entry>>>;

pub struct ApprovalBroker {
    bus: Arc<EventBus>,
    entries: Entries,
}

/// Event identity for one approval's events.
#[derive(Clone)]
struct Stamp {
    agent_id: String,
    task_id: Option<String>,
    provider: String,
    model: Option<String>,
}

impl Stamp {
    fn draft(&self, kind: EventKind, payload: Value) -> EventDraft {
        EventDraft {
            agent_id: self.agent_id.clone(),
            task_id: self.task_id.clone(),
            provider: self.provider.clone(),
            model: self.model.clone(),
            kind,
            payload,
            usage: None,
        }
    }
}

fn lock(entries: &Entries) -> MutexGuard<'_, HashMap<String, Entry>> {
    // Poisoning only means another thread panicked; the map is still usable.
    entries.lock().unwrap_or_else(|e| e.into_inner())
}

/// Drop resolved approvals older than [`RETENTION`].
fn prune(map: &mut HashMap<String, Entry>) {
    let now = Instant::now();
    map.retain(|_, e| {
        e.resolved_at
            .is_none_or(|t| now.duration_since(t) < RETENTION)
    });
}

/// Resolve `id` unless it already is. The single place a decision is made.
fn settle(entries: &Entries, id: &str, outcome: ApprovalOutcome) -> Result<(), ApprovalError> {
    let mut map = lock(entries);
    prune(&mut map);
    let e = map.get_mut(id).ok_or(ApprovalError::NotFound)?;
    if e.outcome.is_some() {
        return Err(ApprovalError::AlreadyResolved);
    }
    for joiner in e.joiners.drain(..) {
        let _ = joiner.send(outcome.clone());
    }
    e.outcome = Some(outcome);
    e.resolved_at = Some(Instant::now());
    if let Some(wake) = e.wake.take() {
        let _ = wake.send(());
    }
    Ok(())
}

fn outcome_of(entries: &Entries, id: &str) -> Option<ApprovalOutcome> {
    lock(entries).get(id).and_then(|e| e.outcome.clone())
}

fn resolved_draft(stamp: &Stamp, id: &str, outcome: &ApprovalOutcome) -> EventDraft {
    let payload = ApprovalResolvedPayload {
        approval_id: id.to_string(),
        decision: outcome.decision,
        by: outcome.by,
        message: outcome.message.clone(),
    };
    stamp.draft(
        EventKind::ApprovalResolved,
        serde_json::to_value(&payload).unwrap_or(Value::Null),
    )
}

async fn publish_logged(bus: &EventBus, draft: EventDraft) {
    let kind = draft.kind;
    if let Err(e) = bus.publish(draft).await {
        eprintln!("approvals: failed to publish {kind:?}: {e}");
    }
}

/// Where the approval's `approval.requested` event is.
enum Requested {
    NotPublished(EventDraft),
    /// Publishing in a detached task, so a dropped requester cannot cut it short.
    Publishing(tokio::task::JoinHandle<()>),
    Published,
}

/// Armed until the requester has decided the outcome. If the requester is
/// dropped first, the approval is resolved as `hookDisconnected`, and both
/// events are still published, `approval.requested` first.
struct Pending {
    bus: Arc<EventBus>,
    entries: Entries,
    stamp: Stamp,
    id: String,
    requested: Requested,
    armed: bool,
}

impl Drop for Pending {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let _ = settle(
            &self.entries,
            &self.id,
            ApprovalOutcome {
                decision: ApprovalDecision::None,
                by: ApprovalResolver::HookDisconnected,
                message: None,
            },
        );
        let Some(outcome) = outcome_of(&self.entries, &self.id) else {
            return;
        };
        let resolved = resolved_draft(&self.stamp, &self.id, &outcome);
        let requested = std::mem::replace(&mut self.requested, Requested::Published);
        let bus = self.bus.clone();
        let Ok(rt) = tokio::runtime::Handle::try_current() else {
            return;
        };
        rt.spawn(async move {
            match requested {
                Requested::NotPublished(draft) => publish_logged(&bus, draft).await,
                Requested::Publishing(h) => {
                    let _ = h.await;
                }
                Requested::Published => {}
            }
            publish_logged(&bus, resolved).await;
        });
    }
}

/// An approval the broker knows (it is listed, and can be answered) whose
/// requester has not started waiting yet. See [`ApprovalBroker::register`].
pub struct RegisteredApproval {
    woken: oneshot::Receiver<()>,
    guard: Pending,
}

impl RegisteredApproval {
    pub fn id(&self) -> &str {
        &self.guard.id
    }

    /// Publish `approval.requested`, wait per `wait` (or until `cancel`
    /// fires: `hookDisconnected`), publish `approval.resolved` and return the
    /// outcome. An answer given before this was called still wins.
    pub async fn wait(mut self, wait: WaitPolicy, cancel: CancellationToken) -> ApprovalOutcome {
        if let Requested::NotPublished(draft) =
            std::mem::replace(&mut self.guard.requested, Requested::Published)
        {
            let bus = self.guard.bus.clone();
            self.guard.requested = Requested::Publishing(tokio::spawn(async move {
                // Still answerable through `approvals.list` if this fails.
                publish_logged(&bus, draft).await;
            }));
        }
        if let Requested::Publishing(h) = &mut self.guard.requested {
            let _ = h.await;
        }
        self.guard.requested = Requested::Published;

        let woken = &mut self.woken;
        let fallback = match wait {
            WaitPolicy::NoWait => Some(ApprovalResolver::TimedOut),
            WaitPolicy::UntilAnswered => tokio::select! {
                biased;
                _ = woken => None,
                () = cancel.cancelled() => Some(ApprovalResolver::HookDisconnected),
            },
            WaitPolicy::AtMost(d) => tokio::select! {
                biased;
                _ = woken => None,
                () = cancel.cancelled() => Some(ApprovalResolver::HookDisconnected),
                () = tokio::time::sleep(d) => Some(ApprovalResolver::TimedOut),
            },
        };
        let fallback = ApprovalOutcome {
            decision: ApprovalDecision::None,
            by: fallback.unwrap_or(ApprovalResolver::HookDisconnected),
            message: None,
        };
        let g = &mut self.guard;
        // A no-op if someone resolved it first; their outcome wins.
        let _ = settle(&g.entries, &g.id, fallback.clone());
        let outcome = outcome_of(&g.entries, &g.id).unwrap_or(fallback);
        g.armed = false;
        // Detached, so a dropped requester cannot cut the publish short.
        let bus = g.bus.clone();
        let draft = resolved_draft(&g.stamp, &g.id, &outcome);
        let _ = tokio::spawn(async move { publish_logged(&bus, draft).await }).await;
        outcome
    }
}

/// A duplicate request that joined a pending approval: it gets that
/// approval's outcome and publishes nothing of its own.
pub struct JoinedApproval {
    id: String,
    outcome: oneshot::Receiver<ApprovalOutcome>,
}

impl JoinedApproval {
    pub fn id(&self) -> &str {
        &self.id
    }

    /// The joined approval's outcome, or `None` if `cancel` fires first.
    pub async fn wait(self, cancel: CancellationToken) -> Option<ApprovalOutcome> {
        tokio::select! {
            biased;
            r = self.outcome => r.ok(),
            () = cancel.cancelled() => None,
        }
    }
}

/// What [`ApprovalBroker::register_or_join`] did.
pub enum Registration {
    New(Box<RegisteredApproval>),
    Joined(JoinedApproval),
}

impl ApprovalBroker {
    pub fn new(bus: Arc<EventBus>) -> ApprovalBroker {
        ApprovalBroker {
            bus,
            entries: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Register an approval, publish `approval.requested`, wait per `wait`
    /// (or until `cancel` fires: `hookDisconnected`), publish
    /// `approval.resolved` and return the outcome.
    pub async fn request(
        &self,
        req: NewApproval,
        wait: WaitPolicy,
        cancel: CancellationToken,
    ) -> ApprovalOutcome {
        self.register(req).wait(wait, cancel).await
    }

    /// Register an approval without waiting: from now on it is listed and can
    /// be answered or resolved. Nothing is published until
    /// [`RegisteredApproval::wait`]; dropping the result instead resolves it
    /// as `hookDisconnected` (both events are still published).
    pub fn register(&self, req: NewApproval) -> RegisteredApproval {
        match self.register_inner(req, false) {
            Registration::New(r) => *r,
            Registration::Joined(_) => unreachable!("joining was not allowed"),
        }
    }

    /// Like [`ApprovalBroker::register`], unless a pending approval of the
    /// same agent and origin asks about the same call (equal `tool_name` and
    /// `tool_input`): then join it. A Subvisor-run agent can have its hook
    /// reported twice for one request (the installed plugin and the
    /// `--plugin-dir` copy); both hooks then get the one answer.
    pub fn register_or_join(&self, req: NewApproval) -> Registration {
        self.register_inner(req, true)
    }

    fn register_inner(&self, req: NewApproval, join: bool) -> Registration {
        let file_path = req
            .file_path
            .clone()
            .or_else(|| file_path_for(&req.tool_name, &req.tool_input));
        let id = format!("ap_{}", Uuid::now_v7().simple());
        let requested_at = Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        let mut redacted = req.tool_input.clone();
        redact(&mut redacted);
        let requested = ApprovalRequestedPayload {
            approval_id: id.clone(),
            agent_id: req.agent_id.clone(),
            tool_name: req.tool_name.clone(),
            tool_input: redacted,
            file_path: file_path.clone(),
            origin: req.origin,
            requested_at: requested_at.clone(),
        };
        let approval = Approval {
            approval_id: id.clone(),
            agent_id: req.agent_id.clone(),
            tool_name: req.tool_name,
            tool_input: req.tool_input,
            file_path,
            origin: req.origin,
            requested_at,
        };
        let stamp = Stamp {
            agent_id: req.agent_id,
            task_id: req.task_id,
            provider: req.provider,
            model: req.model,
        };
        let requested = stamp.draft(
            EventKind::ApprovalRequested,
            serde_json::to_value(&requested).unwrap_or(Value::Null),
        );
        let (wake, woken) = oneshot::channel();
        {
            let mut map = lock(&self.entries);
            prune(&mut map);
            if join
                && let Some((id, e)) = map.iter_mut().find(|(_, e)| {
                    e.outcome.is_none()
                        && e.approval.agent_id == approval.agent_id
                        && e.approval.origin == approval.origin
                        && e.approval.tool_name == approval.tool_name
                        && e.approval.tool_input == approval.tool_input
                })
            {
                let (tx, rx) = oneshot::channel();
                e.joiners.push(tx);
                return Registration::Joined(JoinedApproval {
                    id: id.clone(),
                    outcome: rx,
                });
            }
            map.insert(
                id.clone(),
                Entry {
                    approval,
                    outcome: None,
                    resolved_at: None,
                    wake: Some(wake),
                    joiners: Vec::new(),
                },
            );
        }
        Registration::New(Box::new(RegisteredApproval {
            woken,
            guard: Pending {
                bus: self.bus.clone(),
                entries: self.entries.clone(),
                stamp,
                id,
                requested: Requested::NotPublished(requested),
                armed: true,
            },
        }))
    }

    /// A client's answer. `decision` is `Allow` or `Deny` (the server rejects `None`).
    pub fn respond(
        &self,
        approval_id: &str,
        decision: ApprovalDecision,
        message: Option<String>,
    ) -> Result<(), ApprovalError> {
        settle(
            &self.entries,
            approval_id,
            ApprovalOutcome {
                decision,
                by: ApprovalResolver::Client,
                message,
            },
        )
    }

    /// Resolve without a decision because the question was settled elsewhere
    /// (e.g. answered in the terminal). A no-op if already resolved or unknown.
    pub fn resolve_external(&self, approval_id: &str, by: ApprovalResolver) {
        let _ = settle(
            &self.entries,
            approval_id,
            ApprovalOutcome {
                decision: ApprovalDecision::None,
                by,
                message: None,
            },
        );
    }

    /// Unresolved approvals, oldest first.
    pub fn pending(&self) -> Vec<Approval> {
        let map = lock(&self.entries);
        let mut out: Vec<Approval> = map
            .values()
            .filter(|e| e.outcome.is_none())
            .map(|e| e.approval.clone())
            .collect();
        // Approval ids are UUIDv7, so id order is creation order.
        out.sort_by(|a, b| a.approval_id.cmp(&b.approval_id));
        out
    }

    pub fn pending_for(&self, agent_id: &str) -> u32 {
        let n = lock(&self.entries)
            .values()
            .filter(|e| e.outcome.is_none() && e.approval.agent_id == agent_id)
            .count();
        u32::try_from(n).unwrap_or(u32::MAX)
    }

    /// Resolve every pending approval of `agent_id`, whatever its origin, as
    /// `agentStopped`, denied with `message`. For a terminal session's that
    /// is a deny decision too: Claude Code closes its own prompt.
    pub fn deny_agent(&self, agent_id: &str, message: &str) {
        let pending: Vec<String> = lock(&self.entries)
            .iter()
            .filter(|(_, e)| e.outcome.is_none() && e.approval.agent_id == agent_id)
            .map(|(id, _)| id.clone())
            .collect();
        for id in pending {
            let outcome = ApprovalOutcome {
                decision: ApprovalDecision::Deny,
                by: ApprovalResolver::AgentStopped,
                message: Some(message.to_string()),
            };
            let _ = settle(&self.entries, &id, outcome);
        }
    }

    /// Resolve every pending approval of `agent_id` as `agentStopped`: denied
    /// with [`AGENT_STOPPING_MESSAGE`] for Subvisor-run agents; without a decision
    /// for terminal sessions, whose own prompt stays in charge.
    pub fn cancel_agent(&self, agent_id: &str) {
        let pending: Vec<(String, AgentOrigin)> = lock(&self.entries)
            .iter()
            .filter(|(_, e)| e.outcome.is_none() && e.approval.agent_id == agent_id)
            .map(|(id, e)| (id.clone(), e.approval.origin))
            .collect();
        for (id, origin) in pending {
            let outcome = match origin {
                AgentOrigin::Subvisor => ApprovalOutcome {
                    decision: ApprovalDecision::Deny,
                    by: ApprovalResolver::AgentStopped,
                    message: Some(AGENT_STOPPING_MESSAGE.to_string()),
                },
                AgentOrigin::Terminal => ApprovalOutcome {
                    decision: ApprovalDecision::None,
                    by: ApprovalResolver::AgentStopped,
                    message: None,
                },
            };
            let _ = settle(&self.entries, &id, outcome);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn file_path_only_for_file_tools() {
        let input = json!({"file_path": "/a.rs", "notebook_path": "/n.ipynb"});
        for t in ["Edit", "MultiEdit", "Write", "NotebookEdit"] {
            assert_eq!(file_path_for(t, &input).as_deref(), Some("/a.rs"), "{t}");
        }
        assert_eq!(file_path_for("Bash", &input), None);
        assert_eq!(file_path_for("Read", &input), None);
        assert_eq!(file_path_for("Write", &json!({})), None);
        assert_eq!(
            file_path_for("NotebookEdit", &json!({"notebook_path": "/n.ipynb"})).as_deref(),
            Some("/n.ipynb")
        );
        assert_eq!(file_path_for("Edit", &json!({"notebook_path": "/n"})), None);
    }

    fn entry(agent: &str, resolved_ago: Option<Duration>) -> Entry {
        Entry {
            approval: Approval {
                approval_id: "x".into(),
                agent_id: agent.into(),
                tool_name: "Bash".into(),
                tool_input: json!({}),
                file_path: None,
                origin: AgentOrigin::Subvisor,
                requested_at: String::new(),
            },
            outcome: resolved_ago.map(|_| ApprovalOutcome {
                decision: ApprovalDecision::Allow,
                by: ApprovalResolver::Client,
                message: None,
            }),
            resolved_at: resolved_ago.and_then(|d| Instant::now().checked_sub(d)),
            wake: None,
            joiners: Vec::new(),
        }
    }

    fn new_approval() -> NewApproval {
        NewApproval {
            agent_id: "ag".into(),
            tool_name: "Bash".into(),
            tool_input: json!({"command": "ls"}),
            file_path: None,
            origin: AgentOrigin::Subvisor,
            task_id: None,
            provider: "claude-code".into(),
            model: None,
        }
    }

    async fn kinds_when_settled(bus: &EventBus) -> Vec<(EventKind, Value)> {
        for _ in 0..200 {
            let evs = bus.store().events_after(None, 0, 100).await.unwrap();
            if evs.iter().any(|e| e.kind == EventKind::ApprovalResolved) {
                return evs.into_iter().map(|e| (e.kind, e.payload)).collect();
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("approval.resolved never published");
    }

    /// A requester dropped before or while waiting still leaves exactly one
    /// `approval.requested` followed by one `approval.resolved`.
    #[tokio::test]
    async fn dropped_requester_records_both_events_in_order() {
        // Dropped before `wait`.
        let bus = Arc::new(EventBus::new(
            subvisor_store::Store::open_memory().await.unwrap(),
            16,
        ));
        let broker = ApprovalBroker::new(bus.clone());
        let registered = broker.register(new_approval());
        assert_eq!(broker.pending().len(), 1);
        drop(registered);
        let evs = kinds_when_settled(&bus).await;
        assert_eq!(
            evs.iter().map(|(k, _)| *k).collect::<Vec<_>>(),
            vec![EventKind::ApprovalRequested, EventKind::ApprovalResolved]
        );
        assert_eq!(evs[1].1["by"], "hookDisconnected");
        assert!(broker.pending().is_empty());

        // Dropped mid-wait.
        let bus = Arc::new(EventBus::new(
            subvisor_store::Store::open_memory().await.unwrap(),
            16,
        ));
        let broker = Arc::new(ApprovalBroker::new(bus.clone()));
        let waiter = {
            let broker = broker.clone();
            tokio::spawn(async move {
                broker
                    .request(
                        new_approval(),
                        WaitPolicy::UntilAnswered,
                        CancellationToken::new(),
                    )
                    .await
            })
        };
        for _ in 0..200 {
            if !broker.pending().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        waiter.abort();
        let evs = kinds_when_settled(&bus).await;
        assert_eq!(
            evs.iter().map(|(k, _)| *k).collect::<Vec<_>>(),
            vec![EventKind::ApprovalRequested, EventKind::ApprovalResolved]
        );
        assert_eq!(evs[1].1["by"], "hookDisconnected");
    }

    /// An answer given between `register` and `wait` wins.
    #[tokio::test]
    async fn answer_before_wait_wins() {
        let bus = Arc::new(EventBus::new(
            subvisor_store::Store::open_memory().await.unwrap(),
            16,
        ));
        let broker = ApprovalBroker::new(bus.clone());
        let registered = broker.register(new_approval());
        let id = registered.id().to_string();
        broker.resolve_external(&id, ApprovalResolver::AnsweredInTerminal);
        let out = registered
            .wait(
                WaitPolicy::AtMost(Duration::from_secs(5)),
                CancellationToken::new(),
            )
            .await;
        assert_eq!(out.by, ApprovalResolver::AnsweredInTerminal);
        let evs = bus.store().events_after(None, 0, 100).await.unwrap();
        assert_eq!(evs.len(), 2);
        assert_eq!(evs[0].kind, EventKind::ApprovalRequested);
    }

    #[test]
    fn resolved_approvals_are_kept_for_ten_minutes() {
        let entries: Entries = Arc::new(Mutex::new(HashMap::new()));
        {
            let mut m = lock(&entries);
            m.insert(
                "fresh".into(),
                entry("a", Some(Duration::from_secs(9 * 60))),
            );
            m.insert("old".into(), entry("a", Some(Duration::from_secs(11 * 60))));
            m.insert("open".into(), entry("a", None));
        }
        let ok = ApprovalOutcome {
            decision: ApprovalDecision::Deny,
            by: ApprovalResolver::Client,
            message: None,
        };
        assert_eq!(
            settle(&entries, "fresh", ok.clone()),
            Err(ApprovalError::AlreadyResolved)
        );
        assert_eq!(
            settle(&entries, "old", ok.clone()),
            Err(ApprovalError::NotFound)
        );
        assert_eq!(settle(&entries, "open", ok.clone()), Ok(()));
        assert_eq!(
            settle(&entries, "open", ok),
            Err(ApprovalError::AlreadyResolved)
        );
    }
}
