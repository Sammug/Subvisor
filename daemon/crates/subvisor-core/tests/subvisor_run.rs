//! Subvisor-run agents with subagents (spec §5.2, §5.3; ADR-0003 finding 9c):
//! their subagents are tracked through hooks carrying `SUBVISOR_AGENT_ID`, and a
//! background subagent keeps the conversation open after its turn ends.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use subvisor_adapters::Adapter;
use subvisor_adapters::claude_code::{ClaudeCodeAdapter, ClaudeCodeConfig};
use subvisor_core::RequestCtx;
use subvisor_core::bus::EventBus;
use subvisor_core::hooks::handle_hook;
use subvisor_core::supervisor::{Supervisor, SupervisorConfig};
use subvisor_protocol::HOOKS_TEMPLATE_VERSION;
use subvisor_protocol::payloads::StatePayload;
use subvisor_protocol::rpc::{AgentSummary, DispatchParams, HookReportParams, HookReportResult};
use subvisor_protocol::{AgentKind, AgentOrigin, AgentState, Event, EventKind};
use subvisor_store::Store;
use tokio_util::sync::CancellationToken;

/// Claude's id of the recorded background subagent.
const CLAUDE_SUB: &str = "afd34d4195ba58e55";
const SUB: &str = "sub_afd34d4195ba58e55";

fn adapter_fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../subvisor-adapters/tests/fixtures/claude_code")
        .canonicalize()
        .unwrap()
}

/// The fake CLI's files for one run (see `fake-claude.sh`, background mode).
struct Fake {
    dir: tempfile::TempDir,
}

impl Fake {
    fn gate(&self) -> PathBuf {
        self.dir.path().join("gate")
    }
    fn stdin_closed(&self) -> PathBuf {
        self.dir.path().join("stdin-closed")
    }
    fn log(&self) -> PathBuf {
        self.dir.path().join("bg.log")
    }
    /// Let the background subagent finish.
    fn open_gate(&self) {
        std::fs::write(self.gate(), "").unwrap();
    }
}

/// A supervisor whose `claude-code` adapter runs the fake CLI replaying the
/// recorded background-subagent stream (`fixture`: that file or a variant).
async fn setup(
    config: SupervisorConfig,
    fixture: Option<PathBuf>,
) -> (Arc<Supervisor>, Arc<EventBus>, Fake) {
    use std::os::unix::fs::PermissionsExt;
    let fake = Fake {
        dir: tempfile::tempdir().unwrap(),
    };
    let fixture = fixture.unwrap_or_else(|| adapter_fixtures().join("background_subagent.jsonl"));
    let vars = [
        ("FAKE_CLAUDE_FIXTURE", fixture),
        ("FAKE_CLAUDE_BACKGROUND", "1".into()),
        ("FAKE_CLAUDE_GATE", fake.gate()),
        ("FAKE_CLAUDE_STDIN_CLOSED", fake.stdin_closed()),
        ("FAKE_CLAUDE_BG_LOG", fake.log()),
    ];
    let mut s = String::from("#!/bin/sh\n");
    for (k, v) in vars {
        s.push_str(&format!("export {k}='{}'\n", v.display()));
    }
    s.push_str(&format!(
        "exec '{}' \"$@\"\n",
        adapter_fixtures().join("fake-claude.sh").display()
    ));
    let bin = fake.dir.path().join("claude");
    std::fs::write(&bin, s).unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    let claude: Arc<dyn Adapter> = Arc::new(ClaudeCodeAdapter::new(ClaudeCodeConfig {
        binary: Some(bin),
        kill_grace: Duration::from_millis(300),
    }));
    let config = SupervisorConfig {
        claude_projects_dir: "/nonexistent/subvisor-test-projects".into(),
        ..config
    };
    let store = Store::open_memory().await.unwrap();
    let bus = Arc::new(EventBus::new(store, 4096));
    (
        Supervisor::new(bus.clone(), vec![claude], config),
        bus,
        fake,
    )
}

fn dispatch_params(one_shot: bool) -> DispatchParams {
    DispatchParams {
        prompt: "launch".into(),
        provider: "claude-code".into(),
        model: None,
        cwd: std::env::temp_dir().to_string_lossy().into_owned(),
        context: None,
        worktree: false,
        finish_after_first_result: one_shot,
        resume_session_id: None,
    }
}

