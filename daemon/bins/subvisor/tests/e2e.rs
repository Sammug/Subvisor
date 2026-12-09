//! End-to-end tests: spawn the real daemon (`subvisor serve`) with an isolated `SUBVISOR_HOME`.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use subvisor_client::{Client, discovery};
use subvisor_protocol::DaemonInfo;

/// Kills the child on drop so failing tests never leak daemons.
struct Daemon(Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Absolute path to the shared fake `claude`, so tests never probe a real install.
fn fake_claude() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../crates/subvisor-adapters/tests/fixtures/claude_code/fake-claude.sh")
        .canonicalize()
        .unwrap()
}

fn spawn(home: &Path) -> Daemon {
    Daemon(
        daemon_cmd()
            .arg("--claude-bin")
            .arg(fake_claude())
            .env("SUBVISOR_HOME", home)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    )
}

fn wait_for_info(home: &Path, pid: Option<u32>) -> DaemonInfo {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(Some(i)) = discovery::read(home)
            && pid.is_none_or(|p| i.pid == p)
        {
            return i;
        }
        assert!(Instant::now() < deadline, "discovery file did not appear");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[tokio::test]
async fn writes_discovery_and_accepts_client() {
    let home = tempfile::tempdir().unwrap();
    let d = spawn(home.path());
    let info = wait_for_info(home.path(), Some(d.0.id()));
    assert_eq!(info.pid, d.0.id());
    assert_eq!(info.token.len(), 64);
    Client::connect_discovered(home.path()).await.unwrap();
}

#[tokio::test]
async fn second_daemon_refuses() {
    let home = tempfile::tempdir().unwrap();
    let first = spawn(home.path());
    wait_for_info(home.path(), Some(first.0.id()));
    let second = daemon_cmd()
        .arg("--claude-bin")
        .arg(fake_claude())
        .env("SUBVISOR_HOME", home.path())
        .output()
        .unwrap();
    assert_eq!(second.status.code(), Some(1));
    let err = String::from_utf8_lossy(&second.stderr);
    assert!(err.contains("already running"), "stderr: {err}");
}

#[tokio::test]
async fn stale_discovery_is_replaced() {
    let home = tempfile::tempdir().unwrap();
    let port = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    discovery::write(
        home.path(),
        &DaemonInfo {
            port,
            token: "stale".into(),
            pid: 999_999,
            version: "0".into(),
        },
    )
    .unwrap();
    let d = spawn(home.path());
    let info = wait_for_info(home.path(), Some(d.0.id()));
    assert_ne!(info.token, "stale");
}

#[cfg(unix)]
#[tokio::test]
async fn sigterm_removes_discovery() {
    let home = tempfile::tempdir().unwrap();
    let mut d = spawn(home.path());
    wait_for_info(home.path(), Some(d.0.id()));
    let st = Command::new("kill")
        .arg("-TERM")
        .arg(d.0.id().to_string())
        .status()
        .unwrap();
    assert!(st.success());
    let deadline = Instant::now() + Duration::from_secs(10);
    let status = loop {
        if let Some(s) = d.0.try_wait().unwrap() {
            break s;
        }
        assert!(Instant::now() < deadline, "the daemon did not exit");
        std::thread::sleep(Duration::from_millis(50));
    };
    assert_eq!(status.code(), Some(0));
    assert!(discovery::read(home.path()).unwrap().is_none());
}

#[tokio::test]
async fn concurrent_starts_leave_exactly_one_daemon() {
    let home = tempfile::tempdir().unwrap();
    let mut daemons: Vec<Daemon> = (0..4).map(|_| spawn(home.path())).collect();
    std::thread::sleep(Duration::from_secs(2));
    let mut running = vec![];
    for d in &mut daemons {
        match d.0.try_wait().unwrap() {
            None => running.push(d.0.id()),
            Some(s) => assert_eq!(s.code(), Some(1)),
        }
    }
    assert_eq!(running.len(), 1, "running: {running:?}");
    let info = wait_for_info(home.path(), Some(running[0]));
    assert_eq!(info.pid, running[0]);
    Client::connect_discovered(home.path()).await.unwrap();
}

/// The `subvisor` binary under test.
fn subvisor_bin() -> &'static Path {
    Path::new(env!("CARGO_BIN_EXE_subvisor"))
}

fn subvisor(home: &Path, args: &[&str]) -> std::process::Output {
    Command::new(subvisor_bin())
        .env("SUBVISOR_HOME", home)
        .args(args)
        .output()
        .unwrap()
}

fn spawn_fake(home: &Path) -> Daemon {
    Daemon(
        daemon_cmd()
            .arg("--enable-fake")
            .arg("--claude-bin")
            .arg(fake_claude())
            .env("SUBVISOR_HOME", home)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    )
}

