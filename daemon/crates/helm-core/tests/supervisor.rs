use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use helm_adapters::fake::FakeAdapter;
use helm_adapters::{Adapter, AdapterError, RunContext};
use helm_core::bus::EventBus;
use helm_core::supervisor::{Supervisor, SupervisorError};
use helm_protocol::payloads::{ErrorPayload, StatePayload};
use helm_protocol::rpc::{DispatchParams, codes};
use helm_protocol::{AgentState, Event, EventKind};
use helm_store::Store;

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
        ),
        bus,
    )
}

fn params(provider: &str, cwd: String) -> DispatchParams {
    DispatchParams {
        prompt: "hi".into(),
        provider: provider.into(),
        model: None,
        cwd,
        context: None,
        worktree: false,
        finish_after_first_result: false,
        resume_session_id: None,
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
            EventKind::State,
            EventKind::MessageDelta,
            EventKind::MessageDelta,
            EventKind::State
        ]
    );
    assert_eq!(state_of(&evs[0]), AgentState::Created);
    assert_eq!(state_of(&evs[1]), AgentState::Running);
    assert_eq!(state_of(&evs[4]), AgentState::Completed);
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
    for cwd in ["relative/dir", "/definitely/not/a/real/dir/helm"] {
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
    let sup = Supervisor::with_kill_grace(bus.clone(), vec![deaf], grace);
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
    assert_terminal_last(&bus, &r.agent_id, AgentState::Killed).await;
}
