use std::sync::Arc;
use std::time::Duration;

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

async fn setup(ticks: Option<usize>, interval_ms: u64) -> (Arc<Supervisor>, Arc<EventBus>) {
    let store = Store::open_memory().await.unwrap();
    let bus = Arc::new(EventBus::new(store, 1024));
    let fake: Arc<dyn Adapter> = Arc::new(FakeAdapter {
        interval: Duration::from_millis(interval_ms),
        ticks,
    });
    let fail: Arc<dyn Adapter> = Arc::new(FailAdapter);
    (Supervisor::new(bus.clone(), vec![fake, fail]), bus)
}

fn params(provider: &str, cwd: String) -> DispatchParams {
    DispatchParams {
        prompt: "hi".into(),
        provider: provider.into(),
        model: None,
        cwd,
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
