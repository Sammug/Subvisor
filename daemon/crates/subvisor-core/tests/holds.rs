//! Holds: pause, resume and stop for subagents and terminal sessions, built
//! on a held `PreToolUse` (`hook.report` answers `hold`, `hook.wait` waits).

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use subvisor_core::RequestCtx;
use subvisor_core::bus::EventBus;
use subvisor_core::hooks::handle_hook;
use subvisor_core::supervisor::{Supervisor, SupervisorConfig};
use subvisor_protocol::HOOKS_TEMPLATE_VERSION;
use subvisor_protocol::rpc::{AgentSummary, HookReportParams, HookReportResult, codes};
use subvisor_protocol::{AgentState, Event, EventKind};
use subvisor_store::Store;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

const SID: &str = "0b9f6c1e-1d4f-4a51-9d3e-7f1b2c3d4e5f";
const AGENT: &str = "term_0b9f6c1e-1d4f-4a51-9d3e-7f1b2c3d4e5f";
const STOP_REASON: &str = "Subvisor: the developer stopped this subagent. Do not run any more tools. Reply now with what you have so far.";
const SOFT_STOP_REASON: &str = "The developer stopped this task from Subvisor. Do not call any more tools; end your turn now with a one-line summary.";
const LONG: Duration = Duration::from_secs(3540);

async fn setup(hold_ceiling: Duration) -> (Arc<Supervisor>, Arc<EventBus>) {
    let store = Store::open_memory().await.unwrap();
    let bus = Arc::new(EventBus::new(store, 4096));
    let config = SupervisorConfig {
        // No `.meta.json` is ever read.
        claude_projects_dir: "/nonexistent/subvisor-test-projects".into(),
        hold_ceiling,
        ..SupervisorConfig::default()
    };
    (Supervisor::new(bus.clone(), vec![], config), bus)
}

fn ctx() -> RequestCtx {
    RequestCtx {
        conn_closed: CancellationToken::new(),
        approvals_capable: false,
    }
}

/// A hook of session [`SID`]: from subagent `claude_id` if given.
fn payload(event: &str, claude_id: Option<&str>, extra: Value) -> Value {
    let mut p = json!({
        "session_id": SID,
        "transcript_path": "/home/dev/.claude/projects/x/s.jsonl",
        "cwd": "/home/dev/app",
        "permission_mode": "default",
        "hook_event_name": event,
    });
    if let Some(id) = claude_id {
        p["agent_id"] = json!(id);
        p["agent_type"] = json!("general-purpose");
    }
    for (k, v) in extra.as_object().unwrap() {
        p[k] = v.clone();
    }
    p
}

/// Report a hook as `subvisor hook` would; it must answer at once.
async fn report(
    sup: &Supervisor,
    event: &str,
    claude_id: Option<&str>,
    extra: Value,
) -> HookReportResult {
    report_from(sup, event, claude_id, extra, Some(HOOKS_TEMPLATE_VERSION)).await
}

/// [`report`] from a hooks template of version `template` (`None`: M1's).
async fn report_from(
    sup: &Supervisor,
    event: &str,
    claude_id: Option<&str>,
    extra: Value,
    template: Option<u32>,
) -> HookReportResult {
    let p = HookReportParams {
        event: event.to_string(),
        payload: payload(event, claude_id, extra),
        subvisor_agent_id: None,
        claude_pid: Some(4242),
        hooks_template: template,
    };
    tokio::time::timeout(Duration::from_secs(2), handle_hook(sup, p, ctx()))
        .await
        .expect("hook.report must answer at once")
}

/// A `PreToolUse` of a Bash call, by subagent `claude_id` or the main thread.
async fn pre_tool(sup: &Supervisor, claude_id: Option<&str>, call: &str) -> HookReportResult {
    let call = json!({"tool_name": "Bash", "tool_input": {"command": "ls"}, "tool_use_id": call});
    report(sup, "PreToolUse", claude_id, call).await
}

/// A running session with running subagents `sub_<id>` for each of `ids`.
async fn session_with(sup: &Supervisor, ids: &[&str]) {
    report(sup, "UserPromptSubmit", None, json!({"prompt": "go"})).await;
    for id in ids {
        report(sup, "SubagentStart", Some(id), json!({})).await;
    }
}

