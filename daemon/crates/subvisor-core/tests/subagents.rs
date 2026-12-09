//! Subagents of terminal sessions: Claude Code subagents (started by a
//! session's Agent/Task tool) as agents of their own, driven by hooks that
//! carry `agent_id`, `SubagentStart` and `SubagentStop`.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use subvisor_core::RequestCtx;
use subvisor_core::bus::EventBus;
use subvisor_core::hooks::handle_hook;
use subvisor_core::supervisor::{Supervisor, SupervisorConfig, reconcile};
use subvisor_protocol::HOOKS_TEMPLATE_VERSION;
use subvisor_protocol::payloads::SubagentStartedPayload;
use subvisor_protocol::rpc::{AgentSummary, HookReportParams, HookReportResult, Settings, codes};
use subvisor_protocol::{AgentKind, AgentState, ApprovalDecision, Event, EventKind};
use subvisor_store::Store;
use tokio_util::sync::CancellationToken;

const SID: &str = "0b9f6c1e-1d4f-4a51-9d3e-7f1b2c3d4e5f";
const AGENT: &str = "term_0b9f6c1e-1d4f-4a51-9d3e-7f1b2c3d4e5f";

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/subagents")
        .join(name)
}

/// A supervisor whose `.meta.json` lookups are confined to `projects`
/// (a directory that does not exist unless a test creates it).
async fn setup(projects: &Path) -> (Arc<Supervisor>, Arc<EventBus>) {
    let store = Store::open_memory().await.unwrap();
    let bus = Arc::new(EventBus::new(store, 4096));
    let config = SupervisorConfig {
        claude_projects_dir: projects.to_path_buf(),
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

/// Report one hook payload as `subvisor hook` would.
async fn report(sup: &Supervisor, payload: Value) -> Option<Value> {
    let event = payload["hook_event_name"].as_str().unwrap().to_string();
    let p = HookReportParams {
        event,
        payload,
        subvisor_agent_id: None,
        claude_pid: Some(4242),
        hooks_template: Some(HOOKS_TEMPLATE_VERSION),
    };
    tokio::time::timeout(Duration::from_secs(2), handle_hook(sup, p, ctx()))
        .await
        .expect("hook must answer quickly")
        .output
}

/// Replay a recorded hook sequence, one payload per line, without `_t`.
async fn replay(sup: &Supervisor, name: &str) {
    let text = std::fs::read_to_string(fixture(name)).unwrap();
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let mut payload: Value = serde_json::from_str(line).unwrap();
        payload.as_object_mut().unwrap().remove("_t");
        report(sup, payload).await;
    }
}

/// A hook payload of session [`SID`] with `transcript_path` and `extra`.
fn hook(event: &str, transcript: &str, extra: Value) -> Value {
    let mut p = json!({
        "session_id": SID,
        "transcript_path": transcript,
        "cwd": "/home/dev/app",
        "permission_mode": "default",
        "hook_event_name": event,
    });
    for (k, v) in extra.as_object().unwrap() {
        p[k] = v.clone();
    }
    p
}

const NO_TRANSCRIPT: &str = "/home/dev/.claude/projects/x/s.jsonl";

fn agent_call(id: &str) -> Value {
    json!({
        "tool_name": "Agent",
        "tool_use_id": id,
        "tool_input": {"description": "Same", "prompt": "Do it", "subagent_type": "general-purpose",
                        "run_in_background": false},
    })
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

async fn started(bus: &EventBus, id: &str) -> SubagentStartedPayload {
    let evs = events(bus, id).await;
    let p = of_kind(&evs, EventKind::SubagentStarted);
    assert_eq!(p.len(), 1, "{id}: {p:?}");
    serde_json::from_value(p[0].clone()).unwrap()
}

fn subagents(list: &[AgentSummary]) -> Vec<&AgentSummary> {
    list.iter()
        .filter(|a| a.kind == AgentKind::Subagent)
        .collect()
}

fn by_title<'a>(list: &'a [AgentSummary], title: &str) -> &'a AgentSummary {
    list.iter()
        .find(|a| a.title == title)
        .unwrap_or_else(|| panic!("no agent titled {title}: {list:?}"))
}

/// Write `<transcript without .jsonl>/subagents/agent-<id>.meta.json`.
fn write_meta(transcript: &Path, claude_id: &str, meta: Value) {
    let dir = transcript.with_extension("").join("subagents");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join(format!("agent-{claude_id}.meta.json")),
        meta.to_string(),
    )
    .unwrap();
}

#[tokio::test]
async fn foreground_fixture_yields_three_subagents() {
    let (sup, bus) = setup(Path::new("/nonexistent/claude/projects")).await;
    replay(&sup, "hooks-foreground.jsonl").await;

    let list = sup.list();
    let sessions: Vec<_> = list
        .iter()
        .filter(|a| a.kind == AgentKind::Session)
        .collect();
    assert_eq!(sessions.len(), 1, "{list:?}");
    let session = sessions[0].agent_id.clone();
    assert_eq!(session, "term_f7901dce-a524-496b-a302-4071fb8a77b9");
    let subs = subagents(&list);
    assert_eq!(subs.len(), 3, "{list:?}");
    for s in &subs {
        assert_eq!(
            s.parent_agent_id.as_deref(),
            Some(session.as_str()),
            "{s:?}"
        );
        assert!(s.agent_id.starts_with("sub_"), "{s:?}");
        assert_eq!(s.subagent_type.as_deref(), Some("general-purpose"), "{s:?}");
        assert!(s.started_at.is_some(), "{s:?}");
    }
    let (a, b, c) = (
        by_title(&list, "Subagent A"),
        by_title(&list, "Subagent B"),
        by_title(&list, "Subagent C"),
    );
    assert_eq!((a.tool_calls, b.tool_calls, c.tool_calls), (3, 3, 2));
    assert_eq!(a.state, AgentState::Completed);
    assert_eq!(b.state, AgentState::Completed);
    assert!(a.result_available && b.result_available && c.result_available);
    assert!(!a.background && !b.background && !c.background);
    assert_eq!(a.agent_id, "sub_a0225e104640e7f68");

    let c_results = of_kind(&events(&bus, &c.agent_id).await, EventKind::SubagentResult);
    assert_eq!(c_results.len(), 1, "{c_results:?}");
    assert!(
        c_results[0]["text"].as_str().unwrap().contains("C-1"),
        "{c_results:?}"
    );
    assert_eq!(c_results[0]["status"], "completed");

    // A subagent's tool calls are logged on it, not on the session. (The
    // session's own Agent call for A has `echo A-1` in its prompt, so only
    // the commands are checked.)
    let session_evs = events(&bus, &session).await;
    let requested = of_kind(&session_evs, EventKind::ToolCallRequested);
    assert!(
        !requested.iter().any(|p| p["args"]["command"]
            .as_str()
            .is_some_and(|c| c.contains("echo A-"))),
        "{requested:?}"
    );
    assert!(
        requested.iter().all(|p| p["tool"] == "Agent"),
        "{requested:?}"
    );
    // The session's own Agent calls still are.
    assert_eq!(
        requested.iter().filter(|p| p["tool"] == "Agent").count(),
        3,
        "{requested:?}"
    );
    let a_requested = of_kind(
        &events(&bus, &a.agent_id).await,
        EventKind::ToolCallRequested,
    );
    assert_eq!(a_requested.len(), 3, "{a_requested:?}");
    assert_eq!(a_requested[0]["args"]["command"], "echo A-1");

    let st = started(&bus, &a.agent_id).await;
    assert_eq!(
        st.tool_use_id.as_deref(),
        Some("toolu_01U1UcUMKYtzJWMAaQGdujGi")
    );
    assert_eq!(st.claude_agent_id, "a0225e104640e7f68");
    assert_eq!(st.session_agent_id, session);
    assert_eq!(st.description, "Subagent A");
}