async fn wait_for(what: &str, mut cond: impl AsyncFnMut() -> bool) {
    let started = Instant::now();
    while !cond().await {
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "timed out waiting for {what}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

async fn events(bus: &EventBus, id: &str) -> Vec<Event> {
    bus.store().events_after(Some(id), 0, 1000).await.unwrap()
}

async fn count(bus: &EventBus, id: &str, kind: EventKind) -> usize {
    events(bus, id)
        .await
        .iter()
        .filter(|e| e.kind == kind)
        .count()
}

async fn states(bus: &EventBus, id: &str) -> Vec<(AgentState, Option<String>)> {
    events(bus, id)
        .await
        .iter()
        .filter(|e| e.kind == EventKind::State)
        .map(|e| {
            let p: StatePayload = serde_json::from_value(e.payload.clone()).unwrap();
            (p.state, p.reason)
        })
        .collect()
}

fn summary(sup: &Supervisor, id: &str) -> AgentSummary {
    sup.list()
        .into_iter()
        .find(|a| a.agent_id == id)
        .unwrap_or_else(|| panic!("{id} not listed"))
}

/// The first turn is over: the agent is idle, its subagent running.
async fn first_turn_done(sup: &Supervisor, bus: &EventBus, id: &str) {
    wait_for("the first turn", async || {
        count(bus, id, EventKind::TurnCompleted).await == 1
            && sup.state(id) == Some(AgentState::Idle)
    })
    .await;
}

/// Report a hook from Subvisor-run agent `agent` as `subvisor hook` would.
async fn report(sup: &Supervisor, agent: &str, payload: Value) -> HookReportResult {
    let p = HookReportParams {
        event: payload["hook_event_name"].as_str().unwrap().to_string(),
        payload,
        subvisor_agent_id: Some(agent.to_string()),
        claude_pid: None,
        hooks_template: Some(HOOKS_TEMPLATE_VERSION),
    };
    let ctx = RequestCtx {
        conn_closed: CancellationToken::new(),
        approvals_capable: false,
    };
    tokio::time::timeout(Duration::from_secs(2), handle_hook(sup, p, ctx))
        .await
        .expect("hook.report must answer at once")
}

/// A hook of the recorded session, from subagent `claude_id` if given.
fn hook(event: &str, claude_id: Option<&str>, extra: Value) -> Value {
    let mut p = json!({
        "session_id": "88e367b3-7e38-4bbb-bff7-9e833220d280",
        "transcript_path": "/home/dev/.claude/projects/-work/88e367b3-7e38-4bbb-bff7-9e833220d280.jsonl",
        "cwd": "/work",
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

fn bash(call: &str) -> Value {
    json!({"tool_name": "Bash", "tool_input": {"command": "ls"}, "tool_use_id": call})
}

/// A background subagent's handback turn answers no message: the agent stays
/// idle through it and reports the running subagent meanwhile.
#[tokio::test]
async fn handback_turn_leaves_agent_idle() {
    let (sup, bus, fake) = setup(SupervisorConfig::default(), None).await;
    let id = sup.dispatch(dispatch_params(false)).await.unwrap().agent_id;
    first_turn_done(&sup, &bus, &id).await;
    assert_eq!(summary(&sup, &id).running_subagents, 1);
    fake.open_gate();
    wait_for("the handback turn", async || {
        count(&bus, &id, EventKind::TurnCompleted).await == 2
    })
    .await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(sup.state(&id), Some(AgentState::Idle));
    assert_eq!(summary(&sup, &id).running_subagents, 0);
    assert_eq!(sup.finish(&id).await.unwrap(), AgentState::Completed);
    use AgentState::*;
    let got: Vec<AgentState> = states(&bus, &id).await.into_iter().map(|s| s.0).collect();
    assert_eq!(got, vec![Created, Running, Idle, Completed]);
}

/// *Done* while a background subagent runs returns at once and closes stdin
/// only once the background tasks are done; the agent then completes.
#[tokio::test]
async fn finish_waits_for_background_subagents() {
    let (sup, bus, fake) = setup(SupervisorConfig::default(), None).await;
    let id = sup.dispatch(dispatch_params(false)).await.unwrap().agent_id;
    first_turn_done(&sup, &bus, &id).await;
    let asked = Instant::now();
    assert_eq!(sup.finish(&id).await.unwrap(), AgentState::Idle);
    assert!(
        asked.elapsed() < Duration::from_secs(2),
        "{:?}",
        asked.elapsed()
    );
    // Longer than the kill grace: a lingering process would be killed by now.
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert!(!fake.stdin_closed().exists(), "stdin closed early");
    assert_eq!(sup.state(&id), Some(AgentState::Idle));
    fake.open_gate();
    wait_for("completed", async || {
        sup.state(&id) == Some(AgentState::Completed)
    })
    .await;
    assert_eq!(std::fs::read_to_string(fake.log()).unwrap(), "stdin open\n");
    assert!(fake.stdin_closed().exists());
    assert_eq!(count(&bus, &id, EventKind::TurnCompleted).await, 2);
}

/// The idle timeout only starts once the background tasks are done.
#[tokio::test]
async fn idle_timeout_waits_for_background_subagents() {
    let config = SupervisorConfig {
        idle_timeout: Duration::from_millis(200),
        ..SupervisorConfig::default()
    };
    let (sup, bus, fake) = setup(config, None).await;
    let id = sup.dispatch(dispatch_params(false)).await.unwrap().agent_id;
    first_turn_done(&sup, &bus, &id).await;
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(sup.state(&id), Some(AgentState::Idle));
    fake.open_gate();
    wait_for("completed", async || {
        sup.state(&id) == Some(AgentState::Completed)
    })
    .await;
    let last = states(&bus, &id).await.pop().unwrap();
    assert_eq!(last, (AgentState::Completed, Some("idle timeout".into())));
    assert_eq!(std::fs::read_to_string(fake.log()).unwrap(), "stdin open\n");
}

/// `subvisor run` ends after the handback turn, not after the first `result`.
#[tokio::test]
async fn one_shot_run_waits_for_background_subagents() {
    let (sup, bus, fake) = setup(SupervisorConfig::default(), None).await;
    let id = sup.dispatch(dispatch_params(true)).await.unwrap().agent_id;
    wait_for("the first turn", async || {
        count(&bus, &id, EventKind::TurnCompleted).await == 1
    })
    .await;
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert!(!fake.stdin_closed().exists(), "stdin closed early");
    assert!(sup.state(&id).is_some_and(|s| !s.is_terminal()));
    fake.open_gate();
    wait_for("completed", async || {
        sup.state(&id) == Some(AgentState::Completed)
    })
    .await;
    assert_eq!(count(&bus, &id, EventKind::TurnCompleted).await, 2);
}

/// The recorded session's hooks, reported with `SUBVISOR_AGENT_ID`, make the
/// background subagent an agent of the Subvisor-run session. Hooks a Subvisor-run
/// agent's stream already covers leave the session alone.
#[tokio::test]
async fn subvisor_run_subagent_hooks_route_to_subvisor_agent() {
    let (sup, bus, fake) = setup(SupervisorConfig::default(), None).await;
    let id = sup.dispatch(dispatch_params(false)).await.unwrap().agent_id;
    first_turn_done(&sup, &bus, &id).await;
    let text = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/subagents/hooks-background.jsonl"),
    )
    .unwrap();
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let mut payload: Value = serde_json::from_str(line).unwrap();
        payload.as_object_mut().unwrap().remove("_t");
        let r = report(&sup, &id, payload).await;
        assert_eq!((r.output, r.hold), (None, None));
    }
    let sub = summary(&sup, SUB);
    assert_eq!(sub.kind, AgentKind::Subagent);
    assert_eq!(sub.parent_agent_id.as_deref(), Some(id.as_str()));
    assert_eq!(sub.origin, AgentOrigin::Subvisor);
    assert_eq!(sub.title, "Subagent A");
    assert!(sub.background);
    assert_eq!(sub.tool_calls, 3);
    assert_eq!(sub.state, AgentState::Completed);
    assert_eq!(sup.result(SUB).await.unwrap().text, "done A");
    // `Stop`, `UserPromptSubmit` and `SessionEnd` changed nothing.
    assert_eq!(sup.state(&id), Some(AgentState::Idle));
    assert_eq!(count(&bus, &id, EventKind::MessageUser).await, 1);
    fake.open_gate();
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(5), async {
            wait_for("the handback turn", async || {
                count(&bus, &id, EventKind::TurnCompleted).await == 2
            })
            .await;
            sup.finish(&id).await.unwrap()
        })
        .await
        .unwrap(),
        AgentState::Completed
    );
}

/// Hooks naming an agent Subvisor does not run register nothing.
#[tokio::test]
async fn hooks_of_unknown_subvisor_agent_are_ignored() {
    let (sup, _bus, _fake) = setup(SupervisorConfig::default(), None).await;
    report(
        &sup,
        "nope",
        hook("SubagentStart", Some(CLAUDE_SUB), json!({})),
    )
    .await;
    let r = report(
        &sup,
        "nope",
        hook("PreToolUse", Some(CLAUDE_SUB), bash("t1")),
    )
    .await;
    assert_eq!((r.output, r.hold), (None, None));
    assert!(sup.list().is_empty());
}

/// A stream `task_notification` with a status other than `completed` fails
/// its subagent (finding 9c; spec §5.3 Failed row) with `subagent.result
/// {status: "failed"}` (ruling R12); another status is kept in the text.
#[tokio::test]
async fn failed_task_notification_fails_subagent() {
    notification_fails_subagent("failed", "done A").await;
    notification_fails_subagent("killed", "killed: done A").await;
}

async fn notification_fails_subagent(status: &str, text: &str) {
    let fixture = std::fs::read_to_string(adapter_fixtures().join("background_subagent.jsonl"))
        .unwrap()
        .replace(
            r#""task_id":"afd34d4195ba58e55","run_id":"0mxeqshce-9e7b71d8","tool_use_id":"toolu_01Y1JXbRN5TrqSZAiW6imgqF","status":"completed""#,
            &format!(
                r#""task_id":"afd34d4195ba58e55","run_id":"0mxeqshce-9e7b71d8","tool_use_id":"toolu_01Y1JXbRN5TrqSZAiW6imgqF","status":"{status}""#
            ),
        );
    assert!(fixture.contains(&format!(r#""status":"{status}""#)));
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("failed.jsonl");
    std::fs::write(&path, fixture).unwrap();
    let (sup, bus, fake) = setup(SupervisorConfig::default(), Some(path)).await;
    let id = sup.dispatch(dispatch_params(false)).await.unwrap().agent_id;
    first_turn_done(&sup, &bus, &id).await;
    report(
        &sup,
        &id,
        hook("SubagentStart", Some(CLAUDE_SUB), json!({})),
    )
    .await;
    assert_eq!(summary(&sup, SUB).state, AgentState::Running);
    fake.open_gate();
    wait_for("the subagent failed", async || {
        sup.list()
            .iter()
            .any(|a| a.agent_id == SUB && a.state == AgentState::Failed)
    })
    .await;
    let r = sup.result(SUB).await.unwrap();
    assert_eq!((r.status.as_str(), r.text.as_str()), ("failed", text));
    // The session itself is fine.
    wait_for("the handback turn", async || {
        count(&bus, &id, EventKind::TurnCompleted).await == 2
    })
    .await;
    assert_eq!(sup.state(&id), Some(AgentState::Idle));
}

/// Pause All on a Subvisor-run session holds its main thread's and its
/// subagents' next tool calls; Resume All releases them.
#[tokio::test]
async fn pause_all_holds_subvisor_run_main_thread_and_subagents() {
    let (sup, bus, fake) = setup(SupervisorConfig::default(), None).await;
    let id = sup.dispatch(dispatch_params(false)).await.unwrap().agent_id;
    first_turn_done(&sup, &bus, &id).await;
    report(
        &sup,
        &id,
        hook("SubagentStart", Some(CLAUDE_SUB), json!({})),
    )
    .await;
    assert_eq!(sup.pause(&id).await.unwrap(), AgentState::Idle);
    assert!(summary(&sup, &id).pausing);
    assert!(summary(&sup, SUB).pausing);

    let main = report(&sup, &id, hook("PreToolUse", None, bash("t_main"))).await;
    let main = main.hold.expect("main thread not held");
    let sub = report(
        &sup,
        &id,
        hook("PreToolUse", Some(CLAUDE_SUB), bash("t_sub")),
    )
    .await;
    let sub = sub.hold.expect("subagent not held");
    assert_eq!(summary(&sup, SUB).state, AgentState::Paused);

    let waits: Vec<_> = [main, sub]
        .into_iter()
        .map(|h| {
            let sup = sup.clone();
            tokio::spawn(async move { sup.hook_wait(&h, CancellationToken::new()).await })
        })
        .collect();
    sup.resume(&id).await.unwrap();
    for w in waits {
        let r = tokio::time::timeout(Duration::from_secs(1), w)
            .await
            .expect("hold not released")
            .unwrap();
        assert_eq!((r.output, r.hold), (None, None));
    }
    assert_eq!(summary(&sup, SUB).state, AgentState::Running);
    assert!(!summary(&sup, &id).pausing);
    fake.open_gate();
}

/// Stop on a Subvisor-run subagent denies its next tool call; Kill on the
/// session ends it and every subagent still running.
#[tokio::test]
async fn stop_subagent_and_kill_session() {
    let (sup, bus, _fake) = setup(SupervisorConfig::default(), None).await;
    let id = sup.dispatch(dispatch_params(false)).await.unwrap().agent_id;
    first_turn_done(&sup, &bus, &id).await;
    report(
        &sup,
        &id,
        hook("SubagentStart", Some(CLAUDE_SUB), json!({})),
    )
    .await;
    report(
        &sup,
        &id,
        hook("SubagentStart", Some("b2c3d4e5f6a7b8c9d"), json!({})),
    )
    .await;
    sup.stop(SUB).await.unwrap();
    let r = report(&sup, &id, hook("PreToolUse", Some(CLAUDE_SUB), bash("t1"))).await;
    let reason = r.output.expect("no deny")["hookSpecificOutput"]["permissionDecisionReason"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(
        reason.starts_with("Subvisor: the developer stopped this subagent."),
        "{reason}"
    );

    assert_eq!(sup.stop(&id).await.unwrap(), AgentState::Killed);
    for sub in [SUB, "sub_b2c3d4e5f6a7b8c9d"] {
        let last = states(&bus, sub).await.pop().unwrap();
        assert_eq!(
            last,
            (AgentState::Ended, Some("session ended".into())),
            "{sub}"
        );
    }
}

/// A Subvisor-run session's hooks, a sibling subagent's included, are its
/// activity: a quiet subagent is not stale while a sibling works.
#[tokio::test]
async fn sibling_hooks_keep_quiet_subvisor_run_subagent_alive() {
    let config = SupervisorConfig {
        stale_after: Duration::from_millis(300),
        sweep_every: Duration::from_millis(50),
        ..SupervisorConfig::default()
    };
    let (sup, bus, fake) = setup(config, None).await;
    let id = sup.dispatch(dispatch_params(false)).await.unwrap().agent_id;
    first_turn_done(&sup, &bus, &id).await;
    for sub in ["quiet", "busy"] {
        report(&sup, &id, hook("SubagentStart", Some(sub), json!({}))).await;
    }
    for i in 0..14 {
        let call = format!("u{i}");
        report(&sup, &id, hook("PreToolUse", Some("busy"), bash(&call))).await;
        let mut post = bash(&call);
        post["tool_response"] = json!({"stdout": ""});
        report(&sup, &id, hook("PostToolUse", Some("busy"), post)).await;
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(summary(&sup, "sub_quiet").state, AgentState::Running);
    // Once the whole session is silent, it is stale.
    wait_for("quiet ended", async || {
        summary(&sup, "sub_quiet").state == AgentState::Ended
    })
    .await;
    fake.open_gate();
}

/// A permission request from a Subvisor-run agent, waiting for its answer.
fn ask(
    sup: &Arc<Supervisor>,
    agent: &str,
    payload: Value,
) -> tokio::task::JoinHandle<HookReportResult> {
    let (sup, agent) = (sup.clone(), agent.to_string());
    tokio::spawn(async move {
        let p = HookReportParams {
            event: "PermissionRequest".into(),
            payload,
            subvisor_agent_id: Some(agent),
            claude_pid: None,
            hooks_template: Some(HOOKS_TEMPLATE_VERSION),
        };
        let ctx = RequestCtx {
            conn_closed: CancellationToken::new(),
            approvals_capable: true,
        };
        handle_hook(&sup, p, ctx).await
    })
}

fn permission(claude_id: Option<&str>, command: &str) -> Value {
    hook(
        "PermissionRequest",
        claude_id,
        json!({"tool_name": "Bash", "tool_input": {"command": command}}),
    )
}

fn pre_tool(claude_id: Option<&str>, command: &str) -> Value {
    hook(
        "PreToolUse",
        claude_id,
        json!({"tool_name": "Bash", "tool_input": {"command": command}, "tool_use_id": command}),
    )
}

/// The one pending approval, once it is there.
async fn one_pending(sup: &Supervisor) -> subvisor_protocol::rpc::Approval {
    wait_for("an approval", async || sup.approvals().pending().len() == 1).await;
    sup.approvals().pending().remove(0)
}

async fn answered(h: tokio::task::JoinHandle<HookReportResult>) -> Value {
    let r = tokio::time::timeout(Duration::from_secs(2), h)
        .await
        .expect("the request was not answered")
        .unwrap();
    r.output.expect("no decision")["hookSpecificOutput"]["decision"]["behavior"].clone()
}

/// An approval requested inside a Subvisor-run subagent belongs to that
/// subagent (spec §5.3), named by the request's `agent_id` or by its
/// matching `PreToolUse`; the session's state is left alone. Stopping the
/// subagent denies it. The main thread's request is still the session's.
#[tokio::test]
async fn subvisor_run_subagent_approval_belongs_to_subagent() {
    let (sup, bus, fake) = setup(SupervisorConfig::default(), None).await;
    let id = sup
        .dispatch_from(dispatch_params(false), true)
        .await
        .unwrap()
        .agent_id;
    first_turn_done(&sup, &bus, &id).await;
    report(
        &sup,
        &id,
        hook("SubagentStart", Some(CLAUDE_SUB), json!({})),
    )
    .await;

    // Named by `agent_id`.
    report(&sup, &id, pre_tool(Some(CLAUDE_SUB), "ls")).await;
    let h = ask(&sup, &id, permission(Some(CLAUDE_SUB), "ls"));
    let ap = one_pending(&sup).await;
    assert_eq!(
        (ap.agent_id.as_str(), ap.origin),
        (SUB, AgentOrigin::Subvisor)
    );
    assert_eq!(summary(&sup, SUB).pending_approvals, 1);
    assert_eq!(summary(&sup, &id).pending_approvals, 0);
    assert_eq!(sup.state(&id), Some(AgentState::Idle));
    sup.approvals()
        .respond(
            &ap.approval_id,
            subvisor_protocol::ApprovalDecision::Allow,
            None,
        )
        .unwrap();
    assert_eq!(answered(h).await, "allow");

    // Matched by its `PreToolUse`; the main thread made an identical call
    // earlier, the subagent the newest.
    report(&sup, &id, pre_tool(None, "pwd")).await;
    report(&sup, &id, pre_tool(Some(CLAUDE_SUB), "pwd")).await;
    let h = ask(&sup, &id, permission(None, "pwd"));
    let ap = one_pending(&sup).await;
    assert_eq!(ap.agent_id, SUB);
    // Stopping the subagent denies its request at once.
    sup.stop(SUB).await.unwrap();
    assert_eq!(answered(h).await, "deny");
    assert!(sup.approvals().pending().is_empty());

    // The main thread's own request is the session's.
    report(&sup, &id, pre_tool(None, "date")).await;
    let h = ask(&sup, &id, permission(None, "date"));
    let ap = one_pending(&sup).await;
    assert_eq!(ap.agent_id, id);
    sup.approvals()
        .respond(
            &ap.approval_id,
            subvisor_protocol::ApprovalDecision::Deny,
            None,
        )
        .unwrap();
    assert_eq!(answered(h).await, "deny");
    fake.open_gate();
}