fn hold_of(r: &HookReportResult) -> String {
    assert_eq!(r.output, None, "{r:?}");
    r.hold.clone().unwrap_or_else(|| panic!("no hold: {r:?}"))
}

fn wait(
    sup: &Arc<Supervisor>,
    hold: &str,
    closed: CancellationToken,
) -> JoinHandle<HookReportResult> {
    let (sup, hold) = (sup.clone(), hold.to_string());
    tokio::spawn(async move { sup.hook_wait(&hold, closed).await })
}

async fn released(w: JoinHandle<HookReportResult>) -> HookReportResult {
    tokio::time::timeout(Duration::from_secs(1), w)
        .await
        .expect("hook.wait must return once released")
        .unwrap()
}

fn summary(sup: &Supervisor, id: &str) -> AgentSummary {
    sup.list()
        .into_iter()
        .find(|a| a.agent_id == id)
        .unwrap_or_else(|| panic!("{id} not listed"))
}

async fn events(bus: &EventBus, id: &str) -> Vec<Event> {
    bus.store().events_after(Some(id), 0, 1000).await.unwrap()
}

/// `state`, `pause.*`, `tool_call.denied` and `subagent.result` events, as
/// `"<kind> <detail>"`.
async fn story(bus: &EventBus, id: &str) -> Vec<String> {
    events(bus, id)
        .await
        .iter()
        .filter_map(|e| {
            let p = &e.payload;
            let s = |k: &str| p[k].as_str().unwrap_or_default().to_string();
            match e.kind {
                EventKind::State => Some(format!("state {}", s("state"))),
                EventKind::PauseRequested => Some("pause.requested".to_string()),
                EventKind::PauseReleased => Some(format!("pause.released {}", s("reason"))),
                EventKind::ToolCallDenied => Some("tool_call.denied".to_string()),
                EventKind::SubagentResult => Some(format!("subagent.result {}", s("status"))),
                _ => None,
            }
        })
        .collect()
}

fn stop_output(reason: &str) -> Value {
    json!({"hookSpecificOutput": {
        "hookEventName": "PreToolUse",
        "permissionDecision": "deny",
        "permissionDecisionReason": reason,
    }})
}

fn empty() -> HookReportResult {
    HookReportResult {
        output: None,
        hold: None,
    }
}

#[tokio::test]
async fn pause_then_resume() {
    let (sup, bus) = setup(LONG).await;
    session_with(&sup, &["x"]).await;
    assert_eq!(sup.pause("sub_x").await.unwrap(), AgentState::Running);
    let s = summary(&sup, "sub_x");
    assert!(s.pausing);
    assert_eq!(s.state, AgentState::Running);

    let hold = hold_of(&pre_tool(&sup, Some("x"), "tu_1").await);
    let s = summary(&sup, "sub_x");
    assert_eq!(s.state, AgentState::Paused);
    assert!(!s.pausing);
    assert!(s.pause_deadline.is_some());
    // The session is not paused.
    assert_eq!(summary(&sup, AGENT).state, AgentState::Running);

    let w = wait(&sup, &hold, CancellationToken::new());
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!w.is_finished(), "hook.wait returned while held");

    assert_eq!(sup.resume("sub_x").await.unwrap(), AgentState::Running);
    assert_eq!(released(w).await, empty());
    let s = summary(&sup, "sub_x");
    assert_eq!(s.state, AgentState::Running);
    assert!(!s.pausing);
    assert_eq!(s.pause_deadline, None);
    assert_eq!(
        story(&bus, "sub_x").await,
        [
            "state running",
            "pause.requested",
            "state paused",
            "state running",
            "pause.released resumed",
        ]
    );
    // Running again, not pausing: the next call answers at once.
    assert_eq!(pre_tool(&sup, Some("x"), "tu_2").await, empty());
    let err = sup.resume("sub_x").await.unwrap_err();
    assert_eq!(err.rpc_code(), codes::AGENT_NOT_RUNNING);
}

