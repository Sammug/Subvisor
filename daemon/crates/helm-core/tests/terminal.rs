//! Terminal sessions: developers' own `claude` sessions reporting through hooks
//! (`hook.report` without `helmAgentId`).

use std::sync::Arc;
use std::time::{Duration, Instant};

use helm_core::RequestCtx;
use helm_core::approvals::ApprovalError;
use helm_core::bus::EventBus;
use helm_core::hooks::handle_hook;
use helm_core::supervisor::{Supervisor, SupervisorConfig, reconcile};
use helm_protocol::payloads::{ApprovalResolvedPayload, StatePayload};
use helm_protocol::rpc::{HookReportParams, HookReportResult, Settings};
use helm_protocol::{
    AgentOrigin, AgentState, ApprovalDecision, ApprovalResolver, Event, EventKind,
};
use helm_store::{EventDraft, Store};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

const SID: &str = "0b9f6c1e-1d4f-4a51-9d3e-7f1b2c3d4e5f";
const AGENT: &str = "term_0b9f6c1e-1d4f-4a51-9d3e-7f1b2c3d4e5f";

async fn setup() -> (Arc<Supervisor>, Arc<EventBus>) {
    let store = Store::open_memory().await.unwrap();
    let bus = Arc::new(EventBus::new(store, 1024));
    (
        Supervisor::new(bus.clone(), vec![], SupervisorConfig::default()),
        bus,
    )
}

fn ctx() -> RequestCtx {
    RequestCtx {
        conn_closed: CancellationToken::new(),
        approvals_capable: false,
    }
}

/// A hook payload with the fields every event carries (ADR-0003 #8) plus `extra`.
fn payload(event: &str, extra: Value) -> Value {
    let mut p = json!({
        "session_id": SID,
        "transcript_path": "/home/dev/.claude/projects/x/s.jsonl",
        "cwd": "/home/dev/app",
        "permission_mode": "default",
        "hook_event_name": event,
    });
    for (k, v) in extra.as_object().unwrap() {
        p[k] = v.clone();
    }
    p
}

fn params(event: &str, extra: Value) -> HookReportParams {
    HookReportParams {
        event: event.into(),
        payload: payload(event, extra),
        helm_agent_id: None,
        claude_pid: Some(4242),
    }
}

async fn hook(sup: &Supervisor, event: &str, extra: Value) -> Option<Value> {
    tokio::time::timeout(
        Duration::from_secs(2),
        handle_hook(sup, params(event, extra), ctx()),
    )
    .await
    .expect("non-blocking hook must answer quickly")
    .output
}

fn write_input() -> Value {
    json!({"file_path": "/home/dev/app/a.txt", "content": "hi"})
}

/// A `PermissionRequest` for `Write` with [`write_input`], run as the server would.
fn spawn_permission(
    sup: &Arc<Supervisor>,
    ctx: RequestCtx,
) -> tokio::task::JoinHandle<HookReportResult> {
    let sup = sup.clone();
    let p = params(
        "PermissionRequest",
        json!({"tool_name": "Write", "tool_input": write_input(), "permission_suggestions": []}),
    );
    tokio::spawn(async move { handle_hook(&sup, p, ctx).await })
}