#[tokio::test]
async fn background_fixture_marks_background() {
    let (sup, bus) = setup(Path::new("/nonexistent/claude/projects")).await;
    replay(&sup, "hooks-background.jsonl").await;

    let list = sup.list();
    let subs = subagents(&list);
    assert_eq!(subs.len(), 1, "{list:?}");
    let s = subs[0];
    assert_eq!(s.agent_id, "sub_afd34d4195ba58e55");
    assert!(s.background, "{s:?}");
    assert_eq!(s.state, AgentState::Completed);
    assert_eq!(s.title, "Subagent A");
    assert_eq!(s.tool_calls, 3);
    assert_eq!(s.current_tool, None);
    let st = started(&bus, &s.agent_id).await;
    assert!(st.background);
    assert_eq!(
        st.tool_use_id.as_deref(),
        Some("toolu_01Y1JXbRN5TrqSZAiW6imgqF")
    );

    let r = sup.result(&s.agent_id).await.unwrap();
    assert_eq!(r.text, "done A");
    assert_eq!(r.status, "completed");
    assert_eq!(
        r.transcript_path.as_deref(),
        Some(
            "/home/dev/.claude/projects/-work/88e367b3-7e38-4bbb-bff7-9e833220d280/subagents/agent-afd34d4195ba58e55.jsonl"
        )
    );
}

#[tokio::test]
async fn late_hook_registers_unknown_subagent() {
    let (sup, bus) = setup(Path::new("/nonexistent/claude/projects")).await;
    report(
        &sup,
        hook(
            "PreToolUse",
            NO_TRANSCRIPT,
            json!({"agent_id": "abc1234def", "agent_type": "Explore", "tool_name": "Bash",
                   "tool_input": {"command": "ls -la"}, "tool_use_id": "u1"}),
        ),
    )
    .await;

    let list = sup.list();
    let s = list
        .iter()
        .find(|a| a.agent_id == "sub_abc1234def")
        .unwrap_or_else(|| panic!("{list:?}"));
    assert_eq!(s.title, "Subagent abc1234");
    assert_eq!(s.tool_calls, 1);
    assert_eq!(s.kind, AgentKind::Subagent);
    assert_eq!(s.state, AgentState::Running);
    assert_eq!(s.parent_agent_id.as_deref(), Some(AGENT));
    assert_eq!(s.subagent_type.as_deref(), Some("Explore"));
    assert_eq!(s.current_tool.as_deref(), Some("Bash ls -la"));
    let session = list.iter().find(|a| a.agent_id == AGENT).unwrap();
    assert_eq!(session.running_subagents, 1);
    assert_eq!(session.state, AgentState::Running);
    assert!(of_kind(&events(&bus, AGENT).await, EventKind::ToolCallRequested).is_empty());
}

#[tokio::test]
async fn parallel_identical_calls_link_by_tool_use_id() {
    let home = tempfile::tempdir().unwrap();
    let projects = home.path().join(".claude/projects");
    let transcript = projects.join("-work").join(format!("{SID}.jsonl"));
    write_meta(
        &transcript,
        "x2",
        json!({"toolUseId": "t2", "description": "Same", "model": "claude-sonnet-5-5"}),
    );
    write_meta(
        &transcript,
        "x1",
        json!({"toolUseId": "t1", "description": "Same"}),
    );
    let (sup, bus) = setup(&projects).await;
    let t = transcript.to_str().unwrap();

    report(&sup, hook("PreToolUse", t, agent_call("t1"))).await;
    report(&sup, hook("PreToolUse", t, agent_call("t2"))).await;
    report(
        &sup,
        hook(
            "SubagentStart",
            t,
            json!({"agent_id": "x2", "agent_type": "general-purpose"}),
        ),
    )
    .await;
    report(
        &sup,
        hook(
            "SubagentStart",
            t,
            json!({"agent_id": "x1", "agent_type": "general-purpose"}),
        ),
    )
    .await;

    let x2 = started(&bus, "sub_x2").await;
    assert_eq!(x2.tool_use_id.as_deref(), Some("t2"));
    assert_eq!(x2.model.as_deref(), Some("claude-sonnet-5-5"));
    assert_eq!(
        started(&bus, "sub_x1").await.tool_use_id.as_deref(),
        Some("t1")
    );
}

#[tokio::test]
async fn meta_outside_claude_projects_is_ignored() {
    let home = tempfile::tempdir().unwrap();
    let projects = home.path().join(".claude/projects");
    std::fs::create_dir_all(&projects).unwrap();
    // A transcript outside the projects directory, and one whose directory
    // is a symlink out of it: neither meta file is read.
    let outside = home.path().join("elsewhere").join(format!("{SID}.jsonl"));
    write_meta(
        &outside,
        "x2",
        json!({"toolUseId": "t2", "description": "Wrong"}),
    );
    let linked = projects.join("-linked").join(format!("{SID}.jsonl"));
    std::fs::create_dir_all(projects.join("-linked")).unwrap();
    std::os::unix::fs::symlink(outside.with_extension(""), linked.with_extension("")).unwrap();
    write_meta(
        &outside,
        "y2",
        json!({"toolUseId": "t2", "description": "Wrong"}),
    );

    for (transcript, claude_id) in [(&outside, "x2"), (&linked, "y2")] {
        let (sup, bus) = setup(&projects).await;
        let t = transcript.to_str().unwrap();
        report(&sup, hook("PreToolUse", t, agent_call("t1"))).await;
        report(&sup, hook("PreToolUse", t, agent_call("t2"))).await;
        report(
            &sup,
            hook("SubagentStart", t, json!({"agent_id": claude_id})),
        )
        .await;
        let sub = format!("sub_{claude_id}");
        let st = started(&bus, &sub).await;
        assert_eq!(st.tool_use_id.as_deref(), Some("t1"), "{transcript:?}");
        assert_eq!(st.description, "Same", "{transcript:?}");
    }
}

