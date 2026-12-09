use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use subvisor_adapters::claude_code::{ClaudeCodeAdapter, ClaudeCodeConfig};
use subvisor_adapters::fake::FakeAdapter;
use subvisor_adapters::{Adapter, AdapterError, RunContext};
use subvisor_core::bus::EventBus;
use subvisor_core::supervisor::{Supervisor, SupervisorConfig, SupervisorError};
use subvisor_protocol::payloads::{ErrorPayload, StatePayload};
use subvisor_protocol::rpc::{
    Diagnostic, DispatchContext, DispatchParams, InjectDelivery, Selection, codes,
};
use subvisor_protocol::{AgentState, Event, EventKind};
use subvisor_store::Store;

struct FailAdapter;

#[async_trait]
impl Adapter for FailAdapter {
    fn provider(&self) -> &'static str {
        "failing"
    }
    async fn run(&self, _ctx: RunContext) -> Result<(), AdapterError> {
        Err(AdapterError::Unavailable("x".into()))
    }
}

struct PanicAdapter;

#[async_trait]
impl Adapter for PanicAdapter {
    fn provider(&self) -> &'static str {
        "panicking"
    }
    async fn run(&self, _ctx: RunContext) -> Result<(), AdapterError> {
        panic!("boom");
    }
}

/// Ignores cancel for ~300 ms, emitting an event during teardown, then
/// returns `Err(Cancelled)`.
struct SlowStopAdapter;

#[async_trait]
impl Adapter for SlowStopAdapter {
    fn provider(&self) -> &'static str {
        "slowstop"
    }
    async fn run(&self, ctx: RunContext) -> Result<(), AdapterError> {
        ctx.cancel.cancelled().await;
        tokio::time::sleep(Duration::from_millis(150)).await;
        ctx.sink
            .emit(
                EventKind::MessageDelta,
                serde_json::json!({"text": "bye"}),
                None,
            )
            .await?;
        tokio::time::sleep(Duration::from_millis(150)).await;
        Err(AdapterError::Cancelled)
    }
}

/// Ignores cancel and completes successfully 200 ms later.
struct StubbornOkAdapter;

#[async_trait]
impl Adapter for StubbornOkAdapter {
    fn provider(&self) -> &'static str {
        "stubborn"
    }
    async fn run(&self, _ctx: RunContext) -> Result<(), AdapterError> {
        tokio::time::sleep(Duration::from_millis(200)).await;
        Ok(())
    }
}

async fn setup(ticks: Option<usize>, interval_ms: u64) -> (Arc<Supervisor>, Arc<EventBus>) {
    let store = Store::open_memory().await.unwrap();
    let bus = Arc::new(EventBus::new(store, 1024));
    let fake: Arc<dyn Adapter> = Arc::new(FakeAdapter {
        interval: Duration::from_millis(interval_ms),
        ticks,
    });
    let fail: Arc<dyn Adapter> = Arc::new(FailAdapter);
    (
        Supervisor::new(
            bus.clone(),
            vec![
                fake,
                fail,
                Arc::new(PanicAdapter),
                Arc::new(SlowStopAdapter),
                Arc::new(StubbornOkAdapter),
            ],
            SupervisorConfig::default(),
        ),
        bus,
    )
}

/// One-shot dispatch (`subvisor run` semantics): the agent ends after its first result.
fn params(provider: &str, cwd: String) -> DispatchParams {
    DispatchParams {
        prompt: "hi".into(),
        provider: provider.into(),
        model: None,
        cwd,
        context: None,
        worktree: false,
        finish_after_first_result: true,
        resume_session_id: None,
    }
}

/// A conversation: the agent stays alive between turns until finished.
fn conversation(provider: &str) -> DispatchParams {
    DispatchParams {
        finish_after_first_result: false,
        ..params(provider, tmp())
    }
}

fn tmp() -> String {
    std::env::temp_dir().to_string_lossy().into_owned()
}

