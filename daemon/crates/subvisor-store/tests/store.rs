use serde_json::json;
use subvisor_protocol::{EventKind, Usage};
use subvisor_store::{EventDraft, Store};

fn draft(agent: &str) -> EventDraft {
    EventDraft {
        agent_id: agent.into(),
        task_id: None,
        provider: "test".into(),
        model: None,
        kind: EventKind::SessionStarted,
        payload: json!({}),
        usage: None,
    }
}

#[tokio::test]
async fn append_assigns_increasing_seq() {
    let store = Store::open_memory().await.unwrap();
    let mut seqs = vec![];
    for _ in 0..3 {
        let e = store.append(draft("A")).await.unwrap();
        assert_eq!(e.v, 1);
        seqs.push(e.seq);
    }
    assert_eq!(seqs, vec![1, 2, 3]);
}

#[tokio::test]
async fn events_after_filters_by_agent_and_seq() {
    let store = Store::open_memory().await.unwrap();
    for a in ["A", "B", "A", "B", "A"] {
        store.append(draft(a)).await.unwrap();
    }
    let got = store.events_after(Some("A"), 1, 100).await.unwrap();
    let seqs: Vec<u64> = got.iter().map(|e| e.seq).collect();
    assert_eq!(seqs, vec![3, 5]);
    assert!(got.iter().all(|e| e.agent_id == "A"));
    let all = store.events_after(None, 0, 100).await.unwrap();
    assert_eq!(all.len(), 5);
}

#[tokio::test]
async fn events_after_respects_limit() {
    let store = Store::open_memory().await.unwrap();
    for _ in 0..5 {
        store.append(draft("A")).await.unwrap();
    }
    let got = store.events_after(Some("A"), 0, 2).await.unwrap();
    assert_eq!(got.iter().map(|e| e.seq).collect::<Vec<_>>(), vec![1, 2]);
}

#[tokio::test]
async fn round_trips_payload_and_usage() {
    let store = Store::open_memory().await.unwrap();
    let mut d = draft("A");
    d.kind = EventKind::ToolCallRequested;
    d.task_id = Some("t1".into());
    d.payload = json!({"tool": "bash", "args": {"cmd": "ls"}});
    d.usage = Some(Usage::default());
    let written = store.append(d).await.unwrap();
    let read = store.events_after(Some("A"), 0, 10).await.unwrap();
    assert_eq!(read, vec![written.clone()]);
    assert_eq!(written.model, None);
    assert!(written.usage.is_some());
}

#[tokio::test]
async fn persists_across_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("subvisor.db");
    {
        let store = Store::open(&path).await.unwrap();
        store.append(draft("A")).await.unwrap();
    }
    let store = Store::open(&path).await.unwrap();
    let got = store.events_after(None, 0, 10).await.unwrap();
    assert_eq!(got.len(), 1);
    let next = store.append(draft("A")).await.unwrap();
    assert_eq!(next.seq, 2);
}

#[cfg(unix)]
#[tokio::test]
async fn db_file_is_0600() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("subvisor.db");
    let store = Store::open(&path).await.unwrap();
    store.append(draft("A")).await.unwrap();
    let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&path), 0o600);
    let wal = dir.path().join("subvisor.db-wal");
    assert!(wal.exists(), "WAL sidecar should exist while store is open");
    assert_eq!(mode(&wal), 0o600);
    let shm = dir.path().join("subvisor.db-shm");
    if shm.exists() {
        assert_eq!(mode(&shm), 0o600);
    }
}

fn state_draft(agent: &str, state: &str) -> EventDraft {
    EventDraft {
        agent_id: agent.into(),
        task_id: Some(format!("tk_{agent}")),
        provider: "p".into(),
        model: Some("m".into()),
        kind: EventKind::State,
        payload: json!({"state": state}),
        usage: None,
    }
}

#[tokio::test]
async fn agents_without_terminal_state_uses_last_state_event() {
    let store = Store::open_memory().await.unwrap();
    // A: created -> running (unfinished). B: created -> running -> killed (done).
    // C: only non-state events (not an agent we track). D: failed then nothing else.
    for (a, s) in [
        ("A", "created"),
        ("B", "created"),
        ("A", "running"),
        ("B", "running"),
        ("B", "killed"),
        ("D", "failed"),
    ] {
        store.append(state_draft(a, s)).await.unwrap();
    }
    store.append(draft("C")).await.unwrap();
    // Non-state events after a terminal state do not matter.
    store.append(draft("B")).await.unwrap();
    let got = store.agents_without_terminal_state().await.unwrap();
    assert_eq!(got.len(), 1, "{got:?}");
    assert_eq!(got[0].agent_id, "A");
    assert_eq!(got[0].task_id.as_deref(), Some("tk_A"));
    assert_eq!(got[0].provider, "p");
    assert_eq!(got[0].model.as_deref(), Some("m"));
}