#[tokio::test]
async fn agent_result_errors() {
    let (sup, _bus) = setup(Path::new("/nonexistent/claude/projects")).await;
    report(
        &sup,
        hook("SubagentStart", NO_TRANSCRIPT, json!({"agent_id": "r1"})),
    )
    .await;

    let e = sup.result(AGENT).await.unwrap_err();
    assert_eq!(e.rpc_code(), codes::NOT_SUPPORTED_FOR_KIND, "{e}");
    assert_eq!(e.rpc_code(), -32016);
    let e = sup.result("sub_r1").await.unwrap_err();
    assert_eq!(e.rpc_code(), codes::NO_RESULT, "{e}");
    assert_eq!(e.rpc_code(), -32017);
    let e = sup.result("sub_nobody").await.unwrap_err();
    assert_eq!(e.rpc_code(), codes::AGENT_NOT_FOUND, "{e}");
    let e = sup.result("term_nobody").await.unwrap_err();
    assert_eq!(e.rpc_code(), codes::AGENT_NOT_FOUND, "{e}");
}

/// After a restart (a new supervisor over the same log) the result is read
/// back from the store, redacted as stored.
#[tokio::test]
async fn agent_result_read_back_from_store() {
    let (sup, bus) = setup(Path::new("/nonexistent/claude/projects")).await;
    report(
        &sup,
        hook("SubagentStart", NO_TRANSCRIPT, json!({"agent_id": "r1"})),
    )
    .await;
    report(
        &sup,
        hook(
            "SubagentStop",
            NO_TRANSCRIPT,
            json!({"agent_id": "r1", "last_assistant_message": "key sk-ant-api03-abcdefghijk",
                   "agent_transcript_path": "/home/dev/.claude/projects/x/s/subagents/agent-r1.jsonl"}),
        ),
    )
    .await;
    let live = sup.result("sub_r1").await.unwrap();
    assert_eq!(live.text, "key [REDACTED]");

    let restarted = Supervisor::new(bus.clone(), vec![], SupervisorConfig::default());
    let r = restarted.result("sub_r1").await.unwrap();
    assert_eq!(r.text, "key [REDACTED]");
    assert_eq!(r.status, "completed");
    assert_eq!(
        r.transcript_path.as_deref(),
        Some("/home/dev/.claude/projects/x/s/subagents/agent-r1.jsonl")
    );
    // The session is still a session after the restart.
    let e = restarted.result(AGENT).await.unwrap_err();
    assert_eq!(e.rpc_code(), codes::NOT_SUPPORTED_FOR_KIND, "{e}");
}

#[tokio::test]
async fn subagent_stop_for_unknown_subagent_registers_it() {
    let (sup, bus) = setup(Path::new("/nonexistent/claude/projects")).await;
    report(
        &sup,
        hook(
            "SubagentStop",
            NO_TRANSCRIPT,
            json!({"agent_id": "zz99", "last_assistant_message": "ok"}),
        ),
    )
    .await;
    let list = sup.list();
    let s = list.iter().find(|a| a.agent_id == "sub_zz99").unwrap();
    assert_eq!(s.state, AgentState::Completed);
    assert_eq!(s.title, "Subagent zz99");
    let session = list.iter().find(|a| a.agent_id == AGENT).unwrap();
    assert_eq!(session.running_subagents, 0);
    let states: Vec<Value> = of_kind(&events(&bus, "sub_zz99").await, EventKind::State)
        .into_iter()
        .map(|p| p["state"].clone())
        .collect();
    assert_eq!(states, vec![json!("running"), json!("completed")]);
    let kinds: Vec<EventKind> = events(&bus, "sub_zz99")
        .await
        .iter()
        .map(|e| e.kind)
        .collect();
    assert_eq!(
        kinds,
        vec![
            EventKind::State,
            EventKind::SubagentStarted,
            EventKind::SubagentResult,
            EventKind::State
        ]
    );
}

#[tokio::test]
async fn current_tool_is_summarised_redacted_and_cleared() {
    let (sup, _bus) = setup(Path::new("/nonexistent/claude/projects")).await;
    report(
        &sup,
        hook("SubagentStart", NO_TRANSCRIPT, json!({"agent_id": "c1"})),
    )
    .await;
    let long = format!("echo sk-ant-api03-abcdefghijk {}", "x".repeat(200));
    let pre = json!({"agent_id": "c1", "tool_name": "Bash", "tool_input": {"command": long},
                     "tool_use_id": "u1"});
    report(&sup, hook("PreToolUse", NO_TRANSCRIPT, pre.clone())).await;
    let current = |sup: &Supervisor| {
        sup.list()
            .into_iter()
            .find(|a| a.agent_id == "sub_c1")
            .unwrap()
            .current_tool
    };
    let shown = current(&sup).unwrap();
    assert!(shown.starts_with("Bash echo [REDACTED] xxx"), "{shown}");
    assert_eq!(shown.chars().count(), "Bash ".len() + 80, "{shown}");

    let mut post = pre;
    post["tool_response"] = json!({"stdout": "x"});
    report(&sup, hook("PostToolUse", NO_TRANSCRIPT, post)).await;
    assert_eq!(current(&sup), None);

    report(
        &sup,
        hook(
            "PreToolUse",
            NO_TRANSCRIPT,
            json!({"agent_id": "c1", "tool_name": "Read",
              "tool_input": {"file_path": "/a/b.rs"}, "tool_use_id": "u2"}),
        ),
    )
    .await;
    assert_eq!(current(&sup).as_deref(), Some("Read /a/b.rs"));
}

/// Background link when `SubagentStart` comes first, and a nested subagent's
/// parent is the subagent that called Agent.
#[tokio::test]
async fn background_link_after_start_and_nested_parent() {
    let (sup, bus) = setup(Path::new("/nonexistent/claude/projects")).await;
    let mut call = agent_call("t1");
    call["tool_input"]["run_in_background"] = json!(true);
    report(&sup, hook("PreToolUse", NO_TRANSCRIPT, call.clone())).await;
    report(
        &sup,
        hook("SubagentStart", NO_TRANSCRIPT, json!({"agent_id": "bg1"})),
    )
    .await;
    let mut post = call;
    post["tool_response"] = json!({"isAsync": true, "status": "async_launched", "agentId": "bg1"});
    report(&sup, hook("PostToolUse", NO_TRANSCRIPT, post)).await;
    let list = sup.list();
    assert!(
        list.iter()
            .find(|a| a.agent_id == "sub_bg1")
            .unwrap()
            .background
    );

    // bg1 starts a subagent of its own.
    let mut nested = agent_call("t9");
    nested["agent_id"] = json!("bg1");
    report(&sup, hook("PreToolUse", NO_TRANSCRIPT, nested)).await;
    report(
        &sup,
        hook("SubagentStart", NO_TRANSCRIPT, json!({"agent_id": "n1"})),
    )
    .await;
    let st = started(&bus, "sub_n1").await;
    assert_eq!(st.parent_agent_id, "sub_bg1");
    assert_eq!(st.session_agent_id, AGENT);
    assert_eq!(st.tool_use_id.as_deref(), Some("t9"));
    let session = sup
        .list()
        .into_iter()
        .find(|a| a.agent_id == AGENT)
        .unwrap();
    assert_eq!(session.running_subagents, 2);
}

