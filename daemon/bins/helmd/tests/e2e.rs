//! End-to-end tests: spawn the real `helmd` binary with an isolated `HELM_HOME`.

use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use helm_client::{Client, discovery};
use helm_protocol::DaemonInfo;

/// Kills the child on drop so failing tests never leak daemons.
struct Daemon(Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn spawn(home: &Path) -> Daemon {
    Daemon(
        Command::new(env!("CARGO_BIN_EXE_helmd"))
            .env("HELM_HOME", home)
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
    let second = Command::new(env!("CARGO_BIN_EXE_helmd"))
        .env("HELM_HOME", home.path())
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
        assert!(Instant::now() < deadline, "helmd did not exit");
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
