//! Subagents of terminal sessions: Claude Code subagents (started by a
//! session's Agent/Task tool) as agents of their own, driven by hooks that
//! carry `agent_id`, `SubagentStart` and `SubagentStop`.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use helm_core::RequestCtx;
use helm_core::bus::EventBus;
use helm_core::hooks::handle_hook;
use helm_core::supervisor::{Supervisor, SupervisorConfig};
use helm_protocol::payloads::SubagentStartedPayload;
use helm_protocol::rpc::{AgentSummary, HookReportParams, codes};
use helm_protocol::{AgentKind, AgentState, Event, EventKind};
use helm_store::Store;
use serde_json::{Value, json};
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

/// Report one hook payload as `helm hook` would.
async fn report(sup: &Supervisor, payload: Value) -> Option<Value> {
    let event = payload["hook_event_name"].as_str().unwrap().to_string();
    let p = HookReportParams {
        event,
        payload,
        helm_agent_id: None,
        claude_pid: Some(4242),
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