/// A foreground call's `PostToolUse` also carries `agentId`; it is not a
/// background launch. A call that never started a subagent leaves the queue.
#[tokio::test]
async fn foreground_return_is_not_background_and_settles_the_call() {
    let (sup, bus) = setup(Path::new("/nonexistent/claude/projects")).await;
    report(&sup, hook("PreToolUse", NO_TRANSCRIPT, agent_call("t1"))).await;
    report(
        &sup,
        hook("SubagentStart", NO_TRANSCRIPT, json!({"agent_id": "f1"})),
    )
    .await;
    let mut post = agent_call("t1");
    post["tool_response"] = json!({"status": "completed", "agentId": "f1"});
    report(&sup, hook("PostToolUse", NO_TRANSCRIPT, post)).await;
    assert!(
        !sup.list()
            .into_iter()
            .find(|a| a.agent_id == "sub_f1")
            .unwrap()
            .background
    );

    // t2 is denied before it starts anything; t3's subagent must not take it.
    report(&sup, hook("PreToolUse", NO_TRANSCRIPT, agent_call("t2"))).await;
    report(
        &sup,
        hook("PermissionDenied", NO_TRANSCRIPT, agent_call("t2")),
    )
    .await;
    report(&sup, hook("PreToolUse", NO_TRANSCRIPT, agent_call("t3"))).await;
    report(
        &sup,
        hook("SubagentStart", NO_TRANSCRIPT, json!({"agent_id": "f3"})),
    )
    .await;
    assert_eq!(
        started(&bus, "sub_f3").await.tool_use_id.as_deref(),
        Some("t3")
    );
}

/// An `agent_id` that is not a valid id is a main-thread hook.
#[tokio::test]
async fn invalid_agent_id_is_a_main_thread_hook() {
    let (sup, bus) = setup(Path::new("/nonexistent/claude/projects")).await;
    report(
        &sup,
        hook(
            "PreToolUse",
            NO_TRANSCRIPT,
            json!({"agent_id": "../x", "tool_name": "Bash",
              "tool_input": {"command": "ls"}, "tool_use_id": "u1"}),
        ),
    )
    .await;
    assert!(subagents(&sup.list()).is_empty());
    assert_eq!(
        of_kind(&events(&bus, AGENT).await, EventKind::ToolCallRequested).len(),
        1
    );
}

// ---- Lifecycle edges, approvals, handback turns, pause across restart ----

const NO_META: &str = "/nonexistent/claude/projects";

/// Report one hook payload; the whole answer (a hold included).
async fn report_full(sup: &Supervisor, payload: Value) -> HookReportResult {
    report_from(sup, payload, Some(HOOKS_TEMPLATE_VERSION)).await
}

/// [`report_full`] from a hooks template of version `template` (`None`:
/// M1's, which passes none).
async fn report_from(sup: &Supervisor, payload: Value, template: Option<u32>) -> HookReportResult {
    let event = payload["hook_event_name"].as_str().unwrap().to_string();
    let p = HookReportParams {
        event,
        payload,
        subvisor_agent_id: None,
        claude_pid: Some(4242),
        hooks_template: template,
    };
    tokio::time::timeout(Duration::from_secs(2), handle_hook(sup, p, ctx()))
        .await
        .expect("hook must answer quickly")
}

/// A hook of session [`SID`] from subagent `claude_id` (or the main thread).
fn sub_hook(event: &str, claude_id: Option<&str>, extra: Value) -> Value {
    let mut p = hook(event, NO_TRANSCRIPT, extra);
    if let Some(id) = claude_id {
        p["agent_id"] = json!(id);
        p["agent_type"] = json!("general-purpose");
    }
    p
}

fn bash(call: &str) -> Value {
    json!({"tool_name": "Bash", "tool_input": {"command": "ls"}, "tool_use_id": call})
}

fn summary(sup: &Supervisor, id: &str) -> AgentSummary {
    sup.list()
        .into_iter()
        .find(|a| a.agent_id == id)
        .unwrap_or_else(|| panic!("{id} not listed"))
}

/// `(state, reason)` of every `state` event of `id`.
async fn state_events(bus: &EventBus, id: &str) -> Vec<(String, Option<String>)> {
    of_kind(&events(bus, id).await, EventKind::State)
        .into_iter()
        .map(|p| {
            (
                p["state"].as_str().unwrap().to_string(),
                p["reason"].as_str().map(str::to_string),
            )
        })
        .collect()
}

fn no_answer() -> HookReportResult {
    HookReportResult {
        output: None,
        hold: None,
    }
}