async fn pending_id(sup: &Supervisor) -> String {
    for _ in 0..500 {
        if let Some(a) = sup.approvals().pending().first() {
            return a.approval_id.clone();
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("no approval became pending");
}

async fn finish_hook(h: tokio::task::JoinHandle<HookReportResult>) -> Option<Value> {
    tokio::time::timeout(Duration::from_secs(5), h)
        .await
        .expect("hook never returned")
        .unwrap()
        .output
}

async fn events(bus: &EventBus, id: &str) -> Vec<Event> {
    bus.store().events_after(Some(id), 0, 1000).await.unwrap()
}

fn of_kind(evs: &[Event], kind: EventKind) -> Vec<Value> {
    evs.iter()
        .filter(|e| e.kind == kind)
        .map(|e| e.payload.clone())
        .collect()
}

fn states(evs: &[Event]) -> Vec<AgentState> {
    of_kind(evs, EventKind::State)
        .into_iter()
        .map(|p| serde_json::from_value::<StatePayload>(p).unwrap().state)
        .collect()
}

async fn resolved(bus: &EventBus) -> Vec<ApprovalResolvedPayload> {
    of_kind(&events(bus, AGENT).await, EventKind::ApprovalResolved)
        .into_iter()
        .map(|p| serde_json::from_value(p).unwrap())
        .collect()
}

/// An IDE-style client that can answer approvals, with this timeout.
async fn with_ide(sup: &Supervisor, timeout_secs: u32) -> impl Drop {
    sup.set_settings(Settings {
        terminal_approval_timeout_secs: timeout_secs,
        approvals_available: false,
    })
    .await
    .unwrap();
    sup.approvals_client_connected()
}

/// A running terminal session (registered, prompt submitted).
async fn running_session(sup: &Supervisor) {
    hook(sup, "UserPromptSubmit", json!({"prompt": "fix the build"})).await;
    assert_eq!(sup.state(AGENT), Some(AgentState::Running));
}

#[tokio::test]
async fn terminal_session_registers_on_first_hook() {
    let (sup, bus) = setup().await;
    // Any event registers an unknown session, not only SessionStart.
    assert_eq!(
        hook(
            &sup,
            "PreToolUse",
            json!({"tool_name": "Read", "tool_input": {"file_path": "/a"}, "tool_use_id": "tu_1"}),
        )
        .await,
        None
    );
    let list = sup.list();
    assert_eq!(list.len(), 1);
    let a = &list[0];
    assert_eq!(a.agent_id, AGENT);
    assert_eq!(a.origin, AgentOrigin::Terminal);
    assert_eq!(a.cwd, "/home/dev/app");
    assert_eq!(a.session_id.as_deref(), Some(SID));
    assert!(a.has_pid);
    assert_eq!(a.repo_root, None);

    let evs = events(&bus, AGENT).await;
    assert!(evs.iter().all(|e| e.provider == "claude-code"), "{evs:?}");
    assert!(evs.iter().all(|e| e.task_id.is_none()), "{evs:?}");
    assert_eq!(states(&evs)[0], AgentState::Created);
    let started = of_kind(&evs, EventKind::SessionStarted);
    assert_eq!(started.len(), 1);
    assert_eq!(started[0]["origin"], "terminal");
    assert_eq!(started[0]["pid"], 4242);
    assert_eq!(
        started[0]["transcriptPath"],
        "/home/dev/.claude/projects/x/s.jsonl"
    );
    assert_eq!(started[0]["cwd"], "/home/dev/app");
    assert_eq!(started[0]["sessionId"], SID);

    // Later events of the same session do not register it again.
    hook(&sup, "Stop", json!({"stop_hook_active": false})).await;
    let evs = events(&bus, AGENT).await;
    assert_eq!(of_kind(&evs, EventKind::SessionStarted).len(), 1);
    assert_eq!(sup.list().len(), 1);

    // A payload without a session id is ignored.
    let p = HookReportParams {
        event: "Stop".into(),
        payload: json!({"hook_event_name": "Stop"}),
        helm_agent_id: None,
        claude_pid: None,
    };
    assert_eq!(handle_hook(&sup, p, ctx()).await.output, None);
    assert_eq!(sup.list().len(), 1);
}

#[tokio::test]
async fn terminal_session_start_records_model() {
    let (sup, bus) = setup().await;
    hook(
        &sup,
        "SessionStart",
        json!({"source": "startup", "model": "claude-opus-5-5"}),
    )
    .await;
    hook(&sup, "UserPromptSubmit", json!({"prompt": "hi"})).await;
    let evs = events(&bus, AGENT).await;
    assert_eq!(
        of_kind(&evs, EventKind::SessionStarted)[0]["model"],
        "claude-opus-5-5"
    );
    assert!(
        evs.iter()
            .all(|e| e.model.as_deref() == Some("claude-opus-5-5")),
        "{evs:?}"
    );
}

#[tokio::test]
async fn terminal_events_mapped() {
    let (sup, bus) = setup().await;
    let long_prompt = "p".repeat(200);
    let input = json!({"command": "cargo build"});

    // UserPromptSubmit: message.user, Created -> Running, title from the prompt.
    hook(&sup, "UserPromptSubmit", json!({"prompt": long_prompt})).await;
    let evs = events(&bus, AGENT).await;
    assert_eq!(
        of_kind(&evs, EventKind::MessageUser),
        vec![json!({"text": long_prompt})]
    );
    assert_eq!(states(&evs), vec![AgentState::Created, AgentState::Running]);
    assert_eq!(sup.list()[0].title, "p".repeat(80));
    // Only the first prompt names the session.
    hook(&sup, "UserPromptSubmit", json!({"prompt": "second"})).await;
    assert_eq!(sup.list()[0].title, "p".repeat(80));

    // PreToolUse: tool_call.requested.
    hook(
        &sup,
        "PreToolUse",
        json!({"tool_name": "Bash", "tool_input": input, "tool_use_id": "tu_1"}),
    )
    .await;
    let evs = events(&bus, AGENT).await;
    assert_eq!(
        of_kind(&evs, EventKind::ToolCallRequested),
        vec![json!({"callId": "tu_1", "tool": "Bash", "args": input, "risk": "high"})]
    );

    // PostToolUse: tool_call.completed, output truncated to 2048 chars.
    let long_out = "o".repeat(3000);
    hook(
        &sup,
        "PostToolUse",
        json!({"tool_name": "Bash", "tool_input": input, "tool_use_id": "tu_1",
               "tool_response": long_out, "duration_ms": 12}),
    )
    .await;
    let evs = events(&bus, AGENT).await;
    let done = of_kind(&evs, EventKind::ToolCallCompleted);
    assert_eq!(done.len(), 1);
    assert_eq!(done[0]["callId"], "tu_1");
    assert_eq!(done[0]["tool"], "Bash");
    assert_eq!(done[0]["ok"], true);
    let out = done[0]["output"].as_str().unwrap();
    assert_eq!(out.chars().count(), 2049);
    assert!(out.ends_with('…'));
    // A structured response is recorded as JSON text.
    hook(
        &sup,
        "PostToolUse",
        json!({"tool_name": "Read", "tool_input": {"file_path": "/a"}, "tool_use_id": "tu_2",
               "tool_response": {"type": "text", "file": {"content": "x"}}}),
    )
    .await;
    let evs = events(&bus, AGENT).await;
    let done = of_kind(&evs, EventKind::ToolCallCompleted);
    let parsed: Value = serde_json::from_str(done[1]["output"].as_str().unwrap()).unwrap();
    assert_eq!(parsed, json!({"type": "text", "file": {"content": "x"}}));

    // PermissionDenied: tool_call.denied.
    hook(
        &sup,
        "PermissionDenied",
        json!({"tool_name": "Bash", "tool_input": {"command": "rm -rf /"}, "tool_use_id": "tu_3"}),
    )
    .await;
    let evs = events(&bus, AGENT).await;
    assert_eq!(
        of_kind(&evs, EventKind::ToolCallDenied),
        vec![
            json!({"callId": "tu_3", "tool": "Bash", "args": {"command": "rm -rf /"}, "risk": "high"})
        ]
    );

    // Stop: turn.completed, then Running -> Idle.
    hook(&sup, "Stop", json!({"stop_hook_active": false})).await;
    let evs = events(&bus, AGENT).await;
    assert_eq!(
        of_kind(&evs, EventKind::TurnCompleted),
        vec![json!({"ok": true, "subtype": "stop"})]
    );
    assert_eq!(evs.last().unwrap().kind, EventKind::State);
    assert_eq!(sup.state(AGENT), Some(AgentState::Idle));

    // The next prompt resumes it: Idle -> Running.
    hook(&sup, "UserPromptSubmit", json!({"prompt": "again"})).await;
    assert_eq!(sup.state(AGENT), Some(AgentState::Running));
    hook(&sup, "Stop", json!({"stop_hook_active": false})).await;

    // SessionEnd: session.ended, then -> Ended.
    hook(&sup, "SessionEnd", json!({"reason": "prompt_input_exit"})).await;
    let evs = events(&bus, AGENT).await;
    assert_eq!(
        of_kind(&evs, EventKind::SessionEnded),
        vec![json!({"reason": "prompt_input_exit"})]
    );
    assert_eq!(evs.last().unwrap().kind, EventKind::State);
    assert_eq!(sup.state(AGENT), Some(AgentState::Ended));
    assert_eq!(
        states(&evs),
        vec![
            AgentState::Created,
            AgentState::Running,
            AgentState::Idle,
            AgentState::Running,
            AgentState::Idle,
            AgentState::Ended,
        ]
    );
}

#[tokio::test]
async fn terminal_session_can_end_before_any_prompt() {
    let (sup, bus) = setup().await;
    hook(&sup, "SessionStart", json!({"source": "startup"})).await;
    hook(&sup, "SessionEnd", json!({"reason": "prompt_input_exit"})).await;
    assert_eq!(sup.state(AGENT), Some(AgentState::Ended));
    assert_eq!(
        states(&events(&bus, AGENT).await),
        vec![AgentState::Created, AgentState::Ended]
    );
}

#[tokio::test]
async fn terminal_hook_payload_is_redacted() {
    let (sup, bus) = setup().await;
    hook(
        &sup,
        "UserPromptSubmit",
        json!({"prompt": "use key sk-ant-api03-abcdefghijk please"}),
    )
    .await;
    let evs = events(&bus, AGENT).await;
    let text = of_kind(&evs, EventKind::MessageUser)[0]["text"].clone();
    assert_eq!(text, "use key [REDACTED] please");
    assert!(!sup.list()[0].title.contains("sk-ant"));
}

#[tokio::test]
async fn terminal_approval_no_ide_returns_immediately() {
    let (sup, bus) = setup().await;
    running_session(&sup).await;
    let t = Instant::now();
    let out = finish_hook(spawn_permission(&sup, ctx())).await;
    assert!(
        t.elapsed() < Duration::from_millis(100),
        "{:?}",
        t.elapsed()
    );
    assert_eq!(out, None);
    // Still recorded: requested, then resolved without a decision.
    let evs = events(&bus, AGENT).await;
    let req = of_kind(&evs, EventKind::ApprovalRequested);
    assert_eq!(req.len(), 1);
    assert_eq!(req[0]["origin"], "terminal");
    assert_eq!(req[0]["filePath"], "/home/dev/app/a.txt");
    let r = resolved(&bus).await;
    assert_eq!(r.len(), 1);
    assert_eq!(r[0].decision, ApprovalDecision::None);
    assert_eq!(r[0].by, ApprovalResolver::TimedOut);
    assert_eq!(sup.state(AGENT), Some(AgentState::Running));
}

#[tokio::test]
async fn terminal_approval_timeout_zero_does_not_wait() {
    let (sup, bus) = setup().await;
    let _ide = with_ide(&sup, 0).await;
    running_session(&sup).await;
    let t = Instant::now();
    assert_eq!(finish_hook(spawn_permission(&sup, ctx())).await, None);
    assert!(
        t.elapsed() < Duration::from_millis(100),
        "{:?}",
        t.elapsed()
    );
    assert_eq!(resolved(&bus).await[0].by, ApprovalResolver::TimedOut);
}

#[tokio::test]
async fn terminal_approval_ide_allow() {
    let (sup, bus) = setup().await;
    let _ide = with_ide(&sup, 30).await;
    assert_eq!(sup.approvals_capable_clients(), 1);
    running_session(&sup).await;
    let h = spawn_permission(&sup, ctx());
    let ap = pending_id(&sup).await;
    assert_eq!(sup.state(AGENT), Some(AgentState::AwaitingApproval));
    let pending = sup.approvals().pending();
    assert_eq!(pending[0].origin, AgentOrigin::Terminal);
    assert_eq!(pending[0].agent_id, AGENT);
    sup.approvals()
        .respond(&ap, ApprovalDecision::Allow, None)
        .unwrap();
    assert_eq!(
        finish_hook(h).await,
        Some(
            json!({"hookSpecificOutput": {"hookEventName": "PermissionRequest",
                                            "decision": {"behavior": "allow"}}})
        )
    );
    let r = resolved(&bus).await;
    assert_eq!(r.len(), 1);
    assert_eq!(r[0].by, ApprovalResolver::Client);
    assert_eq!(sup.state(AGENT), Some(AgentState::Running));
    // Approval events carry the session's stamps.
    let evs = events(&bus, AGENT).await;
    let req = evs
        .iter()
        .find(|e| e.kind == EventKind::ApprovalRequested)
        .unwrap();
    assert_eq!(req.provider, "claude-code");
    assert_eq!(req.task_id, None);
}

#[tokio::test]
async fn terminal_approval_ide_deny_carries_message() {
    let (sup, _bus) = setup().await;
    let _ide = with_ide(&sup, 30).await;
    running_session(&sup).await;
    let h = spawn_permission(&sup, ctx());
    let ap = pending_id(&sup).await;
    sup.approvals()
        .respond(&ap, ApprovalDecision::Deny, Some("not that file".into()))
        .unwrap();
    let out = finish_hook(h).await.unwrap();
    assert_eq!(
        out["hookSpecificOutput"]["decision"],
        json!({"behavior": "deny", "message": "not that file"})
    );
}

#[tokio::test]
async fn terminal_approval_times_out() {
    let (sup, bus) = setup().await;
    let _ide = with_ide(&sup, 1).await;
    running_session(&sup).await;
    let t = Instant::now();
    let out = finish_hook(spawn_permission(&sup, ctx())).await;
    let took = t.elapsed();
    assert!(
        took >= Duration::from_secs(1) && took < Duration::from_millis(1800),
        "{took:?}"
    );
    assert_eq!(out, None);
    let r = resolved(&bus).await;
    assert_eq!(r.len(), 1);
    assert_eq!(r[0].decision, ApprovalDecision::None);
    assert_eq!(r[0].by, ApprovalResolver::TimedOut);
    assert_eq!(sup.state(AGENT), Some(AgentState::Running));
}

#[tokio::test]
async fn terminal_answer_resolves_card() {
    let (sup, bus) = setup().await;
    let _ide = with_ide(&sup, 30).await;
    running_session(&sup).await;
    hook(
        &sup,
        "PreToolUse",
        json!({"tool_name": "Write", "tool_input": write_input(), "tool_use_id": "tu_w"}),
    )
    .await;
    let h = spawn_permission(&sup, ctx());
    let ap = pending_id(&sup).await;
    // The developer answered "yes" in the terminal: the tool ran.
    hook(
        &sup,
        "PostToolUse",
        json!({"tool_name": "Write", "tool_input": write_input(), "tool_use_id": "tu_w",
               "tool_response": "ok"}),
    )
    .await;
    let t = Instant::now();
    assert_eq!(finish_hook(h).await, None);
    assert!(t.elapsed() < Duration::from_secs(1));
    let r = resolved(&bus).await;
    assert_eq!(r.len(), 1);
    assert_eq!(r[0].decision, ApprovalDecision::None);
    assert_eq!(r[0].by, ApprovalResolver::AnsweredInTerminal);
    // A late IDE answer loses.
    assert!(matches!(
        sup.approvals().respond(&ap, ApprovalDecision::Allow, None),
        Err(ApprovalError::AlreadyResolved)
    ));
    assert!(sup.approvals().pending().is_empty());
}

#[tokio::test]
async fn terminal_denial_resolves_card() {
    let (sup, bus) = setup().await;
    let _ide = with_ide(&sup, 30).await;
    running_session(&sup).await;
    // No PreToolUse seen: correlated by tool name and input.
    let h = spawn_permission(&sup, ctx());
    pending_id(&sup).await;
    hook(
        &sup,
        "PermissionDenied",
        json!({"tool_name": "Write", "tool_input": write_input(), "tool_use_id": "tu_x"}),
    )
    .await;
    assert_eq!(finish_hook(h).await, None);
    assert_eq!(
        resolved(&bus).await[0].by,
        ApprovalResolver::AnsweredInTerminal
    );
}

#[tokio::test]
async fn terminal_answer_correlates_by_tool_use_id() {
    let (sup, bus) = setup().await;
    let _ide = with_ide(&sup, 30).await;
    running_session(&sup).await;
    hook(
        &sup,
        "PreToolUse",
        json!({"tool_name": "Write", "tool_input": write_input(), "tool_use_id": "tu_w"}),
    )
    .await;
    let h = spawn_permission(&sup, ctx());
    let ap = pending_id(&sup).await;
    // Same name and input but another call: not this approval's answer.
    hook(
        &sup,
        "PostToolUse",
        json!({"tool_name": "Write", "tool_input": write_input(), "tool_use_id": "tu_other",
               "tool_response": "ok"}),
    )
    .await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(sup.approvals().pending().len(), 1);
    // The recorded tool_use_id matches even if the input was rewritten.
    hook(
        &sup,
        "PostToolUse",
        json!({"tool_name": "Write", "tool_input": {"file_path": "/elsewhere"},
               "tool_use_id": "tu_w", "tool_response": "ok"}),
    )
    .await;
    assert_eq!(finish_hook(h).await, None);
    assert_eq!(
        resolved(&bus).await[0].by,
        ApprovalResolver::AnsweredInTerminal
    );
    assert!(matches!(
        sup.approvals().respond(&ap, ApprovalDecision::Allow, None),
        Err(ApprovalError::AlreadyResolved)
    ));
}

#[tokio::test]
async fn terminal_stop_resolves_card() {
    let (sup, bus) = setup().await;
    let _ide = with_ide(&sup, 30).await;
    running_session(&sup).await;
    let h = spawn_permission(&sup, ctx());
    pending_id(&sup).await;
    hook(&sup, "Stop", json!({"stop_hook_active": false})).await;
    assert_eq!(finish_hook(h).await, None);
    let r = resolved(&bus).await;
    assert_eq!(r.len(), 1);
    assert_eq!(r[0].by, ApprovalResolver::AnsweredInTerminal);
}

/// Parallel tool calls and subagents report `PreToolUse` under the same
/// session id: another call's `PreToolUse` does not close the card.
#[tokio::test]
async fn other_pre_tool_use_does_not_resolve_card() {
    let (sup, bus) = setup().await;
    let _ide = with_ide(&sup, 30).await;
    running_session(&sup).await;
    hook(
        &sup,
        "PreToolUse",
        json!({"tool_name": "Write", "tool_input": write_input(), "tool_use_id": "tu_w"}),
    )
    .await;
    let h = spawn_permission(&sup, ctx());
    let ap = pending_id(&sup).await;
    hook(
        &sup,
        "PreToolUse",
        json!({"tool_name": "Bash", "tool_input": {"command": "ls"}, "tool_use_id": "tu_n"}),
    )
    .await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(sup.approvals().pending().len(), 1);
    assert!(resolved(&bus).await.is_empty());
    // The card still answers normally, and still correlates with its own call.
    sup.approvals()
        .respond(&ap, ApprovalDecision::Allow, None)
        .unwrap();
    assert!(finish_hook(h).await.is_some());
    assert_eq!(resolved(&bus).await[0].by, ApprovalResolver::Client);
}

#[tokio::test]
async fn session_end_resolves_card_as_agent_stopped() {
    let (sup, bus) = setup().await;
    let _ide = with_ide(&sup, 30).await;
    running_session(&sup).await;
    let h = spawn_permission(&sup, ctx());
    let ap = pending_id(&sup).await;
    hook(&sup, "SessionEnd", json!({"reason": "other"})).await;
    assert_eq!(finish_hook(h).await, None);
    let r = resolved(&bus).await;
    assert_eq!(r.len(), 1);
    assert_eq!(r[0].decision, ApprovalDecision::None);
    assert_eq!(r[0].by, ApprovalResolver::AgentStopped);
    assert!(matches!(
        sup.approvals().respond(&ap, ApprovalDecision::Allow, None),
        Err(ApprovalError::AlreadyResolved)
    ));
    assert_eq!(sup.state(AGENT), Some(AgentState::Ended));
}

/// The session's `claude` died without `SessionEnd` and was resumed in a new
/// process: the latest reported pid (the hook's direct parent) and cwd win.
#[tokio::test]
async fn latest_pid_and_cwd_win() {
    let (sup, _bus) = setup().await;
    running_session(&sup).await;
    assert!(sup.list()[0].has_pid);
    let mut p = params("PreToolUse", json!({"tool_name": "Read", "tool_input": {}}));
    p.claude_pid = Some(5151);
    p.payload["cwd"] = json!("/home/dev/other");
    handle_hook(&sup, p, ctx()).await;
    assert_eq!(sup.terminal_pid(AGENT), Some(5151));
    assert_eq!(sup.list()[0].cwd, "/home/dev/other");
    // A hook that could not identify its `claude` parent clears the pid
    // rather than leaving a possibly stale one.
    let mut p = params("Stop", json!({"stop_hook_active": false}));
    p.claude_pid = None;
    handle_hook(&sup, p, ctx()).await;
    assert_eq!(sup.terminal_pid(AGENT), None);
    assert!(!sup.list()[0].has_pid);
}

#[tokio::test]
async fn stop_while_awaiting_ends_idle() {
    let (sup, bus) = setup().await;
    let _ide = with_ide(&sup, 30).await;
    running_session(&sup).await;
    let h = spawn_permission(&sup, ctx());
    pending_id(&sup).await;
    hook(&sup, "Stop", json!({"stop_hook_active": false})).await;
    finish_hook(h).await;
    assert_eq!(sup.state(AGENT), Some(AgentState::Idle));
    assert_eq!(
        states(&events(&bus, AGENT).await),
        vec![
            AgentState::Created,
            AgentState::Running,
            AgentState::AwaitingApproval,
            AgentState::Idle
        ]
    );
}

#[tokio::test]
async fn hook_disconnect_resolves_card() {
    let (sup, bus) = setup().await;
    let _ide = with_ide(&sup, 30).await;
    running_session(&sup).await;
    let c = ctx();
    let h = spawn_permission(&sup, c.clone());
    let ap = pending_id(&sup).await;
    c.conn_closed.cancel();
    assert_eq!(finish_hook(h).await, None);
    let r = resolved(&bus).await;
    assert_eq!(r.len(), 1);
    assert_eq!(r[0].decision, ApprovalDecision::None);
    assert_eq!(r[0].by, ApprovalResolver::HookDisconnected);
    assert!(matches!(
        sup.approvals().respond(&ap, ApprovalDecision::Allow, None),
        Err(ApprovalError::AlreadyResolved)
    ));
    assert_eq!(sup.state(AGENT), Some(AgentState::Running));
}

#[tokio::test]
async fn hook_dropped_mid_wait_still_records_both_events() {
    let (sup, bus) = setup().await;
    let _ide = with_ide(&sup, 30).await;
    running_session(&sup).await;
    let h = spawn_permission(&sup, ctx());
    pending_id(&sup).await;
    // The server aborts a handler whose connection is gone.
    h.abort();
    for _ in 0..200 {
        if !resolved(&bus).await.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let evs = events(&bus, AGENT).await;
    assert_eq!(of_kind(&evs, EventKind::ApprovalRequested).len(), 1);
    let r = resolved(&bus).await;
    assert_eq!(r.len(), 1);
    assert_eq!(r[0].by, ApprovalResolver::HookDisconnected);
}

#[tokio::test]
async fn approvals_capable_clients_counted() {
    let (sup, _bus) = setup().await;
    assert_eq!(sup.approvals_capable_clients(), 0);
    let a = sup.approvals_client_connected();
    let b = sup.approvals_client_connected();
    assert_eq!(sup.approvals_capable_clients(), 2);
    drop(a);
    assert_eq!(sup.approvals_capable_clients(), 1);
    drop(b);
    assert_eq!(sup.approvals_capable_clients(), 0);
}

#[tokio::test]
async fn settings_roundtrip_and_cap() {
    let (sup, _bus) = setup().await;
    let s = sup.settings().await.unwrap();
    assert_eq!(s.terminal_approval_timeout_secs, 30);
    assert!(!s.approvals_available);

    let set = |secs| Settings {
        terminal_approval_timeout_secs: secs,
        // Read-only; ignored.
        approvals_available: true,
    };
    let s = sup.set_settings(set(5000)).await.unwrap();
    assert_eq!(s.terminal_approval_timeout_secs, 3600);
    assert!(!s.approvals_available);
    assert_eq!(
        sup.settings().await.unwrap().terminal_approval_timeout_secs,
        3600
    );
    let s = sup.set_settings(set(0)).await.unwrap();
    assert_eq!(s.terminal_approval_timeout_secs, 0);
    assert_eq!(
        sup.settings().await.unwrap().terminal_approval_timeout_secs,
        0
    );

    // `approvalsAvailable` follows the plugin dir.
    let store = Store::open_memory().await.unwrap();
    let bus = Arc::new(EventBus::new(store, 16));
    let sup = Supervisor::new(
        bus,
        vec![],
        SupervisorConfig {
            plugin_dir: Some(std::env::temp_dir()),
            ..SupervisorConfig::default()
        },
    );
    assert!(sup.settings().await.unwrap().approvals_available);
}

#[tokio::test]
async fn reconcile_marks_terminal_ended() {
    let store = Store::open_memory().await.unwrap();
    // A previous daemon run: a terminal session and a Helm-run agent, both live.
    {
        let bus = Arc::new(EventBus::new(store.clone(), 16));
        let sup = Supervisor::new(bus.clone(), vec![], SupervisorConfig::default());
        hook(&sup, "UserPromptSubmit", json!({"prompt": "hi"})).await;
        bus.publish(EventDraft {
            agent_id: "ag_old".into(),
            task_id: Some("tk_old".into()),
            provider: "claude-code".into(),
            model: None,
            kind: EventKind::State,
            payload: json!({"state": "running"}),
            usage: None,
        })
        .await
        .unwrap();
    }

    // helmd starts again.
    let bus = Arc::new(EventBus::open(store.clone(), 16).await.unwrap());
    reconcile(&bus).await.unwrap();
    let last_state = |evs: &[Event]| {
        evs.iter()
            .rev()
            .find(|e| e.kind == EventKind::State)
            .unwrap()
            .payload
            .clone()
    };
    let term = events(&bus, AGENT).await;
    assert_eq!(
        last_state(&term),
        json!({"state": "ended", "reason": "daemon restarted"})
    );
    let old = events(&bus, "ag_old").await;
    assert_eq!(
        last_state(&old),
        json!({"state": "failed", "reason": "daemon restarted"})
    );
    // Nothing left to reconcile.
    assert!(
        store
            .agents_without_terminal_state()
            .await
            .unwrap()
            .is_empty()
    );

    // A later hook for that session re-registers it under the same id.
    let before = term.len();
    let sup = Supervisor::new(bus.clone(), vec![], SupervisorConfig::default());
    hook(&sup, "UserPromptSubmit", json!({"prompt": "back"})).await;
    assert_eq!(sup.state(AGENT), Some(AgentState::Running));
    let term = events(&bus, AGENT).await;
    assert!(term.len() > before);
    let seqs: Vec<u64> = term.iter().map(|e| e.seq).collect();
    assert!(seqs.windows(2).all(|w| w[0] < w[1]));
    assert_eq!(of_kind(&term, EventKind::SessionStarted).len(), 2);
}

#[tokio::test]
async fn terminal_tool_activity_after_registration_is_running() {
    // helmd started mid-turn: the first event seen is a tool call.
    let (sup, _bus) = setup().await;
    hook(
        &sup,
        "PreToolUse",
        json!({"tool_name": "Bash", "tool_input": {"command": "ls"}, "tool_use_id": "tu_1"}),
    )
    .await;
    assert_eq!(sup.state(AGENT), Some(AgentState::Running));
}

#[tokio::test]
async fn shutdown_leaves_terminal_sessions_alone() {
    let (sup, bus) = setup().await;
    running_session(&sup).await;
    sup.shutdown().await;
    assert_eq!(sup.state(AGENT), Some(AgentState::Running));
    assert_eq!(
        states(&events(&bus, AGENT).await),
        vec![AgentState::Created, AgentState::Running]
    );
}