#[tokio::test]
async fn pause_requested_carries_the_deadline() {
    let (sup, bus) = setup(LONG).await;
    session_with(&sup, &["x"]).await;
    let before = chrono::Utc::now();
    sup.pause("sub_x").await.unwrap();
    // Pausing twice asks once.
    sup.pause("sub_x").await.unwrap();
    let evs = events(&bus, "sub_x").await;
    let req: Vec<&Event> = evs
        .iter()
        .filter(|e| e.kind == EventKind::PauseRequested)
        .collect();
    assert_eq!(req.len(), 1);
    let deadline =
        chrono::DateTime::parse_from_rfc3339(req[0].payload["deadline"].as_str().unwrap())
            .unwrap()
            .with_timezone(&chrono::Utc);
    let ceiling = chrono::Duration::seconds(3540);
    // The deadline is written in whole milliseconds.
    let before = before - chrono::Duration::milliseconds(1);
    assert!(deadline >= before + ceiling, "{deadline}");
    assert!(deadline <= chrono::Utc::now() + ceiling, "{deadline}");
}

#[tokio::test]
async fn pause_then_stop() {
    let (sup, bus) = setup(LONG).await;
    session_with(&sup, &["x"]).await;
    sup.pause("sub_x").await.unwrap();
    let hold = hold_of(&pre_tool(&sup, Some("x"), "tu_1").await);
    let w = wait(&sup, &hold, CancellationToken::new());
    tokio::time::sleep(Duration::from_millis(50)).await;

    assert_eq!(sup.stop("sub_x").await.unwrap(), AgentState::Running);
    let out = released(w).await;
    assert_eq!(out.hold, None);
    let out = out.output.expect("a deny");
    assert_eq!(out["hookSpecificOutput"]["permissionDecision"], "deny");
    assert_eq!(
        out["hookSpecificOutput"]["permissionDecisionReason"],
        STOP_REASON
    );
    assert_eq!(out, stop_output(STOP_REASON));

    // Still stopping: the next call is denied at once, and logged.
    let r = pre_tool(&sup, Some("x"), "tu_2").await;
    assert_eq!(r.output, Some(stop_output(STOP_REASON)));
    assert_eq!(r.hold, None);

    report(
        &sup,
        "SubagentStop",
        Some("x"),
        json!({"last_assistant_message": "partial", "stop_hook_active": false}),
    )
    .await;
    assert_eq!(summary(&sup, "sub_x").state, AgentState::Killed);
    assert_eq!(sup.result("sub_x").await.unwrap().status, "stopped");
    assert_eq!(
        story(&bus, "sub_x").await,
        [
            "state running",
            "pause.requested",
            "state paused",
            "state running",
            "pause.released stopped",
            // The held call, then the next one.
            "tool_call.denied",
            "tool_call.denied",
            "subagent.result stopped",
            "state killed",
        ]
    );
    // A finished subagent cannot be paused, resumed or stopped.
    for e in [
        sup.pause("sub_x").await.unwrap_err(),
        sup.resume("sub_x").await.unwrap_err(),
        sup.stop("sub_x").await.unwrap_err(),
    ] {
        assert_eq!(e.rpc_code(), codes::AGENT_NOT_RUNNING, "{e}");
    }
    assert_eq!(
        sup.pause("sub_nope").await.unwrap_err().rpc_code(),
        codes::AGENT_NOT_FOUND
    );
}

#[tokio::test]
async fn stop_without_pause_denies_next_call() {
    let (sup, bus) = setup(LONG).await;
    session_with(&sup, &["x"]).await;
    assert_eq!(sup.stop("sub_x").await.unwrap(), AgentState::Running);
    // The session itself is not stopped.
    assert_eq!(pre_tool(&sup, None, "tu_0").await, empty());
    let r = pre_tool(&sup, Some("x"), "tu_1").await;
    assert_eq!(r.output, Some(stop_output(STOP_REASON)));
    let evs = events(&bus, "sub_x").await;
    assert_eq!(
        evs.iter()
            .filter(|e| e.kind == EventKind::ToolCallDenied)
            .count(),
        1
    );
}

#[tokio::test]
async fn pause_released_at_ceiling() {
    let (sup, bus) = setup(Duration::from_millis(200)).await;
    session_with(&sup, &["x"]).await;
    sup.pause("sub_x").await.unwrap();
    let hold = hold_of(&pre_tool(&sup, Some("x"), "tu_1").await);
    let w = wait(&sup, &hold, CancellationToken::new());
    assert_eq!(released(w).await, empty());
    assert_eq!(summary(&sup, "sub_x").state, AgentState::Running);
    assert!(!summary(&sup, "sub_x").pausing);
    let s = story(&bus, "sub_x").await;
    assert!(s.contains(&"pause.released ceiling".to_string()), "{s:?}");
    assert_eq!(s.last().unwrap(), "pause.released ceiling");
}