async fn eventually(what: &str, mut cond: impl FnMut() -> bool) {
    for _ in 0..400 {
        if cond() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("never happened: {what}");
}

/// Review focus 5: a session's end ends its children, held or not, and a
/// held call's `hook.wait` answers with nothing.
#[tokio::test]
async fn session_end_ends_children_and_releases_holds() {
    let (sup, bus) = setup(Path::new(NO_META)).await;
    report(
        &sup,
        sub_hook("UserPromptSubmit", None, json!({"prompt": "go"})),
    )
    .await;
    report(&sup, sub_hook("SubagentStart", Some("a"), json!({}))).await;
    report(&sup, sub_hook("SubagentStart", Some("b"), json!({}))).await;
    sup.pause("sub_a").await.unwrap();
    let r = report_full(&sup, sub_hook("PreToolUse", Some("a"), bash("u1"))).await;
    let hold = r.hold.clone().unwrap_or_else(|| panic!("no hold: {r:?}"));
    assert_eq!(summary(&sup, "sub_a").state, AgentState::Paused);
    let wait = {
        let sup = sup.clone();
        tokio::spawn(async move { sup.hook_wait(&hold, CancellationToken::new()).await })
    };

    report(
        &sup,
        sub_hook("SessionEnd", None, json!({"reason": "other"})),
    )
    .await;

    let answer = tokio::time::timeout(Duration::from_secs(1), wait)
        .await
        .expect("hook.wait must return when the session ends")
        .unwrap();
    assert_eq!(answer, no_answer());
    for id in ["sub_a", "sub_b"] {
        let s = summary(&sup, id);
        assert_eq!(s.state, AgentState::Ended, "{s:?}");
        assert!(!s.pausing && s.pause_deadline.is_none(), "{s:?}");
        let last = state_events(&bus, id).await.pop().unwrap();
        assert_eq!(last, ("ended".into(), Some("session ended".into())));
    }
    // The pause is closed in the log, so no later restart restores it.
    let released = of_kind(&events(&bus, "sub_a").await, EventKind::PauseReleased);
    assert_eq!(released, vec![json!({"reason": "ended"})]);
    assert_eq!(summary(&sup, AGENT).running_subagents, 0);
}

/// A foreground Agent call that returns while its subagent never stopped:
/// the subagent failed, with the call's output as its result.
#[tokio::test]
async fn foreground_post_without_stop_is_failed() {
    let (sup, bus) = setup(Path::new(NO_META)).await;
    report(&sup, hook("PreToolUse", NO_TRANSCRIPT, agent_call("t1"))).await;
    report(&sup, sub_hook("SubagentStart", Some("f1"), json!({}))).await;
    report(&sup, hook("PreToolUse", NO_TRANSCRIPT, agent_call("t2"))).await;
    report(&sup, sub_hook("SubagentStart", Some("f2"), json!({}))).await;

    // f1's call names it; f2's carries only its tool_use_id.
    let mut post = agent_call("t1");
    post["tool_response"] = json!({"status": "error", "agentId": "f1",
                                   "content": [{"type": "text", "text": "API Error"}]});
    report(&sup, hook("PostToolUse", NO_TRANSCRIPT, post)).await;
    let mut post = agent_call("t2");
    post["tool_response"] = json!("[Request interrupted by user for tool use]");
    report(&sup, hook("PostToolUse", NO_TRANSCRIPT, post)).await;

    for id in ["sub_f1", "sub_f2"] {
        assert_eq!(summary(&sup, id).state, AgentState::Failed);
        let results = of_kind(&events(&bus, id).await, EventKind::SubagentResult);
        assert_eq!(results.len(), 1, "{results:?}");
        assert_eq!(results[0]["status"], "failed");
        assert_eq!(sup.result(id).await.unwrap().status, "failed");
    }
    let f1 = sup.result("sub_f1").await.unwrap().text;
    assert!(f1.contains("API Error"), "{f1}");
    assert_eq!(
        sup.result("sub_f2").await.unwrap().text,
        "[Request interrupted by user for tool use]"
    );

    // A call whose subagent stopped first is a normal return.
    report(&sup, hook("PreToolUse", NO_TRANSCRIPT, agent_call("t3"))).await;
    report(&sup, sub_hook("SubagentStart", Some("f3"), json!({}))).await;
    report(
        &sup,
        sub_hook(
            "SubagentStop",
            Some("f3"),
            json!({"last_assistant_message": "ok"}),
        ),
    )
    .await;
    let mut post = agent_call("t3");
    post["tool_response"] = json!({"status": "completed", "agentId": "f3"});
    report(&sup, hook("PostToolUse", NO_TRANSCRIPT, post)).await;
    assert_eq!(summary(&sup, "sub_f3").state, AgentState::Completed);
    assert_eq!(sup.result("sub_f3").await.unwrap().status, "completed");
}

fn notification(task_id: &str, status: &str, result: &str) -> String {
    format!(
        "<task-notification>\n<task-id>{task_id}</task-id>\n<tool-use-id>t1</tool-use-id>\n\
         <status>{status}</status>\n<summary>Agent \"Bg\" {status}</summary>\n\
         <result>{result}</result>\n</task-notification>"
    )
}

/// A handback whose status is not `completed`, for a subagent that never
/// stopped: failed, with that status.
#[tokio::test]
async fn handback_notification_failed_status() {
    let (sup, bus) = setup(Path::new(NO_META)).await;
    let mut call = agent_call("t1");
    call["tool_input"]["run_in_background"] = json!(true);
    report(&sup, hook("PreToolUse", NO_TRANSCRIPT, call.clone())).await;
    let mut post = call;
    post["tool_response"] = json!({"isAsync": true, "status": "async_launched", "agentId": "bg1"});
    report(&sup, hook("PostToolUse", NO_TRANSCRIPT, post)).await;
    report(&sup, sub_hook("SubagentStart", Some("bg1"), json!({}))).await;
    report(&sup, sub_hook("Stop", None, json!({}))).await;

    let prompt = notification("bg1", "killed", "partial sk-ant-api03-abcdefghijk");
    report(
        &sup,
        sub_hook("UserPromptSubmit", None, json!({"prompt": prompt})),
    )
    .await;

    assert_eq!(summary(&sup, "sub_bg1").state, AgentState::Failed);
    let results = of_kind(&events(&bus, "sub_bg1").await, EventKind::SubagentResult);
    assert_eq!(
        results,
        vec![json!({"text": "partial [REDACTED]", "status": "killed"})]
    );
    let r = sup.result("sub_bg1").await.unwrap();
    assert_eq!(
        (r.text.as_str(), r.status.as_str()),
        ("partial [REDACTED]", "killed")
    );
    let msgs = of_kind(&events(&bus, AGENT).await, EventKind::MessageUser);
    assert_eq!(msgs.last().unwrap()["handback"], "sub_bg1");
}

/// A subagent with neither a hook of its own nor any event of its session
/// for `stale_after` is ended; a held one is not.
#[tokio::test]
async fn stale_subagent_is_ended() {
    let store = Store::open_memory().await.unwrap();
    let bus = Arc::new(EventBus::new(store, 4096));
    let config = SupervisorConfig {
        claude_projects_dir: NO_META.into(),
        stale_after: Duration::from_millis(300),
        sweep_every: Duration::from_millis(50),
        ..SupervisorConfig::default()
    };
    let sup = Supervisor::new(bus.clone(), vec![], config);
    report(
        &sup,
        sub_hook("UserPromptSubmit", None, json!({"prompt": "go"})),
    )
    .await;
    report(&sup, sub_hook("SubagentStart", Some("s1"), json!({}))).await;
    report(&sup, sub_hook("SubagentStart", Some("s2"), json!({}))).await;
    sup.pause("sub_s2").await.unwrap();
    let r = report_full(&sup, sub_hook("PreToolUse", Some("s2"), bash("u1"))).await;
    assert!(r.hold.is_some(), "{r:?}");
    // Not stale yet.
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(summary(&sup, "sub_s1").state, AgentState::Running);

    eventually("s1 ended", || {
        summary(&sup, "sub_s1").state == AgentState::Ended
    })
    .await;
    let last = state_events(&bus, "sub_s1").await.pop().unwrap();
    assert_eq!(last, ("ended".into(), Some("no activity".into())));
    assert_eq!(summary(&sup, "sub_s2").state, AgentState::Paused);
}

#[tokio::test]
async fn nested_subagent_links_to_caller() {
    let (sup, bus) = setup(Path::new(NO_META)).await;
    report(&sup, sub_hook("SubagentStart", Some("p1"), json!({}))).await;
    report(&sup, sub_hook("PreToolUse", Some("p1"), agent_call("t1"))).await;
    report(&sup, sub_hook("SubagentStart", Some("c1"), json!({}))).await;
    assert_eq!(started(&bus, "sub_c1").await.parent_agent_id, "sub_p1");
    assert_eq!(
        summary(&sup, "sub_c1").parent_agent_id.as_deref(),
        Some("sub_p1")
    );
}

/// A permission request matched to a subagent's `PreToolUse` (not the
/// latest one) is that subagent's approval, and does not touch the state of
/// its session, here paused.
#[tokio::test]
async fn subagent_permission_request_belongs_to_subagent() {
    let (sup, bus) = setup(Path::new(NO_META)).await;
    sup.set_settings(Settings {
        terminal_approval_timeout_secs: 30,
        approvals_available: false,
    })
    .await
    .unwrap();
    let _ide = sup.approvals_client_connected();
    report(
        &sup,
        sub_hook("UserPromptSubmit", None, json!({"prompt": "go"})),
    )
    .await;
    // The session's main thread is held.
    sup.pause(AGENT).await.unwrap();
    let r = report_full(&sup, sub_hook("PreToolUse", None, bash("m1"))).await;
    assert!(r.hold.is_some(), "{r:?}");
    assert_eq!(sup.state(AGENT), Some(AgentState::Paused));

    report(&sup, sub_hook("SubagentStart", Some("w1"), json!({}))).await;
    let write = json!({"tool_name": "Write", "tool_use_id": "w-1",
                       "tool_input": {"file_path": "/home/dev/app/a.txt", "content": "hi"}});
    report(&sup, sub_hook("PreToolUse", Some("w1"), write.clone())).await;
    report(&sup, sub_hook("PreToolUse", Some("w1"), bash("w-2"))).await;

    let mut request = write.clone();
    request.as_object_mut().unwrap().remove("tool_use_id");
    request["permission_suggestions"] = json!([]);
    let h = {
        let sup = sup.clone();
        let p = sub_hook("PermissionRequest", Some("w1"), request);
        tokio::spawn(async move { report_full(&sup, p).await })
    };
    eventually("approval pending", || !sup.approvals().pending().is_empty()).await;
    let pending = sup.approvals().pending();
    assert_eq!(pending[0].agent_id, "sub_w1");
    assert_eq!(summary(&sup, "sub_w1").pending_approvals, 1);
    assert_eq!(summary(&sup, AGENT).pending_approvals, 0);
    assert_eq!(sup.state(AGENT), Some(AgentState::Paused));

    sup.approvals()
        .respond(&pending[0].approval_id, ApprovalDecision::Allow, None)
        .unwrap();
    let out = h.await.unwrap().output.unwrap();
    assert_eq!(out["hookSpecificOutput"]["decision"]["behavior"], "allow");
    assert_eq!(sup.state(AGENT), Some(AgentState::Paused));
    assert!(
        of_kind(&events(&bus, "sub_w1").await, EventKind::ApprovalRequested).len() == 1,
        "the approval is logged on the subagent"
    );
    assert!(of_kind(&events(&bus, AGENT).await, EventKind::ApprovalRequested).is_empty());

    // Resuming the session still records `running`.
    sup.resume(AGENT).await.unwrap();
    assert_eq!(sup.state(AGENT), Some(AgentState::Running));
    let states = state_events(&bus, AGENT).await;
    assert_eq!(states.last().unwrap().0, "running");
    assert!(
        !states.iter().any(|(s, _)| s == "awaitingApproval"),
        "{states:?}"
    );
}

#[tokio::test]
async fn handback_prompt_is_labelled() {
    let (sup, bus) = setup(Path::new(NO_META)).await;
    replay(&sup, "hooks-background.jsonl").await;
    let session = "term_88e367b3-7e38-4bbb-bff7-9e833220d280";
    let msgs = of_kind(&events(&bus, session).await, EventKind::MessageUser);
    assert_eq!(msgs.len(), 2, "{msgs:?}");
    assert!(msgs[0].get("handback").is_none(), "{msgs:?}");
    assert_eq!(msgs[1]["handback"], "sub_afd34d4195ba58e55");
    let title = summary(&sup, session).title;
    assert!(title.starts_with("Launch one subagent"), "{title}");
    // A completed handback changes nothing on the subagent.
    assert_eq!(
        summary(&sup, "sub_afd34d4195ba58e55").state,
        AgentState::Completed
    );
}

/// An in-process restart over the same database: a pause requested before
/// it holds the subagent's first tool call after it, with the same deadline.
#[tokio::test]
async fn pause_survives_restart() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("subvisor.db");
    let config = || SupervisorConfig {
        claude_projects_dir: NO_META.into(),
        ..SupervisorConfig::default()
    };
    let deadline = {
        let bus = Arc::new(
            EventBus::open(Store::open(&db).await.unwrap(), 4096)
                .await
                .unwrap(),
        );
        let sup = Supervisor::new(bus.clone(), vec![], config());
        report(
            &sup,
            sub_hook("UserPromptSubmit", None, json!({"prompt": "go"})),
        )
        .await;
        report(&sup, sub_hook("SubagentStart", Some("x"), json!({}))).await;
        sup.pause("sub_x").await.unwrap();
        let requested = of_kind(&events(&bus, "sub_x").await, EventKind::PauseRequested);
        requested[0]["deadline"].as_str().unwrap().to_string()
    };

    let bus = Arc::new(
        EventBus::open(Store::open(&db).await.unwrap(), 4096)
            .await
            .unwrap(),
    );
    let sup = Supervisor::new(bus.clone(), vec![], config());
    let mut pauses = bus.store().unreleased_pauses().await.unwrap();
    assert_eq!(pauses, vec![("sub_x".to_string(), deadline.clone())]);
    // A pause whose deadline has passed is ignored.
    pauses.push(("sub_y".into(), "2000-01-01T00:00:00.000Z".into()));
    sup.restore_pauses(pauses);
    let ended = reconcile(&bus).await.unwrap();
    assert!(ended.contains(&"sub_x".to_string()), "{ended:?}");
    let last = state_events(&bus, "sub_x").await.pop().unwrap();
    assert_eq!(last, ("ended".into(), Some("daemon restarted".into())));

    let r = report_full(&sup, sub_hook("PreToolUse", Some("x"), bash("u1"))).await;
    assert!(r.hold.is_some(), "{r:?}");
    let s = summary(&sup, "sub_x");
    assert_eq!(s.state, AgentState::Paused);
    assert_eq!(s.pause_deadline.as_deref(), Some(deadline.as_str()));
    let r = report_full(&sup, sub_hook("PreToolUse", Some("y"), bash("u2"))).await;
    assert_eq!(r, no_answer());
}

