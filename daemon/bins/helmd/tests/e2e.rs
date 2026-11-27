//! End-to-end tests: spawn the real `helmd` binary with an isolated `HELM_HOME`.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::OnceLock;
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

/// Path to the `helm` binary, building it once if it is not next to `helmd`.
fn helm_bin() -> &'static Path {
    static BIN: OnceLock<PathBuf> = OnceLock::new();
    BIN.get_or_init(|| {
        let dir = Path::new(env!("CARGO_BIN_EXE_helmd")).parent().unwrap();
        let bin = dir.join(format!("helm{}", std::env::consts::EXE_SUFFIX));
        let mut build = Command::new(env!("CARGO"));
        build.args(["build", "-p", "helm", "--quiet"]);
        if dir.file_name().is_some_and(|n| n == "release") {
            build.arg("--release");
        }
        let st = build.status().expect("failed to run cargo build -p helm");
        assert!(st.success(), "cargo build -p helm failed");
        assert!(bin.exists(), "helm binary not found at {}", bin.display());
        bin
    })
}

fn helm(home: &Path, args: &[&str]) -> std::process::Output {
    Command::new(helm_bin())
        .env("HELM_HOME", home)
        .args(args)
        .output()
        .unwrap()
}

fn spawn_fake(home: &Path) -> Daemon {
    Daemon(
        Command::new(env!("CARGO_BIN_EXE_helmd"))
            .arg("--enable-fake")
            .env("HELM_HOME", home)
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

    let run = helm(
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

    let kill = helm(home.path(), &["kill", &id]);
    assert_eq!(kill.status.code(), Some(0), "{kill:?}");
    assert_eq!(String::from_utf8_lossy(&kill.stdout).trim(), "killed");

    let tail = helm(home.path(), &["tail", &id, "--json"]);
    assert_eq!(tail.status.code(), Some(0), "{tail:?}");
    let out = String::from_utf8_lossy(&tail.stdout);
    let last = out.lines().last().expect("no tail output");
    let ev: helm_protocol::Event = serde_json::from_str(last).unwrap();
    assert_eq!(ev.kind, helm_protocol::EventKind::State);
    assert_eq!(ev.payload["state"], "killed");
}

#[test]
fn cli_reports_not_running() {
    let home = tempfile::tempdir().unwrap();
    let out = helm(home.path(), &["kill", "ag_nope"]);
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("helmd is not running — start it with: helmd"),
        "stderr: {err}"
    );
}