#[tokio::test]
async fn pause_does_not_hold_siblings() {
    let (sup, _bus) = setup(LONG).await;
    session_with(&sup, &["a", "b"]).await;
    sup.pause("sub_a").await.unwrap();
    assert!(!summary(&sup, "sub_b").pausing);
    assert_eq!(pre_tool(&sup, Some("b"), "tu_b").await, empty());
    assert_eq!(pre_tool(&sup, None, "tu_main").await, empty());
    let hold = hold_of(&pre_tool(&sup, Some("a"), "tu_a").await);
    // Held: sibling and main thread still answer at once.
    assert_eq!(pre_tool(&sup, Some("b"), "tu_b2").await, empty());
    assert_eq!(summary(&sup, "sub_b").state, AgentState::Running);
    assert_eq!(summary(&sup, AGENT).state, AgentState::Running);
    let w = wait(&sup, &hold, CancellationToken::new());
    sup.resume("sub_a").await.unwrap();
    assert_eq!(released(w).await, empty());
}

/// A parallel call of an agent already held is held too, and released with it.
#[tokio::test]
async fn parallel_calls_of_a_held_agent_hold_together() {
    let (sup, bus) = setup(LONG).await;
    session_with(&sup, &["x"]).await;
    sup.pause("sub_x").await.unwrap();
    let h1 = hold_of(&pre_tool(&sup, Some("x"), "tu_1").await);
    let h2 = hold_of(&pre_tool(&sup, Some("x"), "tu_2").await);
    assert_ne!(h1, h2);
    let (w1, w2) = (
        wait(&sup, &h1, CancellationToken::new()),
        wait(&sup, &h2, CancellationToken::new()),
    );
    sup.resume("sub_x").await.unwrap();
    assert_eq!(released(w1).await, empty());
    assert_eq!(released(w2).await, empty());
    let s = story(&bus, "sub_x").await;
    assert_eq!(
        s.iter().filter(|e| *e == "state paused").count(),
        1,
        "{s:?}"
    );
    assert_eq!(
        s.iter().filter(|e| e.starts_with("pause.released")).count(),
        1,
        "{s:?}"
    );
}

#[tokio::test]
async fn pause_all_and_resume_all() {
    let (sup, bus) = setup(LONG).await;
    session_with(&sup, &["a", "b"]).await;
    assert_eq!(sup.pause(AGENT).await.unwrap(), AgentState::Running);
    for id in [AGENT, "sub_a", "sub_b"] {
        assert!(summary(&sup, id).pausing, "{id}");
        let s = story(&bus, id).await;
        assert_eq!(
            s.iter().filter(|e| *e == "pause.requested").count(),
            1,
            "{id}: {s:?}"
        );
    }
    assert_eq!(sup.resume(AGENT).await.unwrap(), AgentState::Running);
    for id in [AGENT, "sub_a", "sub_b"] {
        assert!(!summary(&sup, id).pausing, "{id}");
    }
    assert_eq!(
        sup.resume(AGENT).await.unwrap_err().rpc_code(),
        codes::AGENT_NOT_RUNNING
    );
    assert_eq!(pre_tool(&sup, None, "tu_1").await, empty());
    assert_eq!(pre_tool(&sup, Some("a"), "tu_2").await, empty());
}

/// Pause on a session holds its main thread's next call: the session is
/// `paused` while held.
#[tokio::test]
async fn session_pause_holds_main_thread() {
    let (sup, bus) = setup(LONG).await;
    session_with(&sup, &["a"]).await;
    sup.pause(AGENT).await.unwrap();
    let main = hold_of(&pre_tool(&sup, None, "tu_main").await);
    assert_eq!(summary(&sup, AGENT).state, AgentState::Paused);
    assert!(summary(&sup, AGENT).pause_deadline.is_some());
    let sub = hold_of(&pre_tool(&sup, Some("a"), "tu_a").await);
    let (wm, ws) = (
        wait(&sup, &main, CancellationToken::new()),
        wait(&sup, &sub, CancellationToken::new()),
    );
    assert_eq!(sup.resume(AGENT).await.unwrap(), AgentState::Running);
    assert_eq!(released(wm).await, empty());
    assert_eq!(released(ws).await, empty());
    assert_eq!(summary(&sup, AGENT).state, AgentState::Running);
    assert_eq!(summary(&sup, "sub_a").state, AgentState::Running);
    let s = story(&bus, AGENT).await;
    assert_eq!(
        &s[s.len() - 4..],
        [
            "pause.requested",
            "state paused",
            "state running",
            "pause.released resumed"
        ]
    );
}

