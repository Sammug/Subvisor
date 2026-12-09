//! Terminal sessions: developers' own `claude` sessions reporting through hooks
//! (`hook.report` without `subvisorAgentId`).

use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use subvisor_core::RequestCtx;
use subvisor_core::approvals::ApprovalError;
use subvisor_core::bus::EventBus;
use subvisor_core::hooks::handle_hook;
use subvisor_core::supervisor::{Supervisor, SupervisorConfig, SupervisorError, reconcile};
use subvisor_core::terminal;
use subvisor_protocol::HOOKS_TEMPLATE_VERSION;
use subvisor_protocol::payloads::{ApprovalResolvedPayload, StatePayload};
use subvisor_protocol::rpc::{
    DispatchParams, HookReportParams, HookReportResult, InjectDelivery, Settings, codes,
};
use subvisor_protocol::{
    AgentOrigin, AgentState, ApprovalDecision, ApprovalResolver, Event, EventKind,
};
use subvisor_store::{EventDraft, Store};
use tokio_util::sync::CancellationToken;

const SID: &str = "0b9f6c1e-1d4f-4a51-9d3e-7f1b2c3d4e5f";
const AGENT: &str = "term_0b9f6c1e-1d4f-4a51-9d3e-7f1b2c3d4e5f";

async fn setup() -> (Arc<Supervisor>, Arc<EventBus>) {
    setup_with(SupervisorConfig::default()).await
}

async fn setup_with(config: SupervisorConfig) -> (Arc<Supervisor>, Arc<EventBus>) {
    let store = Store::open_memory().await.unwrap();
    let bus = Arc::new(EventBus::new(store, 1024));
    (Supervisor::new(bus.clone(), vec![], config), bus)
}

