//! Approval broker and `hook.report` for Helm-run agents.

use std::sync::Arc;
use std::time::Duration;

use helm_adapters::Adapter;
use helm_adapters::fake::FakeAdapter;
use helm_core::RequestCtx;
use helm_core::approvals::{ApprovalError, ApprovalOutcome, NewApproval, WaitPolicy};
use helm_core::bus::EventBus;
use helm_core::hooks::handle_hook;
use helm_core::supervisor::{Supervisor, SupervisorConfig};
use helm_protocol::payloads::{ApprovalResolvedPayload, StatePayload};
use helm_protocol::rpc::{DispatchParams, HookReportParams, HookReportResult, codes};
use helm_protocol::{
    AgentOrigin, AgentState, ApprovalDecision, ApprovalResolver, Event, EventKind,
};
use helm_store::Store;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

async fn setup() -> (Arc<Supervisor>, Arc<EventBus>) {
    let store = Store::open_memory().await.unwrap();
    let bus = Arc::new(EventBus::new(store, 1024));
    // An endless first turn: the agent stays `running` until messaged, finished or killed.
    let fake: Arc<dyn Adapter> = Arc::new(FakeAdapter {
        interval: Duration::from_millis(20),
        ticks: None,
    });
    (
        Supervisor::new(bus.clone(), vec![fake], SupervisorConfig::default()),
        bus,
    )
}