#[tokio::test]
async fn session_stop_stops_subagents() {
    let (sup, bus) = setup(LONG).await;
    session_with(&sup, &["a", "b"]).await;
    assert_eq!(sup.stop(AGENT).await.unwrap(), AgentState::Running);
    assert_eq!(
        pre_tool(&sup, None, "tu_main").await.output,
        Some(stop_output(SOFT_STOP_REASON))
    );
    for id in ["a", "b"] {
        assert_eq!(
            pre_tool(&sup, Some(id), &format!("tu_{id}")).await.output,
            Some(stop_output(STOP_REASON)),
            "{id}"
        );
        let s = story(&bus, &format!("sub_{id}")).await;
        assert!(s.contains(&"tool_call.denied".to_string()), "{id}: {s:?}");
    }
}

/// Stop on a held session releases its main thread with the soft stop.
#[tokio::test]
async fn session_stop_releases_held_main_thread() {
    let (sup, bus) = setup(LONG).await;
    session_with(&sup, &[]).await;
    sup.pause(AGENT).await.unwrap();
    let hold = hold_of(&pre_tool(&sup, None, "tu_1").await);
    let w = wait(&sup, &hold, CancellationToken::new());
    assert_eq!(sup.stop(AGENT).await.unwrap(), AgentState::Running);
    assert_eq!(
        released(w).await.output,
        Some(stop_output(SOFT_STOP_REASON))
    );
    let s = story(&bus, AGENT).await;
    assert_eq!(
        &s[s.len() - 3..],
        [
            "state running",
            "pause.released stopped",
            "tool_call.denied"
        ]
    );
}

/// Stop landing between `hook.report` (hold) and `hook.wait` is not lost:
/// the late `hook.wait` still gets the deny.
#[tokio::test]
async fn stop_before_wait_still_denies() {
    let (sup, _bus) = setup(LONG).await;
    session_with(&sup, &["x"]).await;
    sup.pause("sub_x").await.unwrap();
    let hold = hold_of(&pre_tool(&sup, Some("x"), "tu_1").await);
    sup.stop("sub_x").await.unwrap();
    let w = wait(&sup, &hold, CancellationToken::new());
    assert_eq!(released(w).await.output, Some(stop_output(STOP_REASON)));
    // Handed out once.
    let w = wait(&sup, &hold, CancellationToken::new());
    assert_eq!(released(w).await, empty());

    // The same for a resume: the late wait answers at once.
    session_with(&sup, &["y"]).await;
    sup.pause("sub_y").await.unwrap();
    let hold = hold_of(&pre_tool(&sup, Some("y"), "tu_2").await);
    sup.resume("sub_y").await.unwrap();
    let w = wait(&sup, &hold, CancellationToken::new());
    assert_eq!(released(w).await, empty());
}

/// A held call denied by Stop is over: logged as denied, no longer the
/// subagent's current tool, and an Agent call is no longer pending (a later
/// subagent cannot take it).
#[tokio::test]
async fn stopped_hold_settles_its_call() {
    let (sup, bus) = setup(LONG).await;
    session_with(&sup, &["x"]).await;
    sup.pause("sub_x").await.unwrap();
    let agent_call = json!({
        "tool_name": "Agent",
        "tool_use_id": "tu_agent",
        "tool_input": {"description": "Nested", "prompt": "Do it", "subagent_type": "general-purpose"},
    });
    let r = report(&sup, "PreToolUse", Some("x"), agent_call).await;
    let hold = hold_of(&r);
    assert!(summary(&sup, "sub_x").current_tool.is_some());
    let w = wait(&sup, &hold, CancellationToken::new());
    sup.stop("sub_x").await.unwrap();
    assert_eq!(released(w).await.output, Some(stop_output(STOP_REASON)));
    assert_eq!(summary(&sup, "sub_x").current_tool, None);
    let denied: Vec<Value> = events(&bus, "sub_x")
        .await
        .into_iter()
        .filter(|e| e.kind == EventKind::ToolCallDenied)
        .map(|e| e.payload)
        .collect();
    assert_eq!(denied.len(), 1);
    assert_eq!(denied[0]["callId"], "tu_agent");

    // A subagent starting now (no `.meta.json`) takes no call by order.
    report(&sup, "SubagentStart", Some("z"), json!({})).await;
    let started = events(&bus, "sub_z")
        .await
        .into_iter()
        .find(|e| e.kind == EventKind::SubagentStarted)
        .unwrap()
        .payload;
    assert_eq!(started["parentAgentId"], AGENT);
    assert_eq!(started.get("toolUseId"), None);
}