#[test]
fn cli_run_detach_then_kill() {
    let home = tempfile::tempdir().unwrap();
    let d = spawn_fake(home.path());
    wait_for_info(home.path(), Some(d.0.id()));

    let run = subvisor(
        home.path(),
        &["run", "--provider", "fake", "--detach", "hi"],
    );
    assert_eq!(run.status.code(), Some(0), "{run:?}");
    let err = String::from_utf8_lossy(&run.stderr).to_string();
    let id = err
        .split_whitespace()
        .find(|w| w.starts_with("ag_"))
        .unwrap_or_else(|| panic!("no agent id in stderr: {err}"))
        .to_string();

    let kill = subvisor(home.path(), &["kill", &id]);
    assert_eq!(kill.status.code(), Some(0), "{kill:?}");
    assert_eq!(String::from_utf8_lossy(&kill.stdout).trim(), "killed");

    let tail = subvisor(home.path(), &["tail", &id, "--json"]);
    assert_eq!(tail.status.code(), Some(0), "{tail:?}");
    let out = String::from_utf8_lossy(&tail.stdout);
    let last = out.lines().last().expect("no tail output");
    let ev: subvisor_protocol::Event = serde_json::from_str(last).unwrap();
    assert_eq!(ev.kind, subvisor_protocol::EventKind::State);
    assert_eq!(ev.payload["state"], "killed");
}

#[test]
fn cli_reports_not_running() {
    let home = tempfile::tempdir().unwrap();
    let out = subvisor(home.path(), &["kill", "ag_nope"]);
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("the Subvisor daemon is not running — start it with: subvisor serve"),
        "stderr: {err}"
    );
}