/// A main-thread Agent call that never returned (rejected at the terminal
/// prompt, or the turn interrupted) is forgotten at the turn's `Stop`, and
/// every pending call of a session at its end.
#[tokio::test]
async fn stale_agent_calls_are_cleared() {
    let (sup, bus) = setup(Path::new(NO_META)).await;
    report(&sup, hook("PreToolUse", NO_TRANSCRIPT, agent_call("t1"))).await;
    report(&sup, sub_hook("Stop", None, json!({}))).await;
    report(&sup, hook("PreToolUse", NO_TRANSCRIPT, agent_call("t2"))).await;
    report(&sup, sub_hook("SubagentStart", Some("s2"), json!({}))).await;
    assert_eq!(
        started(&bus, "sub_s2").await.tool_use_id.as_deref(),
        Some("t2")
    );

    report(&sup, hook("PreToolUse", NO_TRANSCRIPT, agent_call("t3"))).await;
    let mut bg = agent_call("t4");
    bg["tool_input"]["run_in_background"] = json!(true);
    report(&sup, hook("PreToolUse", NO_TRANSCRIPT, bg.clone())).await;
    bg["tool_response"] = json!({"isAsync": true, "status": "async_launched", "agentId": "s4"});
    report(&sup, hook("PostToolUse", NO_TRANSCRIPT, bg)).await;
    report(
        &sup,
        sub_hook("SessionEnd", None, json!({"reason": "other"})),
    )
    .await;
    report(
        &sup,
        sub_hook("SessionStart", None, json!({"source": "resume"})),
    )
    .await;
    report(&sup, hook("PreToolUse", NO_TRANSCRIPT, agent_call("t5"))).await;
    report(&sup, sub_hook("SubagentStart", Some("s5"), json!({}))).await;
    assert_eq!(
        started(&bus, "sub_s5").await.tool_use_id.as_deref(),
        Some("t5")
    );
    // The background launch of the ended session is gone too.
    report(&sup, sub_hook("SubagentStart", Some("s4"), json!({}))).await;
    let s4 = started(&bus, "sub_s4").await;
    assert_eq!(s4.tool_use_id, None);
    assert!(!s4.background);
}