#[tokio::test]
async fn ended_is_a_terminal_state() {
    let store = Store::open_memory().await.unwrap();
    for (a, s) in [
        ("T", "created"),
        ("T", "running"),
        ("T", "ended"),
        ("I", "idle"),
    ] {
        store.append(state_draft(a, s)).await.unwrap();
    }
    let got = store.agents_without_terminal_state().await.unwrap();
    let ids: Vec<&str> = got.iter().map(|a| a.agent_id.as_str()).collect();
    assert_eq!(ids, vec!["I"]);
}

#[tokio::test]
async fn settings_get_and_set() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("subvisor.db");
    {
        let store = Store::open(&path).await.unwrap();
        assert_eq!(store.get_setting("k").await.unwrap(), None);
        store.set_setting("k", "1").await.unwrap();
        store.set_setting("k", "2").await.unwrap();
        store.set_setting("other", "x").await.unwrap();
        assert_eq!(store.get_setting("k").await.unwrap().as_deref(), Some("2"));
    }
    // Persisted across reopen.
    let store = Store::open(&path).await.unwrap();
    assert_eq!(store.get_setting("k").await.unwrap().as_deref(), Some("2"));
    assert_eq!(
        store.get_setting("other").await.unwrap().as_deref(),
        Some("x")
    );
}

fn pause_draft(agent: &str, kind: EventKind, payload: serde_json::Value) -> EventDraft {
    EventDraft {
        agent_id: agent.into(),
        task_id: None,
        provider: "claude-code".into(),
        model: None,
        kind,
        payload,
        usage: None,
    }
}

#[tokio::test]
async fn unreleased_pauses_ignores_released_and_expired() {
    let store = Store::open_memory().await.unwrap();
    let future = (chrono::Utc::now() + chrono::Duration::minutes(30))
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let past = "2000-01-01T00:00:00.000Z";
    let requested = |d: &str| json!({"deadline": d});
    let released = json!({"reason": "resumed"});
    for (agent, kind, payload) in [
        // Paused, still in time: restored.
        ("sub_a", EventKind::PauseRequested, requested(&future)),
        // Released.
        ("sub_b", EventKind::PauseRequested, requested(&future)),
        ("sub_b", EventKind::PauseReleased, released.clone()),
        // Expired.
        ("sub_c", EventKind::PauseRequested, requested(past)),
        // Released, then paused again.
        ("term_d", EventKind::PauseRequested, requested(&future)),
        ("term_d", EventKind::PauseReleased, released.clone()),
        ("term_d", EventKind::PauseRequested, requested(&future)),
        // A bad deadline is ignored.
        ("sub_e", EventKind::PauseRequested, requested("soon")),
    ] {
        store
            .append(pause_draft(agent, kind, payload))
            .await
            .unwrap();
    }
    // Other events after a pause do not matter.
    store.append(state_draft("sub_a", "paused")).await.unwrap();
    let got = store.unreleased_pauses().await.unwrap();
    assert_eq!(
        got,
        vec![
            ("sub_a".to_string(), future.clone()),
            ("term_d".to_string(), future.clone())
        ]
    );
}

#[tokio::test]
async fn terminal_session_pids_are_the_latest_with_a_pid() {
    let store = Store::open_memory().await.unwrap();
    let started =
        |pid: Option<u32>| json!({"sessionId": "s", "cwd": "/w", "origin": "terminal", "pid": pid});
    for (agent, payload) in [
        // Resumed in a new process: the latest one counts.
        ("term_a", started(Some(100))),
        ("term_a", started(Some(101))),
        // No pid.
        ("term_b", started(None)),
        // Not a terminal session.
        ("ag_c", started(Some(300))),
        ("term_d", started(Some(400))),
    ] {
        store
            .append(pause_draft(agent, EventKind::SessionStarted, payload))
            .await
            .unwrap();
    }
    let got = store.terminal_session_pids().await.unwrap();
    let pids: Vec<u32> = got.iter().map(|(pid, _)| *pid).collect();
    assert_eq!(pids, [101, 400]);
    let now = chrono::Utc::now();
    assert!(got.iter().all(|(_, ts)| *ts <= now));
}