/// Ruling R7: an idle session whose (background) subagents still run stops
/// them; with none running it is `AgentNotRunning`, as in M1.
#[tokio::test]
async fn idle_session_stop_stops_its_subagents() {
    let (sup, _bus) = setup(LONG).await;
    session_with(&sup, &["a"]).await;
    report(&sup, "Stop", None, json!({"stop_hook_active": false})).await;
    assert_eq!(summary(&sup, AGENT).state, AgentState::Idle);
    assert_eq!(sup.stop(AGENT).await.unwrap(), AgentState::Idle);
    assert_eq!(
        pre_tool(&sup, Some("a"), "tu_a").await.output,
        Some(stop_output(STOP_REASON))
    );
    report(
        &sup,
        "SubagentStop",
        Some("a"),
        json!({"last_assistant_message": "partial"}),
    )
    .await;
    assert_eq!(summary(&sup, "sub_a").state, AgentState::Killed);
    // The subagent's calls left the idle session idle (spec §5.3).
    assert_eq!(summary(&sup, AGENT).state, AgentState::Idle);
    assert_eq!(
        sup.stop(AGENT).await.unwrap_err().rpc_code(),
        codes::AGENT_NOT_RUNNING
    );
}

#[tokio::test]
async fn closed_wait_keeps_pausing() {
    let (sup, bus) = setup(LONG).await;
    session_with(&sup, &["x"]).await;
    sup.pause("sub_x").await.unwrap();
    let hold = hold_of(&pre_tool(&sup, Some("x"), "tu_1").await);
    let deadline = summary(&sup, "sub_x").pause_deadline.unwrap();
    let closed = CancellationToken::new();
    let w = wait(&sup, &hold, closed.clone());
    tokio::time::sleep(Duration::from_millis(50)).await;
    closed.cancel();
    assert_eq!(released(w).await, empty());
    let s = summary(&sup, "sub_x");
    assert!(s.pausing);
    assert_eq!(s.state, AgentState::Running);
    // The pause keeps the deadline it was given.
    assert_eq!(s.pause_deadline.as_deref(), Some(deadline.as_str()));
    let st = story(&bus, "sub_x").await;
    assert!(
        !st.iter().any(|e| e.starts_with("pause.released")),
        "{st:?}"
    );
    // Fail-open, still pausing: the next call holds again, until then.
    let again = hold_of(&pre_tool(&sup, Some("x"), "tu_2").await);
    assert_eq!(
        summary(&sup, "sub_x").pause_deadline.as_deref(),
        Some(deadline.as_str())
    );
    let w = wait(&sup, &again, CancellationToken::new());
    sup.resume("sub_x").await.unwrap();
    assert_eq!(released(w).await, empty());
}

#[tokio::test]
async fn unknown_hold_returns_at_once() {
    let (sup, _bus) = setup(LONG).await;
    let w = wait(&sup, "nope", CancellationToken::new());
    assert_eq!(released(w).await, empty());
}

/// A pause whose hold was dropped (its `hook.wait` gone) keeps its deadline:
/// a call after it goes ahead and ends the pause (`ceiling`), rather than
/// holding for a new ceiling.
#[tokio::test]
async fn dropped_hold_keeps_the_pause_deadline() {
    let (sup, bus) = setup(Duration::from_millis(300)).await;
    session_with(&sup, &["x"]).await;
    sup.pause("sub_x").await.unwrap();
    let hold = hold_of(&pre_tool(&sup, Some("x"), "tu_1").await);
    let closed = CancellationToken::new();
    let w = wait(&sup, &hold, closed.clone());
    tokio::time::sleep(Duration::from_millis(50)).await;
    closed.cancel();
    assert_eq!(released(w).await, empty());
    assert!(summary(&sup, "sub_x").pausing);
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(pre_tool(&sup, Some("x"), "tu_2").await, empty());
    let s = summary(&sup, "sub_x");
    assert!(!s.pausing);
    assert_eq!(s.pause_deadline, None);
    assert_eq!(s.state, AgentState::Running);
    assert_eq!(
        story(&bus, "sub_x").await.last().map(String::as_str),
        Some("pause.released ceiling")
    );
}

