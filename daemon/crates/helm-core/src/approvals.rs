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
//! Only the requester ([`ApprovalBroker::request`]) publishes events: one
//! `approval.requested` before it waits and one `approval.resolved` after, so
//! the log holds exactly one of each per approval.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use chrono::Utc;
use helm_protocol::payloads::{ApprovalRequestedPayload, ApprovalResolvedPayload};
use helm_protocol::rpc::codes;
use helm_protocol::{AgentOrigin, Approval, ApprovalDecision, ApprovalResolver, EventKind};
use helm_store::EventDraft;
use serde_json::Value;
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::bus::EventBus;
use crate::redact::redact;

/// How long a resolved approval is remembered, so a late answer gets
/// `APPROVAL_RESOLVED` rather than `APPROVAL_NOT_FOUND`.
const RETENTION: Duration = Duration::from_secs(10 * 60);

/// Tools whose `tool_input.file_path` names the file they change.
const FILE_TOOLS: [&str; 4] = ["Edit", "MultiEdit", "Write", "NotebookEdit"];

/// A permission request to broker.
#[derive(Debug, Clone)]
pub struct NewApproval {
    pub agent_id: String,
    pub tool_name: String,
    /// Redacted before it is stored or published.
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

/// Publish `approval.resolved` with the approval's final outcome, in a
/// detached task so a dropped requester cannot cut the publish short.
fn publish_resolved(
    bus: &Arc<EventBus>,
    stamp: &Stamp,
    id: &str,
    outcome: &ApprovalOutcome,
) -> Option<tokio::task::JoinHandle<()>> {
    let payload = ApprovalResolvedPayload {
        approval_id: id.to_string(),
        decision: outcome.decision,
        by: outcome.by,
        message: outcome.message.clone(),
    };
    let draft = stamp.draft(
        EventKind::ApprovalResolved,
        serde_json::to_value(&payload).unwrap_or(Value::Null),
    );
    let bus = bus.clone();
    let handle = tokio::runtime::Handle::try_current().ok()?;
    Some(handle.spawn(async move {
        if let Err(e) = bus.publish(draft).await {
            eprintln!("approvals: failed to publish approval.resolved: {e}");
        }
    }))
}

/// Armed while a requester waits. If the requester is dropped first, the
/// approval is resolved as `hookDisconnected` and its `approval.resolved`
/// event is still published.
struct Pending {
    bus: Arc<EventBus>,
    entries: Entries,
    stamp: Stamp,
    id: String,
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
        if let Some(outcome) = outcome_of(&self.entries, &self.id) {
            publish_resolved(&self.bus, &self.stamp, &self.id, &outcome);
        }
    }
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
        let mut tool_input = req.tool_input;
        redact(&mut tool_input);
        let file_path = req
            .file_path
            .or_else(|| file_path_for(&req.tool_name, &tool_input));
        let id = format!("ap_{}", Uuid::now_v7().simple());
        let approval = Approval {
            approval_id: id.clone(),
            agent_id: req.agent_id.clone(),
            tool_name: req.tool_name.clone(),
            tool_input: tool_input.clone(),
            file_path: file_path.clone(),
            origin: req.origin,
            requested_at: Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        };
        let stamp = Stamp {
            agent_id: req.agent_id,
            task_id: req.task_id,
            provider: req.provider,
            model: req.model,
        };
        let (wake, mut woken) = oneshot::channel();
        {
            let mut map = lock(&self.entries);
            prune(&mut map);
            map.insert(
                id.clone(),
                Entry {
                    approval,
                    outcome: None,
                    resolved_at: None,
                    wake: Some(wake),
                },
            );
        }
        let mut pending = Pending {
            bus: self.bus.clone(),
            entries: self.entries.clone(),
            stamp: stamp.clone(),
            id: id.clone(),
            armed: true,
        };

        // Registered first, so a client reacting to this event finds it.
        let requested = ApprovalRequestedPayload {
            approval_id: id.clone(),
            tool_name: req.tool_name,
            tool_input,
            file_path,
            origin: req.origin,
        };
        let draft = stamp.draft(
            EventKind::ApprovalRequested,
            serde_json::to_value(&requested).unwrap_or(Value::Null),
        );
        if let Err(e) = self.bus.publish(draft).await {
            // Still answerable through `approvals.list`.
            eprintln!("approvals: failed to publish approval.requested: {e}");
        }

        let fallback = match wait {
            WaitPolicy::NoWait => Some(ApprovalResolver::TimedOut),
            WaitPolicy::UntilAnswered => tokio::select! {
                biased;
                _ = &mut woken => None,
                () = cancel.cancelled() => Some(ApprovalResolver::HookDisconnected),
            },
            WaitPolicy::AtMost(d) => tokio::select! {
                biased;
                _ = &mut woken => None,
                () = cancel.cancelled() => Some(ApprovalResolver::HookDisconnected),
                () = tokio::time::sleep(d) => Some(ApprovalResolver::TimedOut),
            },
        };
        let fallback = ApprovalOutcome {
            decision: ApprovalDecision::None,
            by: fallback.unwrap_or(ApprovalResolver::HookDisconnected),
            message: None,
        };
        // A no-op if someone resolved it first; their outcome wins.
        let _ = settle(&self.entries, &id, fallback.clone());
        let outcome = outcome_of(&self.entries, &id).unwrap_or(fallback);
        pending.armed = false;
        if let Some(h) = publish_resolved(&self.bus, &stamp, &id, &outcome) {
            let _ = h.await;
        }
        outcome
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

    /// Deny every pending approval of `agent_id` (`agentStopped`).
    pub fn cancel_agent(&self, agent_id: &str) {
        let ids: Vec<String> = lock(&self.entries)
            .iter()
            .filter(|(_, e)| e.outcome.is_none() && e.approval.agent_id == agent_id)
            .map(|(id, _)| id.clone())
            .collect();
        for id in ids {
            let _ = settle(
                &self.entries,
                &id,
                ApprovalOutcome {
                    decision: ApprovalDecision::Deny,
                    by: ApprovalResolver::AgentStopped,
                    message: None,
                },
            );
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
                origin: AgentOrigin::Helm,
                requested_at: String::new(),
            },
            outcome: resolved_ago.map(|_| ApprovalOutcome {
                decision: ApprovalDecision::Allow,
                by: ApprovalResolver::Client,
                message: None,
            }),
            resolved_at: resolved_ago.and_then(|d| Instant::now().checked_sub(d)),
            wake: None,
        }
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