/// A conversation whose `running` state is already in the log (the adapter,
/// and so any hook, only starts after it is published).
async fn running_agent(sup: &Arc<Supervisor>, bus: &EventBus) -> String {
    let id = sup
        .dispatch(DispatchParams {
            prompt: "hi".into(),
            provider: "fake".into(),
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
    assert_eq!(sup.state(&id), Some(AgentState::Running));
    for _ in 0..500 {
        if states(&events(bus, &id).await).contains(&AgentState::Running) {
            return id;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("agent never published running");
}

fn ctx() -> RequestCtx {
    RequestCtx {
        conn_closed: CancellationToken::new(),
        approvals_capable: false,
    }
}

fn permission_request(agent_id: Option<&str>) -> HookReportParams {
    HookReportParams {
        event: "PermissionRequest".into(),
        payload: json!({
            "session_id": "s1",
            "transcript_path": "/tmp/t.jsonl",
            "cwd": "/tmp",
            "permission_mode": "default",
            "hook_event_name": "PermissionRequest",
            "tool_name": "Write",
            "tool_input": {"file_path": "/tmp/hello.txt", "content": "hi"},
            "permission_suggestions": [],
        }),
        helm_agent_id: agent_id.map(str::to_string),
        claude_pid: None,
    }
}

/// Run a `PermissionRequest` hook in the background, as the server would.
fn spawn_hook(
    sup: &Arc<Supervisor>,
    agent_id: &str,
    ctx: RequestCtx,
) -> tokio::task::JoinHandle<HookReportResult> {
    let sup = sup.clone();
    let p = permission_request(Some(agent_id));
    tokio::spawn(async move { handle_hook(&sup, p, ctx).await })
}

/// Wait until the broker has a pending approval and return its id.
async fn pending_id(sup: &Supervisor) -> String {
    for _ in 0..500 {
        if let Some(a) = sup.approvals().pending().first() {
            return a.approval_id.clone();
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("no approval became pending");
}

async fn events(bus: &EventBus, id: &str) -> Vec<Event> {
    bus.store().events_after(Some(id), 0, 1000).await.unwrap()
}

async fn resolved_events(bus: &EventBus, id: &str) -> Vec<ApprovalResolvedPayload> {
    events(bus, id)
        .await
        .into_iter()
        .filter(|e| e.kind == EventKind::ApprovalResolved)
        .map(|e| serde_json::from_value(e.payload).unwrap())
        .collect()
}

fn states(evs: &[Event]) -> Vec<AgentState> {
    evs.iter()
        .filter(|e| e.kind == EventKind::State)
        .map(|e| {
            serde_json::from_value::<StatePayload>(e.payload.clone())
                .unwrap()
                .state
        })
        .collect()
}

async fn finish_hook(h: tokio::task::JoinHandle<HookReportResult>) -> Option<Value> {
    tokio::time::timeout(Duration::from_secs(5), h)
        .await
        .expect("hook never returned")
        .unwrap()
        .output
}

#[tokio::test]
async fn approval_allow_returns_allow_output() {
    let (sup, bus) = setup().await;
    let id = running_agent(&sup, &bus).await;
    let hook = spawn_hook(&sup, &id, ctx());
    let ap = pending_id(&sup).await;
    let pending = sup.approvals().pending();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].agent_id, id);
    assert_eq!(pending[0].tool_name, "Write");
    assert_eq!(pending[0].file_path.as_deref(), Some("/tmp/hello.txt"));
    assert_eq!(pending[0].origin, AgentOrigin::Helm);
    sup.approvals()
        .respond(&ap, ApprovalDecision::Allow, None)
        .unwrap();
    assert_eq!(
        finish_hook(hook).await,
        Some(
            json!({"hookSpecificOutput":{"hookEventName":"PermissionRequest","decision":{"behavior":"allow"}}})
        )
    );
    assert!(sup.approvals().pending().is_empty());
    let evs = events(&bus, &id).await;
    let requested: Vec<&Event> = evs
        .iter()
        .filter(|e| e.kind == EventKind::ApprovalRequested)
        .collect();
    assert_eq!(requested.len(), 1);
    assert_eq!(requested[0].payload["approvalId"], json!(ap));
    assert_eq!(requested[0].payload["filePath"], json!("/tmp/hello.txt"));
    assert_eq!(requested[0].task_id, evs[0].task_id);
    assert_eq!(requested[0].provider, "fake");
    let resolved = resolved_events(&bus, &id).await;
    assert_eq!(resolved.len(), 1);
    assert_eq!(resolved[0].decision, ApprovalDecision::Allow);
    assert_eq!(resolved[0].by, ApprovalResolver::Client);
    sup.kill(&id).await.unwrap();
}

#[tokio::test]
async fn approval_deny_carries_message() {
    let (sup, bus) = setup().await;
    let id = running_agent(&sup, &bus).await;
    let hook = spawn_hook(&sup, &id, ctx());
    let ap = pending_id(&sup).await;
    sup.approvals()
        .respond(&ap, ApprovalDecision::Deny, Some("use bye.txt".into()))
        .unwrap();
    assert_eq!(
        finish_hook(hook).await,
        Some(
            json!({"hookSpecificOutput":{"hookEventName":"PermissionRequest","decision":{"behavior":"deny","message":"use bye.txt"}}})
        )
    );
    sup.kill(&id).await.unwrap();
}

#[tokio::test]
async fn approval_deny_without_message_uses_default() {
    let (sup, bus) = setup().await;
    let id = running_agent(&sup, &bus).await;
    let hook = spawn_hook(&sup, &id, ctx());
    let ap = pending_id(&sup).await;
    sup.approvals()
        .respond(&ap, ApprovalDecision::Deny, None)
        .unwrap();
    assert_eq!(
        finish_hook(hook).await,
        Some(
            json!({"hookSpecificOutput":{"hookEventName":"PermissionRequest","decision":{"behavior":"deny","message":"Rejected in Helm"}}})
        )
    );
    sup.kill(&id).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn approval_first_response_wins() {
    let (sup, bus) = setup().await;
    let id = running_agent(&sup, &bus).await;
    let hook = spawn_hook(&sup, &id, ctx());
    let ap = pending_id(&sup).await;
    let barrier = Arc::new(tokio::sync::Barrier::new(2));
    let answers = [ApprovalDecision::Allow, ApprovalDecision::Deny].map(|d| {
        let (sup, ap, barrier) = (sup.clone(), ap.clone(), barrier.clone());
        tokio::spawn(async move {
            barrier.wait().await;
            sup.approvals().respond(&ap, d, None)
        })
    });
    let mut results = Vec::new();
    for a in answers {
        results.push(a.await.unwrap());
    }
    assert_eq!(
        results.iter().filter(|r| r.is_ok()).count(),
        1,
        "{results:?}"
    );
    assert_eq!(
        results
            .iter()
            .filter(|r| matches!(r, Err(ApprovalError::AlreadyResolved)))
            .count(),
        1,
        "{results:?}"
    );
    let output = finish_hook(hook).await.unwrap();
    let behavior = output["hookSpecificOutput"]["decision"]["behavior"].clone();
    // A late answer is still recognised as late, not unknown.
    assert!(matches!(
        sup.approvals().respond(&ap, ApprovalDecision::Allow, None),
        Err(ApprovalError::AlreadyResolved)
    ));
    let resolved = resolved_events(&bus, &id).await;
    assert_eq!(resolved.len(), 1, "{resolved:?}");
    let winner = if behavior == "allow" {
        ApprovalDecision::Allow
    } else {
        ApprovalDecision::Deny
    };
    assert_eq!(resolved[0].decision, winner);
    sup.kill(&id).await.unwrap();
}

#[tokio::test]
async fn approval_cancelled_when_agent_killed() {
    let (sup, bus) = setup().await;
    let id = running_agent(&sup, &bus).await;
    let hook = spawn_hook(&sup, &id, ctx());
    pending_id(&sup).await;
    assert_eq!(sup.kill(&id).await.unwrap(), AgentState::Killed);
    let output = finish_hook(hook).await.unwrap();
    assert_eq!(
        output["hookSpecificOutput"]["decision"]["behavior"],
        json!("deny")
    );
    let resolved = resolved_events(&bus, &id).await;
    assert_eq!(resolved.len(), 1);
    assert_eq!(resolved[0].decision, ApprovalDecision::Deny);
    assert_eq!(resolved[0].by, ApprovalResolver::AgentStopped);
    assert!(sup.approvals().pending().is_empty());
    let evs = events(&bus, &id).await;
    assert_eq!(states(&evs).last(), Some(&AgentState::Killed), "{evs:?}");
}

#[tokio::test]
async fn approval_cancelled_when_agent_finished() {
    let (sup, bus) = setup().await;
    let id = running_agent(&sup, &bus).await;
    let hook = spawn_hook(&sup, &id, ctx());
    pending_id(&sup).await;
    sup.finish(&id).await.unwrap();
    let output = finish_hook(hook).await.unwrap();
    assert_eq!(
        output["hookSpecificOutput"]["decision"],
        json!({"behavior": "deny", "message": "Helm is ending this agent; no further actions are allowed."})
    );
    let resolved = resolved_events(&bus, &id).await;
    assert_eq!(resolved.len(), 1);
    assert_eq!(resolved[0].by, ApprovalResolver::AgentStopped);
}

#[tokio::test]
async fn approval_state_transitions() {
    let (sup, bus) = setup().await;
    let id = running_agent(&sup, &bus).await;
    let hook = spawn_hook(&sup, &id, ctx());
    let ap = pending_id(&sup).await;
    assert_eq!(sup.state(&id), Some(AgentState::AwaitingApproval));
    let summary = sup.list().into_iter().find(|a| a.agent_id == id).unwrap();
    assert_eq!(summary.pending_approvals, 1);
    sup.approvals()
        .respond(&ap, ApprovalDecision::Allow, None)
        .unwrap();
    finish_hook(hook).await;
    assert_eq!(sup.state(&id), Some(AgentState::Running));
    let summary = sup.list().into_iter().find(|a| a.agent_id == id).unwrap();
    assert_eq!(summary.pending_approvals, 0);
    let evs = events(&bus, &id).await;
    assert_eq!(
        states(&evs),
        vec![
            AgentState::Created,
            AgentState::Running,
            AgentState::AwaitingApproval,
            AgentState::Running
        ]
    );
    // Order: awaitingApproval, approval.requested, approval.resolved, running.
    let kinds: Vec<EventKind> = evs
        .iter()
        .filter(|e| e.kind != EventKind::MessageDelta)
        .map(|e| e.kind)
        .skip(3)
        .collect();
    assert_eq!(
        kinds,
        vec![
            EventKind::State,
            EventKind::ApprovalRequested,
            EventKind::ApprovalResolved,
            EventKind::State
        ]
    );
    sup.kill(&id).await.unwrap();
}

#[tokio::test]
async fn concurrent_approvals_keep_agent_awaiting_until_both_resolve() {
    let (sup, bus) = setup().await;
    let id = running_agent(&sup, &bus).await;
    let h1 = spawn_hook(&sup, &id, ctx());
    let h2 = spawn_hook(&sup, &id, ctx());
    for _ in 0..500 {
        if sup.approvals().pending().len() == 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let ids: Vec<String> = sup
        .approvals()
        .pending()
        .into_iter()
        .map(|a| a.approval_id)
        .collect();
    assert_eq!(ids.len(), 2);
    assert_eq!(sup.approvals().pending_for(&id), 2);
    sup.approvals()
        .respond(&ids[0], ApprovalDecision::Allow, None)
        .unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(sup.state(&id), Some(AgentState::AwaitingApproval));
    sup.approvals()
        .respond(&ids[1], ApprovalDecision::Allow, None)
        .unwrap();
    finish_hook(h1).await;
    finish_hook(h2).await;
    assert_eq!(sup.state(&id), Some(AgentState::Running));
    assert_eq!(
        states(&events(&bus, &id).await),
        vec![
            AgentState::Created,
            AgentState::Running,
            AgentState::AwaitingApproval,
            AgentState::Running
        ]
    );
    sup.kill(&id).await.unwrap();
}

#[tokio::test]
async fn hook_connection_closed_stops_waiting() {
    let (sup, bus) = setup().await;
    let id = running_agent(&sup, &bus).await;
    let c = ctx();
    let hook = spawn_hook(&sup, &id, c.clone());
    let ap = pending_id(&sup).await;
    c.conn_closed.cancel();
    assert_eq!(finish_hook(hook).await, None);
    let resolved = resolved_events(&bus, &id).await;
    assert_eq!(resolved.len(), 1);
    assert_eq!(resolved[0].decision, ApprovalDecision::None);
    assert_eq!(resolved[0].by, ApprovalResolver::HookDisconnected);
    assert!(matches!(
        sup.approvals().respond(&ap, ApprovalDecision::Allow, None),
        Err(ApprovalError::AlreadyResolved)
    ));
    assert_eq!(sup.state(&id), Some(AgentState::Running));
    sup.kill(&id).await.unwrap();
}

#[tokio::test]
async fn unknown_helm_agent_hook_is_noop() {
    let (sup, bus) = setup().await;
    let r = tokio::time::timeout(
        Duration::from_secs(1),
        handle_hook(&sup, permission_request(Some("ag_nope")), ctx()),
    )
    .await
    .expect("must not wait");
    assert_eq!(r.output, None);
    assert!(sup.approvals().pending().is_empty());
    assert!(
        bus.store()
            .events_after(None, 0, 10)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn non_permission_hook_events_are_noop() {
    let (sup, bus) = setup().await;
    let id = running_agent(&sup, &bus).await;
    let non_delta = |evs: Vec<Event>| -> Vec<EventKind> {
        evs.into_iter()
            .filter(|e| e.kind != EventKind::MessageDelta)
            .map(|e| e.kind)
            .collect()
    };
    let before = non_delta(events(&bus, &id).await);
    for event in ["PreToolUse", "PostToolUse", "Stop", "SessionEnd"] {
        let p = HookReportParams {
            event: event.into(),
            payload: json!({"hook_event_name": event}),
            helm_agent_id: Some(id.clone()),
            claude_pid: None,
        };
        assert_eq!(handle_hook(&sup, p, ctx()).await.output, None);
    }
    assert_eq!(non_delta(events(&bus, &id).await), before);
    assert_eq!(sup.state(&id), Some(AgentState::Running));
    assert!(sup.approvals().pending().is_empty());
    sup.kill(&id).await.unwrap();
}

#[tokio::test]
async fn broker_respond_unknown_is_not_found() {
    let (sup, _bus) = setup().await;
    let err = sup
        .approvals()
        .respond("ap_nope", ApprovalDecision::Allow, None)
        .unwrap_err();
    assert!(matches!(err, ApprovalError::NotFound));
    assert_eq!(err.rpc_code(), codes::APPROVAL_NOT_FOUND);
    assert_eq!(
        ApprovalError::AlreadyResolved.rpc_code(),
        codes::APPROVAL_RESOLVED
    );
}

#[tokio::test]
async fn broker_wait_policies() {
    let (sup, bus) = setup().await;
    let id = running_agent(&sup, &bus).await;
    let req = |tool: &str, input: Value| NewApproval {
        agent_id: id.clone(),
        tool_name: tool.into(),
        tool_input: input,
        file_path: None,
        origin: AgentOrigin::Terminal,
        task_id: None,
        provider: "claude-code".into(),
        model: None,
    };
    let b = sup.approvals();
    // NoWait: resolved at once, no decision.
    let out = b
        .request(
            req("Bash", json!({"command": "ls"})),
            WaitPolicy::NoWait,
            CancellationToken::new(),
        )
        .await;
    assert_eq!(
        out,
        ApprovalOutcome {
            decision: ApprovalDecision::None,
            by: ApprovalResolver::TimedOut,
            message: None
        }
    );
    // AtMost: times out with no decision.
    let t = std::time::Instant::now();
    let out = b
        .request(
            req("Edit", json!({"file_path": "/a/b.rs"})),
            WaitPolicy::AtMost(Duration::from_millis(100)),
            CancellationToken::new(),
        )
        .await;
    assert!(t.elapsed() >= Duration::from_millis(100));
    assert_eq!(out.by, ApprovalResolver::TimedOut);
    assert_eq!(out.decision, ApprovalDecision::None);
    let requested: Vec<Value> = events(&bus, &id)
        .await
        .into_iter()
        .filter(|e| e.kind == EventKind::ApprovalRequested)
        .map(|e| e.payload)
        .collect();
    assert_eq!(requested.len(), 2);
    assert_eq!(requested[0]["filePath"], Value::Null);
    assert_eq!(requested[1]["filePath"], json!("/a/b.rs"));
    assert_eq!(requested[1]["origin"], json!("terminal"));
    assert_eq!(resolved_events(&bus, &id).await.len(), 2);
    // resolve_external answers a waiting request.
    let waiter = {
        let sup = sup.clone();
        let r = req("Write", json!({"file_path": "/x"}));
        tokio::spawn(async move {
            sup.approvals()
                .request(r, WaitPolicy::UntilAnswered, CancellationToken::new())
                .await
        })
    };
    let ap = pending_id(&sup).await;
    b.resolve_external(&ap, ApprovalResolver::AnsweredInTerminal);
    let out = waiter.await.unwrap();
    assert_eq!(out.by, ApprovalResolver::AnsweredInTerminal);
    assert_eq!(out.decision, ApprovalDecision::None);
    assert!(matches!(
        b.respond(&ap, ApprovalDecision::Allow, None),
        Err(ApprovalError::AlreadyResolved)
    ));
    sup.kill(&id).await.unwrap();
}

#[tokio::test]
async fn approval_tool_input_is_redacted() {
    let (sup, bus) = setup().await;
    let id = running_agent(&sup, &bus).await;
    let waiter = {
        let sup = sup.clone();
        let r = NewApproval {
            agent_id: id.clone(),
            tool_name: "Bash".into(),
            tool_input: json!({"command": "curl -H 'x: sk-ant-api03-abcdefghijk'"}),
            file_path: None,
            origin: AgentOrigin::Helm,
            task_id: None,
            provider: "claude-code".into(),
            model: None,
        };
        tokio::spawn(async move {
            sup.approvals()
                .request(r, WaitPolicy::UntilAnswered, CancellationToken::new())
                .await
        })
    };
    let ap = pending_id(&sup).await;
    let pending = sup.approvals().pending();
    assert_eq!(
        pending[0].tool_input,
        json!({"command": "curl -H 'x: [REDACTED]'"})
    );
    sup.approvals()
        .respond(&ap, ApprovalDecision::Deny, None)
        .unwrap();
    waiter.await.unwrap();
    let evs = events(&bus, &id).await;
    let req = evs
        .iter()
        .find(|e| e.kind == EventKind::ApprovalRequested)
        .unwrap();
    assert_eq!(
        req.payload["toolInput"],
        json!({"command": "curl -H 'x: [REDACTED]'"})
    );
    sup.kill(&id).await.unwrap();
}

/// A one-shot agent (`finishAfterFirstResult`) is not "finishing" in the
/// sense of `agent.finish`: its permission requests still go to a human.
#[tokio::test]
async fn one_shot_agent_still_asks() {
    let (sup, bus) = setup().await;
    let id = sup
        .dispatch(DispatchParams {
            prompt: "hi".into(),
            provider: "fake".into(),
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
    for _ in 0..500 {
        if states(&events(&bus, &id).await).contains(&AgentState::Running) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let hook = spawn_hook(&sup, &id, ctx());
    let ap = pending_id(&sup).await;
    sup.approvals()
        .respond(&ap, ApprovalDecision::Allow, None)
        .unwrap();
    let output = finish_hook(hook).await.unwrap();
    assert_eq!(
        output["hookSpecificOutput"]["decision"]["behavior"],
        json!("allow")
    );
    sup.kill(&id).await.unwrap();
}