/// M0 exit check: dispatch a (fake) Claude Code session, watch it stream, kill
/// it, then confirm the whole story is persisted in the event store.
#[cfg(unix)]
#[tokio::test]
async fn m0_exit_dispatch_watch_kill_persisted() {
    use subvisor_protocol::rpc::{DispatchParams, SubscribeParams};
    use subvisor_protocol::{Event, EventKind};

    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../crates/subvisor-adapters/tests/fixtures/claude_code");
    let fake = fixtures.join("fake-claude.sh").canonicalize().unwrap();
    let fixture = fixtures.join("text_only.jsonl").canonicalize().unwrap();

    let home = tempfile::tempdir().unwrap();
    let mut d = Daemon(
        daemon_cmd()
            .arg("--claude-bin")
            .arg(&fake)
            .env("SUBVISOR_HOME", home.path())
            .env("FAKE_CLAUDE_FIXTURE", &fixture)
            .env("FAKE_CLAUDE_DELAY", "0.2")
            .env("FAKE_CLAUDE_HANG", "1")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    wait_for_info(home.path(), Some(d.0.id()));

    let mut client = Client::connect_discovered(home.path()).await.unwrap();
    let cwd = tempfile::tempdir().unwrap();
    let res = client
        .dispatch(DispatchParams {
            prompt: "hello".into(),
            provider: "claude-code".into(),
            model: None,
            cwd: cwd
                .path()
                .canonicalize()
                .unwrap()
                .to_string_lossy()
                .into_owned(),
            context: None,
            worktree: false,
            finish_after_first_result: false,
            resume_session_id: None,
        })
        .await
        .unwrap();
    let agent = res.agent_id;
    client
        .subscribe(SubscribeParams {
            agent_id: Some(agent.clone()),
            after_seq: 0,
        })
        .await
        .unwrap();

    // Watch until the session started and at least one delta streamed.
    let (mut started, mut deltas) = (false, 0);
    while !(started && deltas >= 1) {
        let ev = tokio::time::timeout(Duration::from_secs(15), client.next_event())
            .await
            .expect("timed out waiting for streamed events")
            .expect("connection closed");
        match ev.kind {
            EventKind::SessionStarted => started = true,
            EventKind::MessageDelta => deltas += 1,
            _ => {}
        }
    }

    client.kill(&agent).await.unwrap();
    loop {
        let ev = tokio::time::timeout(Duration::from_secs(15), client.next_event())
            .await
            .expect("timed out waiting for killed state")
            .expect("connection closed");
        if ev.kind == EventKind::State && ev.payload["state"] == "killed" {
            break;
        }
    }

    // Stop the daemon cleanly and wait for it to release the db and lock.
    let st = Command::new("kill")
        .arg("-TERM")
        .arg(d.0.id().to_string())
        .status()
        .unwrap();
    assert!(st.success());
    let deadline = Instant::now() + Duration::from_secs(15);
    while d.0.try_wait().unwrap().is_none() {
        assert!(Instant::now() < deadline, "the daemon did not exit");
        std::thread::sleep(Duration::from_millis(50));
    }

    let store = subvisor_store::Store::open(&home.path().join("subvisor.db"))
        .await
        .unwrap();
    let events: Vec<Event> = store.events_after(Some(&agent), 0, 1000).await.unwrap();
    let state = |e: &Event| {
        (e.kind == EventKind::State).then(|| e.payload["state"].as_str().unwrap_or("").to_string())
    };
    let pos = |pred: &dyn Fn(&Event) -> bool| events.iter().position(pred);
    let created = pos(&|e| state(e).as_deref() == Some("created")).expect("created");
    let running = pos(&|e| state(e).as_deref() == Some("running")).expect("running");
    let started = pos(&|e| e.kind == EventKind::SessionStarted).expect("session.started");
    let delta = pos(&|e| e.kind == EventKind::MessageDelta).expect("message.delta");
    let killed = pos(&|e| state(e).as_deref() == Some("killed")).expect("killed");
    assert!(created < running && running < started && started < delta && delta < killed);
    let terminal = events
        .iter()
        .filter(|e| matches!(state(e).as_deref(), Some("completed" | "failed" | "killed")))
        .count();
    assert_eq!(terminal, 1, "events: {events:?}");
}

/// Starts the daemon with a fake `claude` that never produces output and never exits.
#[cfg(unix)]
fn spawn_hanging(home: &Path) -> Daemon {
    Daemon(
        daemon_cmd()
            .arg("--claude-bin")
            .arg(fake_claude())
            .env("SUBVISOR_HOME", home)
            .env("FAKE_CLAUDE_HANG", "1")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    )
}

/// Closing the terminal sends SIGHUP: the daemon must shut down exactly as for SIGTERM
/// (kill agents, persist `killed`, remove the discovery file, exit 0).
#[cfg(unix)]
#[tokio::test]
async fn sighup_shuts_down_gracefully_and_kills_agents() {
    use subvisor_protocol::rpc::{DispatchParams, SubscribeParams};
    use subvisor_protocol::{Event, EventKind};

    let home = tempfile::tempdir().unwrap();
    let mut d = spawn_hanging(home.path());
    wait_for_info(home.path(), Some(d.0.id()));

    let mut client = Client::connect_discovered(home.path()).await.unwrap();
    let cwd = tempfile::tempdir().unwrap();
    let agent = client
        .dispatch(DispatchParams {
            prompt: "hang".into(),
            provider: "claude-code".into(),
            model: None,
            cwd: cwd
                .path()
                .canonicalize()
                .unwrap()
                .to_string_lossy()
                .into_owned(),
            context: None,
            worktree: false,
            finish_after_first_result: false,
            resume_session_id: None,
        })
        .await
        .unwrap()
        .agent_id;
    client
        .subscribe(SubscribeParams {
            agent_id: Some(agent.clone()),
            after_seq: 0,
        })
        .await
        .unwrap();
    loop {
        let ev = tokio::time::timeout(Duration::from_secs(15), client.next_event())
            .await
            .expect("timed out waiting for running state")
            .expect("connection closed");
        if ev.kind == EventKind::State && ev.payload["state"] == "running" {
            break;
        }
    }
    // Give the adapter a moment to spawn the child before the hangup.
    tokio::time::sleep(Duration::from_millis(300)).await;

    let st = Command::new("kill")
        .arg("-HUP")
        .arg(d.0.id().to_string())
        .status()
        .unwrap();
    assert!(st.success());
    let deadline = Instant::now() + Duration::from_secs(15);
    let status = loop {
        if let Some(s) = d.0.try_wait().unwrap() {
            break s;
        }
        assert!(
            Instant::now() < deadline,
            "the daemon did not exit on SIGHUP"
        );
        std::thread::sleep(Duration::from_millis(50));
    };
    assert_eq!(status.code(), Some(0));
    assert!(discovery::read(home.path()).unwrap().is_none());

    let store = subvisor_store::Store::open(&home.path().join("subvisor.db"))
        .await
        .unwrap();
    let events: Vec<Event> = store.events_after(Some(&agent), 0, 1000).await.unwrap();
    let last = events.last().expect("no events");
    assert_eq!(last.kind, EventKind::State, "{events:?}");
    assert_eq!(last.payload["state"], "killed", "{events:?}");
}

/// After an unclean exit the store holds an agent with no terminal state. On startup
/// the daemon must fail it with reason "daemon restarted" so `tail` terminates.
#[cfg(unix)]
#[tokio::test]
async fn restart_reconciles_unfinished_agents() {
    use subvisor_protocol::EventKind;
    use subvisor_store::EventDraft;

    let home = tempfile::tempdir().unwrap();
    {
        let store = subvisor_store::Store::open(&home.path().join("subvisor.db"))
            .await
            .unwrap();
        for state in ["created", "running"] {
            store
                .append(EventDraft {
                    agent_id: "ag_orphan".into(),
                    task_id: Some("tk_orphan".into()),
                    provider: "claude-code".into(),
                    model: None,
                    kind: EventKind::State,
                    payload: serde_json::json!({"state": state}),
                    usage: None,
                })
                .await
                .unwrap();
        }
        // An agent that already finished must be left alone.
        store
            .append(EventDraft {
                agent_id: "ag_done".into(),
                task_id: None,
                provider: "claude-code".into(),
                model: None,
                kind: EventKind::State,
                payload: serde_json::json!({"state": "completed"}),
                usage: None,
            })
            .await
            .unwrap();
    }

    let d = spawn_hanging(home.path());
    // The discovery file is written only after reconciliation.
    wait_for_info(home.path(), Some(d.0.id()));

    let store = subvisor_store::Store::open(&home.path().join("subvisor.db"))
        .await
        .unwrap();
    let orphan = store.events_after(Some("ag_orphan"), 0, 100).await.unwrap();
    let last = orphan.last().unwrap();
    assert_eq!(last.kind, EventKind::State);
    assert_eq!(last.payload["state"], "failed");
    assert_eq!(last.payload["reason"], "daemon restarted");
    assert_eq!(last.task_id.as_deref(), Some("tk_orphan"));
    assert_eq!(last.provider, "claude-code");
    let done = store.events_after(Some("ag_done"), 0, 100).await.unwrap();
    assert_eq!(done.len(), 1, "{done:?}");
}

/// `subvisor hook PermissionRequest` for a Subvisor-run agent waits for a client's answer and
/// prints exactly the allow decision.
#[tokio::test]
async fn hook_forwards_permission_request() {
    use subvisor_protocol::rpc::{ApprovalRespondParams, DispatchParams};
    use subvisor_protocol::{ApprovalDecision, EventKind, rpc::SubscribeParams};

    let home = tempfile::tempdir().unwrap();
    let d = spawn_fake(home.path());
    wait_for_info(home.path(), Some(d.0.id()));

    let mut ide = Client::connect_discovered(home.path()).await.unwrap();
    // Say hello again as a client that answers approvals (the IDE).
    let _: serde_json::Value = ide
        .request(
            "session.hello",
            subvisor_protocol::rpc::HelloParams {
                client: "ide".into(),
                protocol: subvisor_protocol::PROTOCOL_VERSION,
                approvals: true,
            },
        )
        .await
        .unwrap();
    let agent = ide
        .dispatch(DispatchParams {
            prompt: "hi".into(),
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
    ide.subscribe(SubscribeParams {
        agent_id: Some(agent.clone()),
        after_seq: 0,
    })
    .await
    .unwrap();

    let payload = serde_json::json!({
        "hook_event_name": "PermissionRequest",
        "session_id": "s1",
        "tool_name": "Write",
        "tool_input": {"file_path": "/tmp/hello.txt", "content": "hi"},
    });
    let mut child = Command::new(subvisor_bin())
        .args(["hook", "PermissionRequest"])
        .env("SUBVISOR_HOME", home.path())
        .env("SUBVISOR_AGENT_ID", &agent)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    {
        use std::io::Write;
        let mut sin = child.stdin.take().unwrap();
        sin.write_all(payload.to_string().as_bytes()).unwrap();
    }

    let approval_id = loop {
        let ev = tokio::time::timeout(Duration::from_secs(10), ide.next_event())
            .await
            .expect("no approval.requested")
            .expect("connection closed");
        if ev.kind == EventKind::ApprovalRequested {
            break ev.payload["approvalId"].as_str().unwrap().to_string();
        }
    };
    let _: serde_json::Value = ide
        .request(
            "approval.respond",
            ApprovalRespondParams {
                approval_id,
                decision: ApprovalDecision::Allow,
                message: None,
            },
        )
        .await
        .unwrap();

    let out = tokio::task::spawn_blocking(move || child.wait_with_output())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        v,
        serde_json::json!({"hookSpecificOutput": {"hookEventName": "PermissionRequest",
                                                  "decision": {"behavior": "allow"}}})
    );
    assert!(!out.stdout.contains(&b'\n') || out.stdout.ends_with(b"\n"));
}

/// `subvisor serve`, the daemon under test.
fn daemon_cmd() -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_subvisor"));
    c.arg("serve");
    c
}