/// Stop on a terminal subagent waiting at a permission prompt denies the
/// request with the stop instruction, so Claude Code closes its own prompt
/// and the subagent winds down (an IDE card alone would vanish while the
/// terminal prompt stayed open).
#[tokio::test]
async fn stop_denies_a_terminal_subagents_pending_approval() {
    let (sup, bus) = setup(LONG).await;
    sup.set_settings(subvisor_protocol::rpc::Settings {
        terminal_approval_timeout_secs: 30,
        approvals_available: false,
    })
    .await
    .unwrap();
    let _ide = sup.approvals_client_connected();
    session_with(&sup, &["x"]).await;
    assert_eq!(pre_tool(&sup, Some("x"), "tu_1").await, empty());
    let request = {
        let sup = sup.clone();
        let p = HookReportParams {
            event: "PermissionRequest".into(),
            payload: payload(
                "PermissionRequest",
                Some("x"),
                json!({"tool_name": "Bash", "tool_input": {"command": "ls"}}),
            ),
            subvisor_agent_id: None,
            claude_pid: Some(4242),
            hooks_template: Some(HOOKS_TEMPLATE_VERSION),
        };
        tokio::spawn(async move { handle_hook(&sup, p, ctx()).await })
    };
    for _ in 0..200 {
        if !sup.approvals().pending().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(sup.approvals().pending()[0].agent_id, "sub_x");

    sup.stop("sub_x").await.unwrap();
    let out = tokio::time::timeout(Duration::from_secs(2), request)
        .await
        .expect("the request must be answered")
        .unwrap()
        .output;
    assert_eq!(
        out,
        Some(json!({"hookSpecificOutput": {
            "hookEventName": "PermissionRequest",
            "decision": {"behavior": "deny", "message": STOP_REASON},
        }}))
    );
    assert!(sup.approvals().pending().is_empty());
    let resolved: Vec<Value> = events(&bus, "sub_x")
        .await
        .into_iter()
        .filter(|e| e.kind == EventKind::ApprovalResolved)
        .map(|e| e.payload)
        .collect();
    assert_eq!(resolved.len(), 1, "{resolved:?}");
    assert_eq!(resolved[0]["decision"], "deny");
    assert_eq!(resolved[0]["by"], "agentStopped");
}

/// Ruling R17: a session that loaded M1's template (no template version) is
/// handled as in M1: no subagents, its subagents' tool calls on the
/// session, and Pause All holds nothing (its `PreToolUse` would be killed
/// after 10 s).
#[tokio::test]
async fn legacy_session_gets_no_subagents_and_no_holds() {
    let (sup, bus) = setup(LONG).await;
    let legacy = |event: &'static str, claude_id: Option<&'static str>, extra: Value| {
        let sup = sup.clone();
        async move { report_from(&sup, event, claude_id, extra, None).await }
    };
    let bash = |call: &str| json!({"tool_name": "Bash", "tool_input": {"command": "ls"}, "tool_use_id": call});
    legacy("UserPromptSubmit", None, json!({"prompt": "go"})).await;
    assert_eq!(legacy("PreToolUse", Some("x"), bash("tu_1")).await, empty());
    assert_eq!(sup.pause(AGENT).await.unwrap(), AgentState::Running);
    assert_eq!(legacy("PreToolUse", Some("x"), bash("tu_2")).await, empty());
    assert_eq!(legacy("PreToolUse", None, bash("tu_3")).await, empty());
    assert_eq!(summary(&sup, AGENT).state, AgentState::Running);
    assert!(
        sup.list().iter().all(|a| !a.agent_id.starts_with("sub_")),
        "{:?}",
        sup.list()
    );
    let calls: Vec<Value> = events(&bus, AGENT)
        .await
        .into_iter()
        .filter(|e| e.kind == EventKind::ToolCallRequested)
        .map(|e| e.payload["callId"].clone())
        .collect();
    assert_eq!(calls, [json!("tu_1"), json!("tu_2"), json!("tu_3")]);
    assert!(events(&bus, "sub_x").await.is_empty());
}