/// Claude may continue a subagent after its `SubagentStop`: it stays
/// completed, its calls are still logged on it, and its next stop publishes
/// a newer result.
#[tokio::test]
async fn subagent_continued_after_stop_gets_a_new_result() {
    let (sup, bus) = setup(Path::new(NO_META)).await;
    report(&sup, sub_hook("SubagentStart", Some("r1"), json!({}))).await;
    report(
        &sup,
        sub_hook(
            "SubagentStop",
            Some("r1"),
            json!({"last_assistant_message": "first"}),
        ),
    )
    .await;
    report(&sup, sub_hook("PreToolUse", Some("r1"), bash("u1"))).await;
    report(
        &sup,
        sub_hook(
            "SubagentStop",
            Some("r1"),
            json!({"last_assistant_message": "second"}),
        ),
    )
    .await;
    let evs = events(&bus, "sub_r1").await;
    let texts: Vec<Value> = of_kind(&evs, EventKind::SubagentResult)
        .into_iter()
        .map(|p| p["text"].clone())
        .collect();
    assert_eq!(texts, vec![json!("first"), json!("second")]);
    assert_eq!(of_kind(&evs, EventKind::ToolCallRequested).len(), 1);
    assert_eq!(
        state_events(&bus, "sub_r1").await,
        vec![("running".into(), None), ("completed".into(), None)]
    );
    assert_eq!(summary(&sup, "sub_r1").state, AgentState::Completed);
    assert_eq!(sup.result("sub_r1").await.unwrap().text, "second");
}

/// A supervisor whose stale sweep ends subagents silent for 300 ms.
async fn stale_setup() -> (Arc<Supervisor>, Arc<EventBus>) {
    let store = Store::open_memory().await.unwrap();
    let bus = Arc::new(EventBus::new(store, 4096));
    let config = SupervisorConfig {
        claude_projects_dir: NO_META.into(),
        stale_after: Duration::from_millis(300),
        sweep_every: Duration::from_millis(50),
        ..SupervisorConfig::default()
    };
    (Supervisor::new(bus.clone(), vec![], config), bus)
}

/// A running session with subagents `sub_<id>` for each of `ids`.
async fn stale_session(sup: &Supervisor, ids: &[&str]) {
    report(
        sup,
        sub_hook("UserPromptSubmit", None, json!({"prompt": "go"})),
    )
    .await;
    for id in ids {
        report(sup, sub_hook("SubagentStart", Some(id), json!({}))).await;
    }
}

/// Hooks of one subagent are activity of its session: a quiet sibling (e.g.
/// a parent waiting on its nested subagent) is not stale meanwhile.
#[tokio::test]
async fn sibling_hooks_keep_quiet_sibling_alive() {
    let (sup, _bus) = stale_setup().await;
    stale_session(&sup, &["quiet", "busy"]).await;
    for i in 0..14 {
        let call = format!("u{i}");
        report(&sup, sub_hook("PreToolUse", Some("busy"), bash(&call))).await;
        let mut post = bash(&call);
        post["tool_response"] = json!({"stdout": ""});
        report(&sup, sub_hook("PostToolUse", Some("busy"), post)).await;
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(summary(&sup, "sub_quiet").state, AgentState::Running);
    // Once the whole session is silent, it is stale.
    eventually("quiet ended", || {
        summary(&sup, "sub_quiet").state == AgentState::Ended
    })
    .await;
}

/// A subagent the developer is pausing is not stale: it is waiting to be held.
#[tokio::test]
async fn pausing_subagent_is_not_swept() {
    let (sup, _bus) = stale_setup().await;
    stale_session(&sup, &["p1", "other"]).await;
    sup.pause("sub_p1").await.unwrap();
    eventually("other ended", || {
        summary(&sup, "sub_other").state == AgentState::Ended
    })
    .await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    let p1 = summary(&sup, "sub_p1");
    assert_eq!(p1.state, AgentState::Running, "{p1:?}");
    assert!(p1.pausing, "{p1:?}");
    // Its next call still holds.
    let r = report_full(&sup, sub_hook("PreToolUse", Some("p1"), bash("u1"))).await;
    assert!(r.hold.is_some(), "{r:?}");
}

/// A subagent with an approval waiting in Subvisor is not stale.
#[tokio::test]
async fn subagent_with_pending_approval_is_not_swept() {
    let (sup, _bus) = stale_setup().await;
    sup.set_settings(Settings {
        terminal_approval_timeout_secs: 30,
        approvals_available: false,
    })
    .await
    .unwrap();
    let _ide = sup.approvals_client_connected();
    stale_session(&sup, &["a1", "other"]).await;
    let write = json!({"tool_name": "Write", "tool_use_id": "w-1",
                       "tool_input": {"file_path": "/home/dev/app/a.txt", "content": "hi"}});
    report(&sup, sub_hook("PreToolUse", Some("a1"), write.clone())).await;
    let mut request = write;
    request.as_object_mut().unwrap().remove("tool_use_id");
    let h = {
        let sup = sup.clone();
        let p = sub_hook("PermissionRequest", Some("a1"), request);
        tokio::spawn(async move { report_full(&sup, p).await })
    };
    eventually("approval pending", || !sup.approvals().pending().is_empty()).await;
    eventually("other ended", || {
        summary(&sup, "sub_other").state == AgentState::Ended
    })
    .await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(summary(&sup, "sub_a1").state, AgentState::Running);
    let pending = sup.approvals().pending();
    sup.approvals()
        .respond(&pending[0].approval_id, ApprovalDecision::Allow, None)
        .unwrap();
    h.await.unwrap();
}

/// Ruling R17 (spec §6): a session that loaded M1's template (no template
/// version, no `SubagentStart`/`SubagentStop`) is handled as in M1, although
/// Claude Code tags its subagents' hooks with `agent_id`: no subagents, its
/// subagents' tool calls on the session, and a foreground subagent whose
/// `SubagentStop` never comes is not marked failed.
#[tokio::test]
async fn legacy_session_is_handled_as_in_m1() {
    let (sup, bus) = setup(Path::new(NO_META)).await;
    let text = std::fs::read_to_string(fixture("hooks-foreground.jsonl")).unwrap();
    let mut pre_tools = 0;
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let mut payload: Value = serde_json::from_str(line).unwrap();
        payload.as_object_mut().unwrap().remove("_t");
        let event = payload["hook_event_name"].as_str().unwrap();
        if event.starts_with("Subagent") {
            continue;
        }
        if event == "PreToolUse" {
            pre_tools += 1;
        }
        assert_eq!(report_from(&sup, payload, None).await, no_answer());
    }
    let list = sup.list();
    assert!(subagents(&list).is_empty(), "{list:?}");
    assert_eq!(list.len(), 1, "{list:?}");
    let session = &list[0];
    assert_eq!(session.running_subagents, 0);
    assert_ne!(session.state, AgentState::Failed);
    let session_evs = events(&bus, &session.agent_id).await;
    let requested = of_kind(&session_evs, EventKind::ToolCallRequested);
    assert_eq!(requested.len(), pre_tools, "{requested:?}");
    assert!(
        requested.iter().any(|p| p["args"]["command"] == "echo A-1"),
        "{requested:?}"
    );
    assert!(
        of_kind(&session_evs, EventKind::SubagentStarted).is_empty()
            && of_kind(&session_evs, EventKind::SubagentResult).is_empty()
    );
    assert!(events(&bus, "sub_a0225e104640e7f68").await.is_empty());
}