async fn wait_terminal(sup: &Supervisor, id: &str) -> AgentState {
    for _ in 0..500 {
        if let Some(s) = sup.state(id)
            && s.is_terminal()
        {
            return s;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("agent {id} never reached a terminal state");
}

async fn events(bus: &EventBus, id: &str) -> Vec<Event> {
    bus.store().events_after(Some(id), 0, 1000).await.unwrap()
}

fn state_of(e: &Event) -> AgentState {
    serde_json::from_value::<StatePayload>(e.payload.clone())
        .unwrap()
        .state
}

#[tokio::test]
async fn dispatch_runs_to_completion() {
    let (sup, bus) = setup(Some(2), 5).await;
    let r = sup.dispatch(params("fake", tmp())).await.unwrap();
    assert!(r.agent_id.starts_with("ag_") && r.task_id.starts_with("tk_"));
    assert_eq!(
        wait_terminal(&sup, &r.agent_id).await,
        AgentState::Completed
    );
    let evs = events(&bus, &r.agent_id).await;
    let kinds: Vec<EventKind> = evs.iter().map(|e| e.kind).collect();
    assert_eq!(
        kinds,
        vec![
            EventKind::State,
            EventKind::MessageUser,
            EventKind::State,
            EventKind::MessageDelta,
            EventKind::MessageDelta,
            EventKind::TurnCompleted,
            EventKind::State
        ]
    );
    assert_eq!(state_of(&evs[0]), AgentState::Created);
    assert_eq!(evs[1].payload, serde_json::json!({"text": "hi"}));
    assert_eq!(state_of(&evs[2]), AgentState::Running);
    // A one-shot agent never shows as idle.
    assert_eq!(state_of(&evs[6]), AgentState::Completed);
    assert_eq!(evs[0].task_id.as_deref(), Some(r.task_id.as_str()));
    assert_eq!(evs[0].provider, "fake");
}

#[tokio::test]
async fn kill_running_agent_persists_killed_once() {
    let (sup, bus) = setup(None, 5).await;
    let r = sup.dispatch(params("fake", tmp())).await.unwrap();
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(sup.kill(&r.agent_id).await.unwrap(), AgentState::Killed);
    assert!(matches!(
        sup.kill(&r.agent_id).await,
        Err(SupervisorError::AgentNotRunning(AgentState::Killed))
    ));
    assert_eq!(sup.state(&r.agent_id), Some(AgentState::Killed));
    let terminals = events(&bus, &r.agent_id)
        .await
        .iter()
        .filter(|e| e.kind == EventKind::State && state_of(e).is_terminal())
        .count();
    assert_eq!(terminals, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kill_vs_complete_race_has_one_terminal_state() {
    let (sup, bus) = setup(Some(1), 1).await;
    for _ in 0..50 {
        let r = sup.dispatch(params("fake", tmp())).await.unwrap();
        let _ = sup.kill(&r.agent_id).await;
        wait_terminal(&sup, &r.agent_id).await;
        // Let any losing finish() settle.
        tokio::time::sleep(Duration::from_millis(15)).await;
        let terminals = events(&bus, &r.agent_id)
            .await
            .iter()
            .filter(|e| e.kind == EventKind::State && state_of(e).is_terminal())
            .count();
        assert_eq!(terminals, 1, "agent {}", r.agent_id);
        let last = events(&bus, &r.agent_id).await.pop().unwrap();
        assert!(
            last.kind == EventKind::State && state_of(&last).is_terminal(),
            "terminal state must be last event for {}",
            r.agent_id
        );
    }
}

#[tokio::test]
async fn unknown_provider_rejected() {
    let (sup, _) = setup(Some(1), 1).await;
    let e = sup.dispatch(params("nope", tmp())).await.unwrap_err();
    assert!(matches!(e, SupervisorError::UnknownProvider(ref p) if p == "nope"));
    assert_eq!(e.rpc_code(), codes::UNKNOWN_PROVIDER);
}

#[tokio::test]
async fn invalid_model_rejected() {
    let (sup, _) = setup(Some(1), 1).await;
    for model in ["", "--bare", "-x", "opus 4", "a;b", "m\n", "$(id)"] {
        let mut p = params("fake", tmp());
        p.model = Some(model.into());
        let e = sup.dispatch(p).await.unwrap_err();
        assert!(matches!(e, SupervisorError::InvalidParams(_)), "{model:?}");
        assert_eq!(e.rpc_code(), codes::INVALID_PARAMS);
    }
    for model in ["opus", "claude-opus-4-5", "us.anthropic.x:1/y@z"] {
        let mut p = params("fake", tmp());
        p.model = Some(model.into());
        sup.dispatch(p).await.unwrap();
    }
}

#[tokio::test]
async fn relative_or_missing_cwd_rejected() {
    let (sup, _) = setup(Some(1), 1).await;
    for cwd in ["relative/dir", "/definitely/not/a/real/dir/subvisor"] {
        let e = sup.dispatch(params("fake", cwd.into())).await.unwrap_err();
        assert!(matches!(e, SupervisorError::InvalidCwd(_)), "{cwd}");
        assert_eq!(e.rpc_code(), codes::INVALID_CWD);
    }
}

#[tokio::test]
async fn kill_unknown_agent_is_not_found() {
    let (sup, _) = setup(Some(1), 1).await;
    let e = sup.kill("ag_missing").await.unwrap_err();
    assert!(matches!(e, SupervisorError::AgentNotFound(_)));
    assert_eq!(e.rpc_code(), codes::AGENT_NOT_FOUND);
}

#[tokio::test]
async fn adapter_error_marks_failed_with_error_event() {
    let (sup, bus) = setup(Some(1), 1).await;
    let r = sup.dispatch(params("failing", tmp())).await.unwrap();
    assert_eq!(wait_terminal(&sup, &r.agent_id).await, AgentState::Failed);
    let evs = events(&bus, &r.agent_id).await;
    let n = evs.len();
    assert_eq!(evs[n - 2].kind, EventKind::Error);
    let err: ErrorPayload = serde_json::from_value(evs[n - 2].payload.clone()).unwrap();
    assert_eq!(err.code.as_deref(), Some("unavailable"));
    assert_eq!(err.message, "x");
    assert_eq!(evs[n - 1].kind, EventKind::State);
    assert_eq!(state_of(&evs[n - 1]), AgentState::Failed);
}

#[tokio::test]
async fn shutdown_kills_all_running_agents() {
    let (sup, _) = setup(None, 5).await;
    let a = sup.dispatch(params("fake", tmp())).await.unwrap();
    let b = sup.dispatch(params("fake", tmp())).await.unwrap();
    sup.shutdown().await;
    assert_eq!(sup.state(&a.agent_id), Some(AgentState::Killed));
    assert_eq!(sup.state(&b.agent_id), Some(AgentState::Killed));
}

async fn assert_terminal_last(bus: &EventBus, id: &str, expect: AgentState) {
    let evs = events(bus, id).await;
    let terminals: Vec<_> = evs
        .iter()
        .filter(|e| e.kind == EventKind::State && state_of(e).is_terminal())
        .collect();
    assert_eq!(terminals.len(), 1);
    assert_eq!(state_of(terminals[0]), expect);
    assert_eq!(
        terminals[0].seq,
        evs.last().unwrap().seq,
        "terminal not last"
    );
}

#[tokio::test]
async fn adapter_panic_marks_failed_with_internal_error() {
    let (sup, bus) = setup(None, 1).await;
    let r = sup.dispatch(params("panicking", tmp())).await.unwrap();
    assert_eq!(wait_terminal(&sup, &r.agent_id).await, AgentState::Failed);
    let evs = events(&bus, &r.agent_id).await;
    let n = evs.len();
    assert_eq!(evs[n - 2].kind, EventKind::Error);
    let err: ErrorPayload = serde_json::from_value(evs[n - 2].payload.clone()).unwrap();
    assert_eq!(err.code.as_deref(), Some("internal"));
    assert_terminal_last(&bus, &r.agent_id, AgentState::Failed).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn double_concurrent_kill_waits_for_teardown() {
    let (sup, bus) = setup(None, 1).await;
    let r = sup.dispatch(params("slowstop", tmp())).await.unwrap();
    tokio::time::sleep(Duration::from_millis(30)).await;
    let (s1, s2) = (sup.clone(), sup.clone());
    let (id1, id2) = (r.agent_id.clone(), r.agent_id.clone());
    let k1 = tokio::spawn(async move { s1.kill(&id1).await });
    tokio::time::sleep(Duration::from_millis(20)).await;
    let k2 = tokio::spawn(async move { s2.kill(&id2).await });
    let (a, b) = (k1.await.unwrap(), k2.await.unwrap());
    assert!(matches!(a, Ok(AgentState::Killed)));
    assert!(matches!(b, Ok(AgentState::Killed)));
    // Both returned only after teardown: the teardown event is persisted
    // before the terminal state, which is the last event.
    let evs = events(&bus, &r.agent_id).await;
    assert!(evs.iter().any(|e| e.kind == EventKind::MessageDelta));
    assert_terminal_last(&bus, &r.agent_id, AgentState::Killed).await;
}

#[tokio::test]
async fn shutdown_during_kill_waits_for_teardown() {
    let (sup, bus) = setup(None, 1).await;
    let r = sup.dispatch(params("slowstop", tmp())).await.unwrap();
    tokio::time::sleep(Duration::from_millis(30)).await;
    let s1 = sup.clone();
    let id = r.agent_id.clone();
    let k = tokio::spawn(async move { s1.kill(&id).await });
    tokio::time::sleep(Duration::from_millis(20)).await;
    sup.shutdown().await;
    assert_eq!(sup.state(&r.agent_id), Some(AgentState::Killed));
    assert_terminal_last(&bus, &r.agent_id, AgentState::Killed).await;
    let _ = k.await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kill_immediately_after_dispatch_leaves_terminal_last() {
    let (sup, bus) = setup(None, 1).await;
    for _ in 0..30 {
        let r = sup.dispatch(params("fake", tmp())).await.unwrap();
        assert!(matches!(
            sup.kill(&r.agent_id).await,
            Ok(AgentState::Killed)
        ));
        tokio::time::sleep(Duration::from_millis(5)).await;
        assert_terminal_last(&bus, &r.agent_id, AgentState::Killed).await;
    }
}

#[tokio::test]
async fn kill_returns_actual_state_when_completion_wins() {
    let (sup, bus) = setup(None, 1).await;
    let r = sup.dispatch(params("stubborn", tmp())).await.unwrap();
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(sup.kill(&r.agent_id).await.unwrap(), AgentState::Completed);
    assert_terminal_last(&bus, &r.agent_id, AgentState::Completed).await;
    // Already terminal on entry -> AgentNotRunning.
    assert!(matches!(
        sup.kill(&r.agent_id).await,
        Err(SupervisorError::AgentNotRunning(AgentState::Completed))
    ));
}

/// Ignores cancel and never returns; records when its future is dropped
/// (i.e. the adapter task was aborted).
struct DeafAdapter {
    dropped: Arc<AtomicBool>,
}

struct SetOnDrop(Arc<AtomicBool>);

impl Drop for SetOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

#[async_trait]
impl Adapter for DeafAdapter {
    fn provider(&self) -> &'static str {
        "deaf"
    }
    async fn run(&self, _ctx: RunContext) -> Result<(), AdapterError> {
        let _flag = SetOnDrop(self.dropped.clone());
        std::future::pending::<()>().await;
        Ok(())
    }
}

#[tokio::test]
async fn dropped_kill_still_aborts_deaf_adapter() {
    let store = Store::open_memory().await.unwrap();
    let bus = Arc::new(EventBus::new(store, 1024));
    let dropped = Arc::new(AtomicBool::new(false));
    let deaf: Arc<dyn Adapter> = Arc::new(DeafAdapter {
        dropped: dropped.clone(),
    });
    let grace = Duration::from_millis(300);
    let sup =
        Supervisor::with_kill_grace(bus.clone(), vec![deaf], SupervisorConfig::default(), grace);
    let r = sup.dispatch(params("deaf", tmp())).await.unwrap();
    tokio::time::sleep(Duration::from_millis(20)).await;

    // The caller goes away mid-wait (e.g. its connection closed).
    let started = Instant::now();
    let _ = tokio::time::timeout(Duration::from_millis(100), sup.kill(&r.agent_id)).await;

    assert_eq!(wait_terminal(&sup, &r.agent_id).await, AgentState::Killed);
    assert!(
        started.elapsed() < grace + Duration::from_secs(1),
        "terminal state took {:?}",
        started.elapsed()
    );
    for _ in 0..100 {
        if dropped.load(Ordering::SeqCst) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(dropped.load(Ordering::SeqCst), "adapter was never aborted");
    // That only the adapter task (not the agent task) is aborted is covered by
    // the unit test `supervisor::tests::timed_out_teardown_keeps_the_terminal_publish`.
    assert_terminal_last(&bus, &r.agent_id, AgentState::Killed).await;
}

// ---- Conversations (Subvisor-run agents) driven through the fake `claude` CLI ----

fn fixtures() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../subvisor-adapters/tests/fixtures/claude_code")
        .canonicalize()
        .unwrap()
}

/// A `claude` wrapper exporting `vars` and exec'ing the shared fake CLI.
fn fake_claude(dir: &std::path::Path, vars: &[(&str, String)]) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let mut s = String::from("#!/bin/sh\n");
    for (k, v) in vars {
        s.push_str(&format!("export {k}='{}'\n", v.replace('\'', "'\\''")));
    }
    s.push_str(&format!(
        "exec '{}' \"$@\"\n",
        fixtures().join("fake-claude.sh").display()
    ));
    let p = dir.join("claude");
    std::fs::write(&p, s).unwrap();
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    p
}

/// A supervisor whose `claude-code` adapter runs the fake CLI in conversation mode.
async fn conversation_sup(
    dir: &std::path::Path,
    extra: &[(&str, String)],
    config: SupervisorConfig,
) -> (Arc<Supervisor>, Arc<EventBus>) {
    let mut vars = vec![
        (
            "FAKE_CLAUDE_FIXTURE",
            fixtures().join("text_only.jsonl").display().to_string(),
        ),
        ("FAKE_CLAUDE_CONVERSATION", "1".to_string()),
    ];
    vars.extend(extra.iter().cloned());
    let bin = fake_claude(dir, &vars);
    let claude: Arc<dyn Adapter> = Arc::new(ClaudeCodeAdapter::new(ClaudeCodeConfig {
        binary: Some(bin),
        kill_grace: Duration::from_secs(1),
    }));
    let store = Store::open_memory().await.unwrap();
    let bus = Arc::new(EventBus::new(store, 1024));
    (Supervisor::new(bus.clone(), vec![claude], config), bus)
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

async fn count(bus: &EventBus, id: &str, kind: EventKind) -> usize {
    events(bus, id)
        .await
        .iter()
        .filter(|e| e.kind == kind)
        .count()
}

#[cfg(unix)]
#[tokio::test]
async fn conversation_two_turns() {
    let d = tempfile::tempdir().unwrap();
    let stdin = d.path().join("stdin.txt");
    let (sup, bus) = conversation_sup(
        d.path(),
        &[("FAKE_CLAUDE_STDIN_OUT", stdin.display().to_string())],
        SupervisorConfig::default(),
    )
    .await;
    let id = sup
        .dispatch(conversation("claude-code"))
        .await
        .unwrap()
        .agent_id;
    wait_for("first turn", async || {
        sup.state(&id) == Some(AgentState::Idle)
    })
    .await;
    assert_eq!(count(&bus, &id, EventKind::TurnCompleted).await, 1);

    assert_eq!(
        sup.inject(&id, "second").await.unwrap(),
        InjectDelivery::Now
    );
    wait_for("second turn", async || {
        count(&bus, &id, EventKind::TurnCompleted).await == 2
            && sup.state(&id) == Some(AgentState::Idle)
    })
    .await;
    assert_eq!(sup.finish(&id).await.unwrap(), AgentState::Completed);
    assert_eq!(sup.state(&id), Some(AgentState::Completed));

    let lines: Vec<String> = std::fs::read_to_string(&stdin)
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect();
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert!(lines[1].contains("\"content\":\"second\""), "{lines:?}");

    let evs = events(&bus, &id).await;
    let at = |kind: EventKind, nth: usize| {
        evs.iter()
            .enumerate()
            .filter(|(_, e)| e.kind == kind)
            .nth(nth)
            .map(|(i, _)| i)
            .unwrap_or_else(|| panic!("no {kind:?} #{nth}: {evs:?}"))
    };
    let second_msg = at(EventKind::MessageUser, 1);
    assert_eq!(
        evs[second_msg].payload,
        serde_json::json!({"text": "second"})
    );
    assert!(at(EventKind::TurnCompleted, 0) < second_msg);
    assert!(second_msg < at(EventKind::TurnCompleted, 1));
    let states: Vec<AgentState> = evs
        .iter()
        .filter(|e| e.kind == EventKind::State)
        .map(state_of)
        .collect();
    use AgentState::*;
    assert_eq!(
        states,
        vec![Created, Running, Idle, Running, Idle, Completed],
        "{evs:?}"
    );
    assert_terminal_last(&bus, &id, Completed).await;
}

/// Claude Code 2.1.336 folds a message injected mid-turn into the current turn
/// (one `result` for both, ADR-0003 finding 4b): the agent still goes idle
/// after that turn instead of waiting forever for a second result.
#[cfg(unix)]
#[tokio::test]
async fn inject_during_merged_turn_goes_idle() {
    let d = tempfile::tempdir().unwrap();
    let stdin = d.path().join("stdin.txt");
    let (sup, bus) = conversation_sup(
        d.path(),
        &[
            (
                "FAKE_CLAUDE_FIXTURE",
                fixtures().join("tool_use.jsonl").display().to_string(),
            ),
            ("FAKE_CLAUDE_MERGE", "1".to_string()),
            ("FAKE_CLAUDE_STDIN_OUT", stdin.display().to_string()),
        ],
        SupervisorConfig::default(),
    )
    .await;
    let id = sup
        .dispatch(conversation("claude-code"))
        .await
        .unwrap()
        .agent_id;
    // Mid-turn: the tool call has completed, the turn has not.
    wait_for("tool call", async || {
        count(&bus, &id, EventKind::ToolCallCompleted).await == 1
    })
    .await;
    assert_eq!(sup.state(&id), Some(AgentState::Running));
    assert_eq!(
        sup.inject(&id, "reply done").await.unwrap(),
        InjectDelivery::Now
    );
    wait_for("idle after the merged turn", async || {
        sup.state(&id) == Some(AgentState::Idle)
    })
    .await;
    assert_eq!(count(&bus, &id, EventKind::TurnCompleted).await, 1);
    assert_eq!(count(&bus, &id, EventKind::MessageUser).await, 2);
    assert_eq!(sup.finish(&id).await.unwrap(), AgentState::Completed);
    let lines = std::fs::read_to_string(&stdin).unwrap();
    assert_eq!(lines.lines().count(), 2, "{lines}");
    let states: Vec<AgentState> = events(&bus, &id)
        .await
        .iter()
        .filter(|e| e.kind == EventKind::State)
        .map(state_of)
        .collect();
    use AgentState::*;
    assert_eq!(states, vec![Created, Running, Idle, Completed]);
    assert_terminal_last(&bus, &id, Completed).await;
}

#[cfg(unix)]
#[tokio::test]
async fn finish_after_first_result_closes_stdin() {
    let d = tempfile::tempdir().unwrap();
    let (sup, bus) = conversation_sup(d.path(), &[], SupervisorConfig::default()).await;
    let id = sup
        .dispatch(params("claude-code", tmp()))
        .await
        .unwrap()
        .agent_id;
    assert_eq!(wait_terminal(&sup, &id).await, AgentState::Completed);
    // Never offered for more messages.
    let idle = events(&bus, &id)
        .await
        .iter()
        .any(|e| e.kind == EventKind::State && state_of(e) == AgentState::Idle);
    assert!(!idle);
}

#[cfg(unix)]
#[tokio::test]
async fn idle_timeout_finishes_agent() {
    let d = tempfile::tempdir().unwrap();
    let config = SupervisorConfig {
        idle_timeout: Duration::from_millis(200),
        ..SupervisorConfig::default()
    };
    let (sup, bus) = conversation_sup(d.path(), &[], config).await;
    let id = sup
        .dispatch(conversation("claude-code"))
        .await
        .unwrap()
        .agent_id;
    wait_for("idle", async || sup.state(&id) == Some(AgentState::Idle)).await;
    let idle_at = Instant::now();
    wait_for("completed", async || {
        sup.state(&id) == Some(AgentState::Completed)
    })
    .await;
    assert!(
        idle_at.elapsed() < Duration::from_secs(1),
        "{:?}",
        idle_at.elapsed()
    );
    let last = events(&bus, &id).await.pop().unwrap();
    let p: StatePayload = serde_json::from_value(last.payload).unwrap();
    assert_eq!(p.state, AgentState::Completed);
    assert_eq!(p.reason.as_deref(), Some("idle timeout"));
}

#[tokio::test]
async fn idle_timer_restarts_on_message() {
    let store = Store::open_memory().await.unwrap();
    let bus = Arc::new(EventBus::new(store, 1024));
    let fake: Arc<dyn Adapter> = Arc::new(FakeAdapter {
        interval: Duration::from_millis(1),
        ticks: Some(1),
    });
    let config = SupervisorConfig {
        idle_timeout: Duration::from_secs(1),
        ..SupervisorConfig::default()
    };
    let sup = Supervisor::new(bus, vec![fake], config);
    let id = sup.dispatch(conversation("fake")).await.unwrap().agent_id;
    wait_for("idle", async || sup.state(&id) == Some(AgentState::Idle)).await;
    tokio::time::sleep(Duration::from_millis(600)).await;
    sup.inject(&id, "again").await.unwrap();
    wait_for("idle again", async || {
        sup.state(&id) == Some(AgentState::Idle)
    })
    .await;
    // 1.2 s after the first idle but only ~0.6 s after the second: still alive.
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(sup.state(&id), Some(AgentState::Idle));
    assert_eq!(wait_terminal(&sup, &id).await, AgentState::Completed);
}

#[tokio::test]
async fn dispatch_rejected_while_shutting_down() {
    let (sup, _) = setup(None, 5).await;
    let a = sup.dispatch(params("fake", tmp())).await.unwrap();
    sup.shutdown().await;
    assert_eq!(sup.state(&a.agent_id), Some(AgentState::Killed));
    let e = sup.dispatch(params("fake", tmp())).await.unwrap_err();
    assert_eq!(e.rpc_code(), codes::INTERNAL_ERROR);
    assert_eq!(e.to_string(), "daemon is shutting down");
}

#[tokio::test]
async fn inject_and_finish_errors() {
    let (sup, _) = setup(Some(1), 1).await;
    let e = sup.inject("ag_missing", "x").await.unwrap_err();
    assert_eq!(e.rpc_code(), codes::AGENT_NOT_FOUND);
    let e = sup.finish("ag_missing").await.unwrap_err();
    assert_eq!(e.rpc_code(), codes::AGENT_NOT_FOUND);

    let id = sup.dispatch(params("fake", tmp())).await.unwrap().agent_id;
    assert_eq!(wait_terminal(&sup, &id).await, AgentState::Completed);
    let e = sup.inject(&id, "late").await.unwrap_err();
    assert_eq!(e.rpc_code(), codes::AGENT_NOT_RUNNING);
    let e = sup.finish(&id).await.unwrap_err();
    assert_eq!(e.rpc_code(), codes::AGENT_NOT_RUNNING);
}

/// Claude Code queues a message sent mid-turn, so a running Subvisor agent accepts it.
#[tokio::test]
async fn inject_while_running_is_delivered_now() {
    let (sup, bus) = setup(None, 5).await;
    let id = sup.dispatch(conversation("fake")).await.unwrap().agent_id;
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(sup.inject(&id, "more").await.unwrap(), InjectDelivery::Now);
    assert_eq!(sup.state(&id), Some(AgentState::Running));
    assert_eq!(count(&bus, &id, EventKind::MessageUser).await, 2);
    sup.kill(&id).await.unwrap();
}

#[tokio::test]
async fn list_summarizes_agents_and_last_seq() {
    let (sup, bus) = setup(Some(1), 1).await;
    let mut p = conversation("fake");
    p.prompt = "x".repeat(100);
    let id = sup.dispatch(p).await.unwrap().agent_id;
    wait_for("idle", async || sup.state(&id) == Some(AgentState::Idle)).await;
    let list = sup.list();
    assert_eq!(list.len(), 1);
    let a = &list[0];
    assert_eq!(a.agent_id, id);
    assert_eq!(a.state, AgentState::Idle);
    assert_eq!(a.origin, subvisor_protocol::AgentOrigin::Subvisor);
    assert_eq!(a.title, "x".repeat(80));
    assert_eq!(a.cwd, tmp());
    assert!(!a.has_pid);
    assert_eq!((a.pending_approvals, a.queued_messages), (0, 0));
    assert!(a.repo_root.is_none() && a.branch.is_none() && a.worktree_path.is_none());
    let evs = events(&bus, &id).await;
    let last = evs.last().unwrap();
    assert_eq!(
        a.last_activity,
        last.ts.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
    );
    assert_eq!(sup.last_seq(), last.seq);
    sup.finish(&id).await.unwrap();
}

#[tokio::test]
async fn list_title_is_redacted() {
    let (sup, _) = setup(Some(1), 1).await;
    let mut p = params("fake", tmp());
    p.prompt = "use sk-ant-api03-abcdefghijk please".into();
    let id = sup.dispatch(p).await.unwrap().agent_id;
    let a = sup.list().into_iter().find(|a| a.agent_id == id).unwrap();
    assert_eq!(a.title, "use [REDACTED] please");
}

#[tokio::test]
async fn invalid_resume_session_id_rejected() {
    let (sup, _) = setup(Some(1), 1).await;
    for bad in ["", "--bare", "a b", "x;y"] {
        let mut p = params("fake", tmp());
        p.resume_session_id = Some(bad.into());
        let e = sup.dispatch(p).await.unwrap_err();
        assert_eq!(e.rpc_code(), codes::INVALID_PARAMS, "{bad:?}");
    }
    let mut p = params("fake", tmp());
    p.resume_session_id = Some("0b9c7e7a-1f2d-4c1e-9a55-3f0c2d7e8a11".into());
    sup.dispatch(p).await.unwrap();
}

/// `subvisor serve`'s `--enable-fake` adapter runs an endless first turn (`ticks: None`);
/// a message must still be answered and `finish` must complete the agent.
#[tokio::test]
async fn endless_fake_answers_inject_and_finishes() {
    let (sup, bus) = setup(None, 5).await;
    let id = sup.dispatch(conversation("fake")).await.unwrap().agent_id;
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(sup.inject(&id, "x").await.unwrap(), InjectDelivery::Now);
    wait_for("idle", async || sup.state(&id) == Some(AgentState::Idle)).await;
    assert_eq!(count(&bus, &id, EventKind::TurnCompleted).await, 2);
    assert_eq!(sup.finish(&id).await.unwrap(), AgentState::Completed);
    assert_terminal_last(&bus, &id, AgentState::Completed).await;
}

/// The CLI dying between turns is a failure with the stderr tail, even though
/// the previous turn succeeded.
#[cfg(unix)]
#[tokio::test]
async fn cli_exit_mid_conversation_is_failed() {
    let d = tempfile::tempdir().unwrap();
    let (sup, bus) = conversation_sup(
        d.path(),
        &[
            ("FAKE_CLAUDE_EXIT_AFTER_TURNS", "1".to_string()),
            ("FAKE_CLAUDE_EXIT", "3".to_string()),
            ("FAKE_CLAUDE_STDERR", "crashed".to_string()),
        ],
        SupervisorConfig::default(),
    )
    .await;
    let id = sup
        .dispatch(conversation("claude-code"))
        .await
        .unwrap()
        .agent_id;
    assert_eq!(wait_terminal(&sup, &id).await, AgentState::Failed);
    let evs = events(&bus, &id).await;
    let err = evs
        .iter()
        .find(|e| e.kind == EventKind::Error)
        .unwrap_or_else(|| panic!("no error event: {evs:?}"));
    let err: ErrorPayload = serde_json::from_value(err.payload.clone()).unwrap();
    assert_eq!(err.code.as_deref(), Some("process"));
    assert!(err.message.contains("crashed"), "{}", err.message);
    assert_terminal_last(&bus, &id, AgentState::Failed).await;
}

/// Answers the first turn at once; on `Finish` takes 400 ms to wrap up.
struct SlowFinishAdapter;

#[async_trait]
impl Adapter for SlowFinishAdapter {
    fn provider(&self) -> &'static str {
        "slowfinish"
    }
    async fn run(&self, mut ctx: RunContext) -> Result<(), AdapterError> {
        ctx.sink
            .emit(
                EventKind::TurnCompleted,
                serde_json::json!({"ok": true, "subtype": "success"}),
                None,
            )
            .await?;
        ctx.inbox.recv().await;
        tokio::time::sleep(Duration::from_millis(400)).await;
        Ok(())
    }
}

/// An idle timer that fires while a user `finish` is still in progress must
/// not relabel it as an idle timeout.
#[tokio::test]
async fn idle_timer_does_not_override_user_finish() {
    let store = Store::open_memory().await.unwrap();
    let bus = Arc::new(EventBus::new(store, 1024));
    let config = SupervisorConfig {
        idle_timeout: Duration::from_millis(200),
        ..SupervisorConfig::default()
    };
    let sup = Supervisor::new(bus.clone(), vec![Arc::new(SlowFinishAdapter)], config);
    let id = sup
        .dispatch(conversation("slowfinish"))
        .await
        .unwrap()
        .agent_id;
    wait_for("idle", async || sup.state(&id) == Some(AgentState::Idle)).await;
    assert_eq!(sup.finish(&id).await.unwrap(), AgentState::Completed);
    let last = events(&bus, &id).await.pop().unwrap();
    let p: StatePayload = serde_json::from_value(last.payload).unwrap();
    assert_eq!(p.state, AgentState::Completed);
    assert_eq!(p.reason, None);
}

// ---- Worktrees ----

fn git_in(dir: &std::path::Path, args: &[&str]) {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.name=test",
            "-c",
            "user.email=test@example.invalid",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
}

fn temp_repo() -> tempfile::TempDir {
    let d = tempfile::tempdir().unwrap();
    git_in(d.path(), &["init", "-q", "-b", "main"]);
    std::fs::write(d.path().join("a.txt"), "a").unwrap();
    git_in(d.path(), &["add", "."]);
    git_in(d.path(), &["commit", "-q", "-m", "init"]);
    d
}

#[cfg(unix)]
#[tokio::test]
async fn dispatch_with_worktree_runs_in_worktree() {
    let repo = temp_repo();
    let d = tempfile::tempdir().unwrap();
    let pwd = d.path().join("pwd.txt");
    let (sup, _bus) = conversation_sup(
        d.path(),
        &[("FAKE_CLAUDE_PWD_OUT", pwd.display().to_string())],
        SupervisorConfig::default(),
    )
    .await;
    let mut p = conversation("claude-code");
    p.cwd = repo.path().canonicalize().unwrap().display().to_string();
    p.worktree = true;
    let id = sup.dispatch(p).await.unwrap().agent_id;
    wait_for("first turn", async || {
        sup.state(&id) == Some(AgentState::Idle)
    })
    .await;
    let root = repo.path().canonicalize().unwrap();
    let wt = root.join(".subvisor/worktrees").join(&id);
    let ran_in = std::fs::read_to_string(&pwd).unwrap();
    assert_eq!(
        std::path::Path::new(ran_in.trim()).canonicalize().unwrap(),
        wt.canonicalize().unwrap()
    );
    let a = sup.list().into_iter().find(|a| a.agent_id == id).unwrap();
    assert_eq!(a.branch.as_deref(), Some(format!("subvisor/{id}").as_str()));
    assert_eq!(
        a.worktree_path.as_deref(),
        Some(wt.display().to_string().as_str())
    );
    assert_eq!(
        a.repo_root.as_deref(),
        Some(root.display().to_string().as_str())
    );

    // Still active: removal is refused.
    let e = sup.remove_worktree(&id, false).await.unwrap_err();
    assert_eq!(e.rpc_code(), codes::INVALID_PARAMS);
    assert!(e.to_string().contains("agent still active"));

    sup.kill(&id).await.unwrap();
    wait_terminal(&sup, &id).await;
    std::fs::write(wt.join("dirty.txt"), "x").unwrap();
    let e = sup.remove_worktree(&id, false).await.unwrap_err();
    assert_eq!(e.rpc_code(), codes::WORKTREE_ERROR);
    assert_eq!(
        e.data(),
        Some(serde_json::json!({"changedFiles": ["dirty.txt"]}))
    );
    sup.remove_worktree(&id, true).await.unwrap();
    assert!(!wt.exists());
}

#[tokio::test]
async fn dispatch_with_worktree_outside_repo_is_not_a_repo() {
    let (sup, _bus) = setup(Some(1), 1).await;
    let d = tempfile::tempdir().unwrap();
    let mut p = params(
        "fake",
        d.path().canonicalize().unwrap().display().to_string(),
    );
    p.worktree = true;
    let e = sup.dispatch(p).await.unwrap_err();
    assert_eq!(e.rpc_code(), codes::NOT_A_REPO);
}

/// `task.dispatch.context` reaches Claude as an `<ide-context>` block in the
/// first stdin message, and `message.user` records exactly that text.
#[cfg(unix)]
#[tokio::test]
async fn dispatch_context_reaches_agent_first_message() {
    let d = tempfile::tempdir().unwrap();
    let stdin = d.path().join("stdin.txt");
    let (sup, bus) = conversation_sup(
        d.path(),
        &[("FAKE_CLAUDE_STDIN_OUT", stdin.display().to_string())],
        SupervisorConfig::default(),
    )
    .await;
    let mut p = conversation("claude-code");
    p.prompt = "fix it".into();
    p.context = Some(DispatchContext {
        file: Some("app/src/Main.kt".into()),
        branch: Some("feature/x".into()),
        selection: Some(Selection {
            start_line: 3,
            end_line: 4,
            text: "val a = 1".into(),
        }),
        diagnostics: vec![Diagnostic {
            severity: "error".into(),
            line: 4,
            message: "Unresolved reference: c".into(),
        }],
    });
    let id = sup.dispatch(p).await.unwrap().agent_id;
    wait_for("first turn", async || {
        sup.state(&id) == Some(AgentState::Idle)
    })
    .await;
    let first = std::fs::read_to_string(&stdin)
        .unwrap()
        .lines()
        .next()
        .unwrap()
        .to_string();
    let content = serde_json::from_str::<serde_json::Value>(&first).unwrap()["message"]["content"]
        .as_str()
        .unwrap()
        .to_string();
    for needle in [
        "fix it\n\n<ide-context>\n",
        "File: app/src/Main.kt\n",
        "Branch: feature/x\n",
        "Selection (lines 3-4):\n```\nval a = 1\n```\n",
        "- error line 4: Unresolved reference: c\n</ide-context>",
    ] {
        assert!(content.contains(needle), "{needle:?} not in {content:?}");
    }
    let evs = events(&bus, &id).await;
    let user = evs
        .iter()
        .find(|e| e.kind == EventKind::MessageUser)
        .unwrap();
    assert_eq!(user.payload["text"].as_str().unwrap(), content);
    sup.finish(&id).await.unwrap();
}