/// A short End session grace, for tests that wait it out.
fn short_grace() -> SupervisorConfig {
    SupervisorConfig {
        end_session_grace: Duration::from_secs(1),
        ..SupervisorConfig::default()
    }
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
        subvisor_agent_id: None,
        claude_pid: Some(4242),
        hooks_template: Some(HOOKS_TEMPLATE_VERSION),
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
        subvisor_agent_id: None,
        claude_pid: None,
        hooks_template: Some(HOOKS_TEMPLATE_VERSION),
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
    // A previous daemon run: a terminal session and a Subvisor-run agent, both live.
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

    // The daemon starts again.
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
    // The daemon started mid-turn: the first event seen is a tool call.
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

// ---- Task 7: queued messages, soft stop, End session, Take over ----

const PREAMBLE: &str = "Message from the developer via Subvisor:\n";

fn soft_stop_output() -> Value {
    json!({"hookSpecificOutput": {
        "hookEventName": "PreToolUse",
        "permissionDecision": "deny",
        "permissionDecisionReason": "The developer stopped this task from Subvisor. Do not call any more tools; end your turn now with a one-line summary.",
    }})
}

/// [`hook`] with this `claudePid` and (if given) `cwd`.
async fn hook_as(
    sup: &Supervisor,
    event: &str,
    extra: Value,
    pid: Option<u32>,
    cwd: Option<&std::path::Path>,
) -> Option<Value> {
    let mut p = params(event, extra);
    p.claude_pid = pid;
    if let Some(cwd) = cwd {
        p.payload["cwd"] = json!(cwd.display().to_string());
    }
    tokio::time::timeout(Duration::from_secs(2), handle_hook(sup, p, ctx()))
        .await
        .expect("non-blocking hook must answer quickly")
        .output
}

fn stop(active: bool) -> Value {
    json!({"stop_hook_active": active, "last_assistant_message": "done"})
}

fn bash_call(id: &str) -> Value {
    json!({"tool_name": "Bash", "tool_input": {"command": "ls"}, "tool_use_id": id})
}

#[tokio::test]
async fn inject_terminal_is_queued_and_delivered_on_stop() {
    let (sup, bus) = setup().await;
    running_session(&sup).await;
    assert_eq!(
        sup.inject(AGENT, "first").await.unwrap(),
        InjectDelivery::Queued
    );
    assert_eq!(
        sup.inject(AGENT, "second\nline").await.unwrap(),
        InjectDelivery::Queued
    );
    assert_eq!(sup.list()[0].queued_messages, 2);
    // Nothing is emitted until the messages are delivered.
    let evs = events(&bus, AGENT).await;
    assert!(of_kind(&evs, EventKind::MessageInjected).is_empty());
    assert_eq!(of_kind(&evs, EventKind::MessageUser).len(), 1);

    let out = hook(&sup, "Stop", stop(false)).await;
    assert_eq!(
        out,
        Some(json!({"decision": "block", "reason": format!("{PREAMBLE}first\n\nsecond\nline")}))
    );
    let evs = events(&bus, AGENT).await;
    assert_eq!(
        of_kind(&evs, EventKind::MessageInjected),
        vec![json!({"text": "first"}), json!({"text": "second\nline"})]
    );
    assert_eq!(sup.list()[0].queued_messages, 0);
    // Claude Code continues the turn with the messages.
    assert_eq!(sup.state(AGENT), Some(AgentState::Running));
    assert!(of_kind(&evs, EventKind::TurnCompleted).is_empty());
}

#[tokio::test]
async fn stop_hook_blocks_once_per_queue() {
    let (sup, bus) = setup().await;
    running_session(&sup).await;
    sup.inject(AGENT, "do more").await.unwrap();
    assert!(hook(&sup, "Stop", stop(false)).await.is_some());
    // The chained Stop of the continued turn: nothing queued, no decision.
    assert_eq!(hook(&sup, "Stop", stop(true)).await, None);
    assert_eq!(sup.state(AGENT), Some(AgentState::Idle));
    assert_eq!(hook(&sup, "Stop", stop(true)).await, None);

    // A message queued during a continued turn is a new queue: one block for it.
    hook(&sup, "UserPromptSubmit", json!({"prompt": "next"})).await;
    assert!(hook(&sup, "Stop", stop(false)).await.is_none());
    sup.inject(AGENT, "and this").await.unwrap();
    assert_eq!(
        hook(&sup, "Stop", stop(true)).await,
        Some(json!({"decision": "block", "reason": format!("{PREAMBLE}and this")}))
    );
    assert_eq!(hook(&sup, "Stop", stop(true)).await, None);
    let evs = events(&bus, AGENT).await;
    assert_eq!(of_kind(&evs, EventKind::MessageInjected).len(), 2);
}

#[tokio::test]
async fn soft_stop_denies_next_pre_tool_use() {
    let (sup, bus) = setup().await;
    running_session(&sup).await;
    assert_eq!(sup.stop(AGENT).await.unwrap(), AgentState::Running);
    assert_eq!(
        hook(&sup, "PreToolUse", bash_call("tu_1")).await,
        Some(soft_stop_output())
    );
    // Every call until the turn ends is denied (parallel calls, retries).
    assert_eq!(
        hook(&sup, "PreToolUse", bash_call("tu_2")).await,
        Some(soft_stop_output())
    );
    let evs = events(&bus, AGENT).await;
    assert_eq!(of_kind(&evs, EventKind::ToolCallDenied).len(), 2);

    assert_eq!(hook(&sup, "Stop", stop(false)).await, None);
    assert_eq!(sup.state(AGENT), Some(AgentState::Idle));
    // The flag cleared with the turn.
    hook(&sup, "UserPromptSubmit", json!({"prompt": "go on"})).await;
    assert_eq!(hook(&sup, "PreToolUse", bash_call("tu_3")).await, None);

    // Nothing to stop in an idle session.
    hook(&sup, "Stop", stop(false)).await;
    let err = sup.stop(AGENT).await.unwrap_err();
    assert_eq!(err.rpc_code(), codes::AGENT_NOT_RUNNING);
    assert_eq!(
        hook(&sup, "UserPromptSubmit", json!({"prompt": "x"})).await,
        None
    );
    assert_eq!(hook(&sup, "PreToolUse", bash_call("tu_4")).await, None);
}

/// A turn that ended without `Stop` (e.g. interrupted): the developer's next
/// prompt starts a new turn, which the old soft stop must not deny.
#[tokio::test]
async fn soft_stop_cleared_by_next_prompt() {
    let (sup, _bus) = setup().await;
    running_session(&sup).await;
    assert_eq!(sup.stop(AGENT).await.unwrap(), AgentState::Running);
    hook(
        &sup,
        "UserPromptSubmit",
        json!({"prompt": "something else"}),
    )
    .await;
    assert_eq!(hook(&sup, "PreToolUse", bash_call("tu_1")).await, None);
}

/// Kill and finish are for Subvisor-run agents; End session is for terminal ones.
#[tokio::test]
async fn control_is_checked_against_origin() {
    let store = Store::open_memory().await.unwrap();
    let bus = Arc::new(EventBus::new(store, 1024));
    let fake: Arc<dyn subvisor_adapters::Adapter> =
        Arc::new(subvisor_adapters::fake::FakeAdapter {
            interval: Duration::from_millis(10),
            ticks: None,
        });
    let sup = Supervisor::new(bus.clone(), vec![fake], SupervisorConfig::default());
    running_session(&sup).await;
    let code = |r: Result<AgentState, SupervisorError>| r.unwrap_err().rpc_code();
    assert_eq!(code(sup.kill(AGENT).await), codes::NOT_SUPPORTED_FOR_ORIGIN);
    assert_eq!(
        code(sup.finish(AGENT).await),
        codes::NOT_SUPPORTED_FOR_ORIGIN
    );
    assert_eq!(sup.state(AGENT), Some(AgentState::Running));

    let subvisor = sup
        .dispatch(DispatchParams {
            prompt: "p".into(),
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
    assert_eq!(
        code(sup.end_session(&subvisor).await),
        codes::NOT_SUPPORTED_FOR_ORIGIN
    );
    assert_eq!(
        sup.take_over(&subvisor, None).await.unwrap_err().rpc_code(),
        codes::NOT_SUPPORTED_FOR_ORIGIN
    );
    assert_eq!(code(sup.end_session("nope").await), codes::AGENT_NOT_FOUND);
    sup.kill(&subvisor).await.unwrap();
}

/// `<dir>/claude`: `sleep` under the name `claude`. A symlink rather than a
/// copy: macOS kills a copied `/bin/sleep` (a platform binary) when it is
/// exec'd from a shell. Run through the link, `ps -o comm=` reports `claude`
/// on macOS and Linux alike.
#[cfg(unix)]
fn claude_named_sleep(dir: &std::path::Path) -> std::path::PathBuf {
    let src = ["/bin/sleep", "/usr/bin/sleep"]
        .into_iter()
        .map(std::path::Path::new)
        .find(|p| p.exists())
        .expect("no sleep binary");
    std::fs::create_dir_all(dir).unwrap();
    let dst = dir.join("claude");
    std::os::unix::fs::symlink(src, &dst).unwrap();
    dst
}

/// Run `bin 30`, with SIGINT ignored if `ignore_int` (like a busy process
/// that does not react to it). Returns the pid and a task reaping the
/// process, as a real `claude`'s parent shell would.
#[cfg(unix)]
fn run_claude(
    bin: &std::path::Path,
    ignore_int: bool,
) -> (u32, tokio::task::JoinHandle<std::process::ExitStatus>) {
    let mut cmd = if ignore_int {
        // An ignored disposition survives `exec`.
        let mut c = tokio::process::Command::new("/bin/sh");
        c.arg("-c")
            .arg(format!("trap '' INT; exec '{}' 30", bin.display()));
        c
    } else {
        let mut c = tokio::process::Command::new(bin);
        c.arg("30");
        c
    };
    let mut child = cmd.kill_on_drop(true).spawn().unwrap();
    let pid = child.id().unwrap();
    (
        pid,
        tokio::spawn(async move { child.wait().await.unwrap() }),
    )
}

#[cfg(unix)]
async fn wait_verified(pid: u32) {
    for _ in 0..200 {
        if terminal::verify_claude_pid(pid) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("pid {pid} never looked like claude");
}

#[cfg(unix)]
fn kill_pid(pid: u32) {
    let _ = std::process::Command::new("kill")
        .args(["-KILL", &pid.to_string()])
        .status();
}

#[cfg(unix)]
#[tokio::test]
async fn end_session_refuses_non_claude_pid() {
    let (sup, bus) = setup().await;
    let mut child = tokio::process::Command::new("sleep")
        .arg("30")
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let pid = child.id().unwrap();
    hook_as(
        &sup,
        "UserPromptSubmit",
        json!({"prompt": "x"}),
        Some(pid),
        None,
    )
    .await;
    assert!(!terminal::verify_claude_pid(pid));
    let err = sup.end_session(AGENT).await.unwrap_err();
    assert_eq!(err.rpc_code(), codes::NO_PROCESS);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(child.try_wait().unwrap().is_none(), "sleep was signalled");
    assert_eq!(sup.state(AGENT), Some(AgentState::Running));
    assert!(of_kind(&events(&bus, AGENT).await, EventKind::SessionEnded).is_empty());

    // No pid at all (the latest hook could not identify its claude).
    hook_as(&sup, "PreToolUse", bash_call("tu_1"), None, None).await;
    let err = sup.end_session(AGENT).await.unwrap_err();
    assert_eq!(err.rpc_code(), codes::NO_PROCESS);
    // Not this process either (not named claude), nor a pid that does not exist.
    assert!(!terminal::verify_claude_pid(std::process::id()));
    assert!(!terminal::verify_claude_pid(0));
    assert!(!terminal::verify_claude_pid(u32::MAX));
    child.kill().await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn end_session_signals_claude_named_process() {
    use std::os::unix::process::ExitStatusExt;
    let d = tempfile::tempdir().unwrap();
    let bin = claude_named_sleep(d.path());
    let (pid, reaped) = run_claude(&bin, false);
    wait_verified(pid).await;
    let (sup, bus) = setup().await;
    hook_as(
        &sup,
        "UserPromptSubmit",
        json!({"prompt": "x"}),
        Some(pid),
        None,
    )
    .await;
    let started = Instant::now();
    assert_eq!(sup.end_session(AGENT).await.unwrap(), AgentState::Ended);
    // Within the (default, 5 s) grace: no SIGTERM was needed.
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "SIGINT was enough"
    );
    let status = tokio::time::timeout(Duration::from_secs(2), reaped)
        .await
        .expect("process still running")
        .unwrap();
    assert_eq!(status.signal(), Some(2), "{status:?}");
    assert_eq!(sup.state(AGENT), Some(AgentState::Ended));
    let evs = events(&bus, AGENT).await;
    let last = evs.last().unwrap();
    assert_eq!(last.kind, EventKind::State);
    assert_eq!(
        last.payload,
        json!({"state": "ended", "reason": "signalled"})
    );
    assert_eq!(
        of_kind(&evs, EventKind::SessionEnded),
        vec![json!({"reason": "signalled"})]
    );
    // A late SessionEnd from the dying process does not bring the session back.
    hook_as(&sup, "SessionEnd", json!({"reason": "other"}), None, None).await;
    assert_eq!(events(&bus, AGENT).await.len(), evs.len());
    // Ended: nothing left to end.
    let err = sup.end_session(AGENT).await.unwrap_err();
    assert_eq!(err.rpc_code(), codes::AGENT_NOT_RUNNING);
}

/// `SessionEnd` arriving during the wait ends it with that hook's reason.
#[cfg(unix)]
#[tokio::test]
async fn end_session_takes_session_end_reason() {
    let d = tempfile::tempdir().unwrap();
    let bin = claude_named_sleep(d.path());
    let (pid, _reaped) = run_claude(&bin, true);
    wait_verified(pid).await;
    let (sup, _bus) = setup().await;
    hook_as(
        &sup,
        "UserPromptSubmit",
        json!({"prompt": "x"}),
        Some(pid),
        None,
    )
    .await;
    let ending = {
        let sup = sup.clone();
        tokio::spawn(async move { sup.end_session(AGENT).await })
    };
    tokio::time::sleep(Duration::from_millis(300)).await;
    hook_as(
        &sup,
        "SessionEnd",
        json!({"reason": "other"}),
        Some(pid),
        None,
    )
    .await;
    let state = tokio::time::timeout(Duration::from_secs(2), ending)
        .await
        .expect("end_session kept waiting after SessionEnd")
        .unwrap()
        .unwrap();
    assert_eq!(state, AgentState::Ended);
    let last = events(&_bus, AGENT).await.pop().unwrap();
    assert_eq!(last.payload, json!({"state": "ended", "reason": "other"}));
    kill_pid(pid);
}

/// A process that ignores SIGINT gets SIGTERM after the grace.
#[cfg(unix)]
#[tokio::test]
async fn end_session_escalates_to_sigterm() {
    use std::os::unix::process::ExitStatusExt;
    let d = tempfile::tempdir().unwrap();
    let bin = claude_named_sleep(d.path());
    let (pid, reaped) = run_claude(&bin, true);
    wait_verified(pid).await;
    let (sup, _bus) = setup_with(short_grace()).await;
    hook_as(
        &sup,
        "UserPromptSubmit",
        json!({"prompt": "x"}),
        Some(pid),
        None,
    )
    .await;
    let started = Instant::now();
    assert_eq!(sup.end_session(AGENT).await.unwrap(), AgentState::Ended);
    let took = started.elapsed();
    // The 1 s grace, then SIGTERM; generous above for a loaded machine.
    assert!(
        took >= Duration::from_secs(1) && took < Duration::from_secs(4),
        "{took:?}"
    );
    let status = tokio::time::timeout(Duration::from_secs(2), reaped)
        .await
        .expect("process still running")
        .unwrap();
    assert_eq!(status.signal(), Some(15), "{status:?}");
}

fn fixtures() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../subvisor-adapters/tests/fixtures/claude_code")
        .canonicalize()
        .unwrap()
}

/// A supervisor whose `claude-code` adapter runs the fake CLI (conversation
/// mode) through `<dir>/claude`, exporting `vars`.
#[cfg(unix)]
async fn fake_claude_sup(
    dir: &std::path::Path,
    vars: &[(&str, String)],
) -> (Arc<Supervisor>, Arc<EventBus>) {
    fake_claude_sup_with(dir, vars, SupervisorConfig::default()).await
}

#[cfg(unix)]
async fn fake_claude_sup_with(
    dir: &std::path::Path,
    vars: &[(&str, String)],
    config: SupervisorConfig,
) -> (Arc<Supervisor>, Arc<EventBus>) {
    use std::os::unix::fs::PermissionsExt;
    use subvisor_adapters::claude_code::{ClaudeCodeAdapter, ClaudeCodeConfig};
    let mut s = String::from("#!/bin/sh\n");
    let fixture = fixtures().join("text_only.jsonl").display().to_string();
    for (k, v) in [
        ("FAKE_CLAUDE_FIXTURE", fixture),
        ("FAKE_CLAUDE_CONVERSATION", "1".to_string()),
    ]
    .iter()
    .chain(
        vars.iter()
            .map(|(k, v)| (*k, v.clone()))
            .collect::<Vec<_>>()
            .iter(),
    ) {
        s.push_str(&format!("export {k}='{}'\n", v.replace('\'', "'\\''")));
    }
    s.push_str(&format!(
        "exec '{}' \"$@\"\n",
        fixtures().join("fake-claude.sh").display()
    ));
    let bin = dir.join("claude");
    std::fs::write(&bin, s).unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    let claude: Arc<dyn subvisor_adapters::Adapter> =
        Arc::new(ClaudeCodeAdapter::new(ClaudeCodeConfig {
            binary: Some(bin),
            kill_grace: Duration::from_secs(1),
        }));
    let store = Store::open_memory().await.unwrap();
    let bus = Arc::new(EventBus::new(store, 1024));
    (Supervisor::new(bus.clone(), vec![claude], config), bus)
}

#[cfg(unix)]
#[tokio::test]
async fn take_over_resumes_session() {
    let d = tempfile::tempdir().unwrap();
    let cwd = d.path().canonicalize().unwrap();
    let args_out = cwd.join("args.txt");
    let stdin_out = cwd.join("stdin.txt");
    let (sup, bus) = fake_claude_sup(
        &cwd,
        &[
            ("FAKE_CLAUDE_ARGS_OUT", args_out.display().to_string()),
            ("FAKE_CLAUDE_STDIN_OUT", stdin_out.display().to_string()),
        ],
    )
    .await;
    let bin = claude_named_sleep(&cwd.join("term"));
    let (pid, reaped) = run_claude(&bin, false);
    wait_verified(pid).await;
    hook_as(
        &sup,
        "UserPromptSubmit",
        json!({"prompt": "x"}),
        Some(pid),
        Some(&cwd),
    )
    .await;

    let new_id = sup.take_over(AGENT, None).await.unwrap();
    assert!(new_id.starts_with("ag_"), "{new_id}");
    tokio::time::timeout(Duration::from_secs(2), reaped)
        .await
        .expect("terminal process still running")
        .unwrap();

    for _ in 0..500 {
        if sup.state(&new_id) == Some(AgentState::Idle) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(sup.state(&new_id), Some(AgentState::Idle));
    let args: Vec<String> = std::fs::read_to_string(&args_out)
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect();
    let at = args
        .iter()
        .position(|a| a == "--resume")
        .expect("no --resume");
    assert_eq!(args[at + 1], SID, "{args:?}");
    let stdin = std::fs::read_to_string(&stdin_out).unwrap();
    assert!(stdin.contains("Continue where you left off."), "{stdin}");
    let new = sup
        .list()
        .into_iter()
        .find(|a| a.agent_id == new_id)
        .unwrap();
    assert_eq!(new.origin, AgentOrigin::Subvisor);
    assert_eq!(new.cwd, cwd.display().to_string());

    assert_eq!(sup.state(AGENT), Some(AgentState::Ended));
    let last = events(&bus, AGENT).await.pop().unwrap();
    assert_eq!(last.kind, EventKind::SessionEnded);
    assert_eq!(
        last.payload,
        json!({"reason": "taken over", "takenOverBy": new_id})
    );
    sup.finish(&new_id).await.unwrap();
}

/// A failed End session leaves the terminal session as it was.
#[cfg(unix)]
#[tokio::test]
async fn take_over_without_process_fails_untouched() {
    let d = tempfile::tempdir().unwrap();
    let cwd = d.path().canonicalize().unwrap();
    let args_out = cwd.join("args.txt");
    let (sup, bus) = fake_claude_sup(
        &cwd,
        &[("FAKE_CLAUDE_ARGS_OUT", args_out.display().to_string())],
    )
    .await;
    hook_as(
        &sup,
        "UserPromptSubmit",
        json!({"prompt": "x"}),
        None,
        Some(&cwd),
    )
    .await;
    let before = events(&bus, AGENT).await.len();
    let err = sup.take_over(AGENT, Some("go".into())).await.unwrap_err();
    assert_eq!(err.rpc_code(), codes::TAKEOVER_FAILED);
    assert!(err.to_string().contains("process"), "{err}");
    // Enough for the client to offer `claude --resume <id>` in that directory.
    assert_eq!(
        err.data(),
        Some(json!({"sessionId": SID, "cwd": cwd.display().to_string()}))
    );
    assert_eq!(sup.state(AGENT), Some(AgentState::Running));
    assert_eq!(events(&bus, AGENT).await.len(), before);
    assert_eq!(sup.list().len(), 1);
    assert!(!args_out.exists());
}

/// `text` as it appears inside a JSON string (the fake CLI records stdin lines).
fn json_escaped(text: &str) -> String {
    let quoted = serde_json::to_string(text).unwrap();
    quoted[1..quoted.len() - 1].to_string()
}

/// Take over carries the session's model, the developer's message and the
/// messages still queued; the queue is emptied.
#[cfg(unix)]
#[tokio::test]
async fn take_over_carries_message_queue_and_model() {
    let d = tempfile::tempdir().unwrap();
    let cwd = d.path().canonicalize().unwrap();
    let args_out = cwd.join("args.txt");
    let stdin_out = cwd.join("stdin.txt");
    let (sup, bus) = fake_claude_sup(
        &cwd,
        &[
            ("FAKE_CLAUDE_ARGS_OUT", args_out.display().to_string()),
            ("FAKE_CLAUDE_STDIN_OUT", stdin_out.display().to_string()),
        ],
    )
    .await;
    let bin = claude_named_sleep(&cwd.join("term"));
    let (pid, _reaped) = run_claude(&bin, false);
    wait_verified(pid).await;
    hook_as(
        &sup,
        "SessionStart",
        json!({"source": "startup", "model": "claude-sonnet-4-5"}),
        Some(pid),
        Some(&cwd),
    )
    .await;
    hook_as(
        &sup,
        "UserPromptSubmit",
        json!({"prompt": "x"}),
        Some(pid),
        Some(&cwd),
    )
    .await;
    sup.inject(AGENT, "first").await.unwrap();
    sup.inject(AGENT, "second").await.unwrap();

    let new_id = sup
        .take_over(AGENT, Some("please finish".into()))
        .await
        .unwrap();
    for _ in 0..500 {
        if sup.state(&new_id) == Some(AgentState::Idle) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let args: Vec<String> = std::fs::read_to_string(&args_out)
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect();
    let at = args
        .iter()
        .position(|a| a == "--model")
        .expect("no --model");
    assert_eq!(args[at + 1], "claude-sonnet-4-5", "{args:?}");
    let stdin = std::fs::read_to_string(&stdin_out).unwrap();
    let expected = format!("please finish\n\n{PREAMBLE}first\n\nsecond");
    assert!(stdin.contains(&json_escaped(&expected)), "{stdin}");
    let term = sup
        .list()
        .into_iter()
        .find(|a| a.agent_id == AGENT)
        .unwrap();
    assert_eq!(term.queued_messages, 0);
    // The queue went to the new agent, not to `message.injected`.
    assert!(of_kind(&events(&bus, AGENT).await, EventKind::MessageInjected).is_empty());
    sup.finish(&new_id).await.unwrap();
}

/// Two Take overs at once: exactly one ends and resumes the session.
#[cfg(unix)]
#[tokio::test]
async fn concurrent_take_overs_dispatch_once() {
    let d = tempfile::tempdir().unwrap();
    let cwd = d.path().canonicalize().unwrap();
    let args_out = cwd.join("args.txt");
    let (sup, _bus) = fake_claude_sup(
        &cwd,
        &[("FAKE_CLAUDE_ARGS_OUT", args_out.display().to_string())],
    )
    .await;
    let bin = claude_named_sleep(&cwd.join("term"));
    let (pid, _reaped) = run_claude(&bin, false);
    wait_verified(pid).await;
    hook_as(
        &sup,
        "UserPromptSubmit",
        json!({"prompt": "x"}),
        Some(pid),
        Some(&cwd),
    )
    .await;

    let (a, b) = tokio::join!(sup.take_over(AGENT, None), sup.take_over(AGENT, None));
    let (won, lost) = match (a, b) {
        (Ok(id), Err(e)) | (Err(e), Ok(id)) => (id, e),
        other => panic!("expected exactly one success: {other:?}"),
    };
    assert_eq!(lost.rpc_code(), codes::TAKEOVER_FAILED, "{lost}");
    let subvisor: Vec<_> = sup
        .list()
        .into_iter()
        .filter(|a| a.origin == AgentOrigin::Subvisor)
        .collect();
    assert_eq!(subvisor.len(), 1, "{subvisor:?}");
    assert_eq!(subvisor[0].agent_id, won);
    for _ in 0..500 {
        if sup.state(&won) == Some(AgentState::Idle) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let resumes = std::fs::read_to_string(&args_out)
        .unwrap()
        .lines()
        .filter(|l| *l == "--resume")
        .count();
    assert_eq!(resumes, 1);
    // End session after the take-over is refused too.
    assert_eq!(
        sup.end_session(AGENT).await.unwrap_err().rpc_code(),
        codes::AGENT_NOT_RUNNING
    );
    sup.finish(&won).await.unwrap();
}

/// Concurrent End sessions: one ends it, the other is refused, and one
/// `session.ended` is recorded.
#[cfg(unix)]
#[tokio::test]
async fn concurrent_end_sessions_are_exclusive() {
    let d = tempfile::tempdir().unwrap();
    let bin = claude_named_sleep(d.path());
    let (pid, _reaped) = run_claude(&bin, false);
    wait_verified(pid).await;
    let (sup, bus) = setup().await;
    hook_as(
        &sup,
        "UserPromptSubmit",
        json!({"prompt": "x"}),
        Some(pid),
        None,
    )
    .await;
    let (a, b) = tokio::join!(sup.end_session(AGENT), sup.end_session(AGENT));
    let results: Vec<Result<AgentState, i32>> = [a, b]
        .into_iter()
        .map(|r| r.map_err(|e| e.rpc_code()))
        .collect();
    assert!(results.contains(&Ok(AgentState::Ended)), "{results:?}");
    assert!(
        results.contains(&Err(codes::AGENT_NOT_RUNNING)),
        "{results:?}"
    );
    assert_eq!(
        of_kind(&events(&bus, AGENT).await, EventKind::SessionEnded).len(),
        1
    );
}

/// After `SessionEnd`, Take over still waits for the process to exit before
/// resuming (SIGTERM after the grace if it lingers).
#[cfg(unix)]
#[tokio::test]
async fn take_over_waits_for_exit_after_session_end() {
    use std::os::unix::process::ExitStatusExt;
    let d = tempfile::tempdir().unwrap();
    let cwd = d.path().canonicalize().unwrap();
    let (sup, _bus) = fake_claude_sup_with(&cwd, &[], short_grace()).await;
    let bin = claude_named_sleep(&cwd.join("term"));
    let (pid, reaped) = run_claude(&bin, true);
    wait_verified(pid).await;
    hook_as(
        &sup,
        "UserPromptSubmit",
        json!({"prompt": "x"}),
        Some(pid),
        Some(&cwd),
    )
    .await;
    let taking = {
        let sup = sup.clone();
        tokio::spawn(async move { sup.take_over(AGENT, None).await })
    };
    tokio::time::sleep(Duration::from_millis(200)).await;
    hook_as(
        &sup,
        "SessionEnd",
        json!({"reason": "other"}),
        Some(pid),
        Some(&cwd),
    )
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!taking.is_finished(), "resumed while the process still ran");
    assert_eq!(sup.state(AGENT), Some(AgentState::Ended));
    let status = tokio::time::timeout(Duration::from_secs(4), reaped)
        .await
        .expect("process still running")
        .unwrap();
    assert_eq!(status.signal(), Some(15), "{status:?}");
    let new_id = tokio::time::timeout(Duration::from_secs(4), taking)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    sup.finish(&new_id).await.unwrap();
}

#[tokio::test]
async fn terminal_reregistration_keeps_repo_root() {
    let d = tempfile::tempdir().unwrap();
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(d.path())
        .args(["init", "-q"])
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .unwrap();
    assert!(out.status.success());
    let cwd = d.path().canonicalize().unwrap().display().to_string();
    let (sup, _bus) = setup().await;
    hook(
        &sup,
        "SessionStart",
        json!({"source": "startup", "cwd": cwd}),
    )
    .await;
    assert_eq!(sup.list()[0].repo_root.as_deref(), Some(cwd.as_str()));
    hook(&sup, "SessionEnd", json!({"reason": "prompt_input_exit"})).await;
    assert_eq!(sup.state(AGENT), Some(AgentState::Ended));
    // The same session resumes (in a new process): registered afresh,
    // repoRoot resolved again.
    hook_as(
        &sup,
        "UserPromptSubmit",
        json!({"prompt": "again", "cwd": cwd}),
        Some(5151),
        None,
    )
    .await;
    let a = sup
        .list()
        .into_iter()
        .find(|a| a.agent_id == AGENT)
        .unwrap();
    assert_eq!(a.repo_root.as_deref(), Some(cwd.as_str()));
}

/// Take over resumes in the session's own directory (where it was
/// registered), not the latest hook's `cwd`, which follows a Bash `cd`:
/// `--resume` needs the session's project directory (ADR-0003 #5b).
#[cfg(unix)]
#[tokio::test]
async fn take_over_resumes_in_session_cwd() {
    let d = tempfile::tempdir().unwrap();
    let cwd = d.path().canonicalize().unwrap();
    let sub = cwd.join("sub");
    std::fs::create_dir(&sub).unwrap();
    let (sup, _bus) = fake_claude_sup(&cwd, &[]).await;
    let bin = claude_named_sleep(&cwd.join("term"));
    let (pid, reaped) = run_claude(&bin, false);
    wait_verified(pid).await;
    hook_as(
        &sup,
        "UserPromptSubmit",
        json!({"prompt": "x"}),
        Some(pid),
        Some(&cwd),
    )
    .await;
    // `cd sub` in a Bash call: later hooks report the new directory.
    hook_as(
        &sup,
        "PostToolUse",
        bash_call("tu_1"),
        Some(pid),
        Some(&sub),
    )
    .await;
    // The latest cwd is still what the session shows.
    assert_eq!(sup.list()[0].cwd, sub.display().to_string());

    let new_id = sup.take_over(AGENT, None).await.unwrap();
    tokio::time::timeout(Duration::from_secs(2), reaped)
        .await
        .expect("terminal process still running")
        .unwrap();
    let new = sup
        .list()
        .into_iter()
        .find(|a| a.agent_id == new_id)
        .unwrap();
    assert_eq!(new.cwd, cwd.display().to_string());
    sup.finish(&new_id).await.unwrap();
}

/// A `SessionStart` (a process starting the session) sets the session's
/// directory; other hooks only move the displayed cwd. Seen through the
/// `TAKEOVER_FAILED` data (the directories do not exist).
#[tokio::test]
async fn session_start_sets_session_cwd() {
    let (sup, _bus) = setup().await;
    hook(
        &sup,
        "PreToolUse",
        json!({"tool_name": "Read", "tool_input": {}, "cwd": "/a"}),
    )
    .await;
    hook(
        &sup,
        "PostToolUse",
        json!({"tool_name": "Read", "tool_input": {}, "cwd": "/a/b"}),
    )
    .await;
    let err = sup.take_over(AGENT, None).await.unwrap_err();
    assert_eq!(err.rpc_code(), codes::TAKEOVER_FAILED);
    assert_eq!(err.data(), Some(json!({"sessionId": SID, "cwd": "/a"})));
    hook(
        &sup,
        "SessionStart",
        json!({"source": "resume", "cwd": "/c"}),
    )
    .await;
    hook(
        &sup,
        "SessionStart",
        json!({"source": "compact", "cwd": "/c/d"}),
    )
    .await;
    let err = sup.take_over(AGENT, None).await.unwrap_err();
    assert_eq!(err.data(), Some(json!({"sessionId": SID, "cwd": "/c"})));
    assert_eq!(sup.list()[0].cwd, "/c/d");
}

/// After a session ended, a hook still in flight from its old process (no
/// pid, or the pid it ended with) does not bring it back as a ghost.
#[tokio::test]
async fn ended_session_ignores_ghost_hooks() {
    let (sup, bus) = setup().await;
    running_session(&sup).await; // pid 4242
    hook(&sup, "SessionEnd", json!({"reason": "other"})).await;
    assert_eq!(sup.state(AGENT), Some(AgentState::Ended));
    let before = events(&bus, AGENT).await.len();
    hook_as(&sup, "PostToolUse", bash_call("tu_1"), Some(4242), None).await;
    hook_as(&sup, "Stop", stop(false), Some(4242), None).await;
    hook_as(&sup, "PreToolUse", bash_call("tu_2"), None, None).await;
    hook_as(&sup, "Stop", stop(false), None, None).await;
    assert_eq!(sup.state(AGENT), Some(AgentState::Ended));
    assert_eq!(events(&bus, AGENT).await.len(), before);
}

/// A genuinely resumed session (a new `claude` process, or a `SessionStart`)
/// is registered again.
#[tokio::test]
async fn ended_session_resumed_reregisters() {
    let (sup, _bus) = setup().await;
    running_session(&sup).await; // pid 4242
    hook(&sup, "SessionEnd", json!({"reason": "other"})).await;
    hook_as(
        &sup,
        "UserPromptSubmit",
        json!({"prompt": "again"}),
        Some(5151),
        None,
    )
    .await;
    assert_eq!(sup.state(AGENT), Some(AgentState::Running));
    assert_eq!(sup.terminal_pid(AGENT), Some(5151));

    hook(&sup, "SessionEnd", json!({"reason": "other"})).await;
    assert_eq!(sup.state(AGENT), Some(AgentState::Ended));
    // `SessionStart` is never in flight from the old process; even without a
    // pid (it could not be identified) it registers the session again.
    hook_as(
        &sup,
        "SessionStart",
        json!({"source": "resume"}),
        None,
        None,
    )
    .await;
    assert_eq!(sup.state(AGENT), Some(AgentState::Created));
}

/// A full message queue and a process that would not exit have their own codes.
#[tokio::test]
async fn inbox_full_and_process_did_not_exit_codes() {
    let (sup, _bus) = setup().await;
    running_session(&sup).await;
    for i in 0..64 {
        sup.inject(AGENT, &format!("m{i}")).await.unwrap();
    }
    let e = sup.inject(AGENT, "one too many").await.unwrap_err();
    assert_eq!(e.rpc_code(), codes::INBOX_FULL);
    assert_eq!(
        SupervisorError::ProcessDidNotExit(1).rpc_code(),
        codes::PROCESS_DID_NOT_EXIT
    );
}