/// Spec §5.3: once the main thread's turn is over, a session whose
/// background subagent still works stays idle (`waiting on 1 subagent`)
/// until the handback turn, however many tool calls the subagent makes.
#[tokio::test]
async fn idle_session_stays_idle_while_its_background_subagent_works() {
    let (sup, _bus) = setup(Path::new(NO_META)).await;
    let session = "term_88e367b3-7e38-4bbb-bff7-9e833220d280";
    let text = std::fs::read_to_string(fixture("hooks-background.jsonl")).unwrap();
    let mut idle_since_stop = false;
    let mut checked = 0;
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let mut payload: Value = serde_json::from_str(line).unwrap();
        payload.as_object_mut().unwrap().remove("_t");
        let event = payload["hook_event_name"].as_str().unwrap().to_string();
        let prompt = payload["prompt"].as_str().unwrap_or_default().to_string();
        let from_subagent = payload.get("agent_id").is_some();
        if event == "UserPromptSubmit" && prompt.starts_with("<task-notification>") {
            break;
        }
        report(&sup, payload).await;
        if event == "Stop" {
            idle_since_stop = true;
        }
        if idle_since_stop {
            let s = summary(&sup, session);
            assert_eq!(s.state, AgentState::Idle, "after {event}");
            if from_subagent && event.ends_with("ToolUse") {
                assert_eq!(s.running_subagents, 1, "after {event}");
                checked += 1;
            }
        }
    }
    assert_eq!(checked, 6, "the subagent's three calls, each Pre and Post");
}

/// A session first heard of through a subagent's hook (e.g. the daemon started
/// mid-turn) is working.
#[tokio::test]
async fn session_first_seen_in_a_subagent_hook_is_running() {
    let (sup, _bus) = setup(Path::new(NO_META)).await;
    report(&sup, sub_hook("PreToolUse", Some("x1"), bash("x-1"))).await;
    assert_eq!(sup.state(AGENT), Some(AgentState::Running));
    assert_eq!(summary(&sup, "sub_x1").state, AgentState::Running);
}

/// A subagent carries its session's repository root, so a client filtering
/// by project shows it with its session (here a session in a subdirectory
/// of the repository).
#[tokio::test]
async fn subagent_has_its_sessions_repo_root() {
    let repo = tempfile::tempdir().unwrap();
    let ok = std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(repo.path())
        .status()
        .unwrap()
        .success();
    assert!(ok, "git init");
    let app = repo.path().join("app");
    std::fs::create_dir(&app).unwrap();
    let cwd = json!({"cwd": app.to_str().unwrap(), "prompt": "go"});
    let (sup, _bus) = setup(Path::new(NO_META)).await;
    report(&sup, sub_hook("UserPromptSubmit", None, cwd.clone())).await;
    report(&sup, sub_hook("SubagentStart", Some("x1"), cwd)).await;
    let session = summary(&sup, AGENT);
    assert!(session.repo_root.is_some(), "{session:?}");
    let sub = summary(&sup, "sub_x1");
    assert_eq!(sub.repo_root, session.repo_root);
    assert_eq!(sub.cwd, session.cwd);
}

/// Spec §5.4: the session-only methods on a subagent are
/// `NOT_SUPPORTED_FOR_KIND`, not `AGENT_NOT_FOUND`.
#[tokio::test]
async fn session_only_methods_on_a_subagent_are_not_supported_for_kind() {
    let (sup, _bus) = setup(Path::new(NO_META)).await;
    report(
        &sup,
        sub_hook("UserPromptSubmit", None, json!({"prompt": "go"})),
    )
    .await;
    report(&sup, sub_hook("SubagentStart", Some("x1"), json!({}))).await;
    let id = "sub_x1";
    let errors = [
        (
            "inject",
            sup.inject(id, "hi").await.map(|_| ()).unwrap_err(),
        ),
        ("finish", sup.finish(id).await.map(|_| ()).unwrap_err()),
        ("kill", sup.kill(id).await.map(|_| ()).unwrap_err()),
        (
            "endSession",
            sup.end_session(id).await.map(|_| ()).unwrap_err(),
        ),
        (
            "takeOver",
            sup.take_over(id, None).await.map(|_| ()).unwrap_err(),
        ),
    ];
    for (method, e) in errors {
        assert_eq!(e.rpc_code(), codes::NOT_SUPPORTED_FOR_KIND, "{method}: {e}");
        assert_eq!(e.to_string(), "not supported for subagent-kind agents");
    }
    // An unknown id is still not found.
    let e = sup.inject("sub_nobody", "hi").await.unwrap_err();
    assert_eq!(e.rpc_code(), codes::AGENT_NOT_FOUND, "{e}");
    assert_eq!(summary(&sup, id).state, AgentState::Running);
}
