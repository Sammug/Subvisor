//! `helm hook` and a held `PreToolUse`: it fails open whatever happens to the
//! daemon while it waits.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use helm_client::{Client, discovery};
use helm_protocol::HOOKS_TEMPLATE_VERSION;
use helm_protocol::rpc::{AgentsListResult, HookReportParams, HookReportResult, methods};
use serde_json::{Value, json};

const SID: &str = "0b9f6c1e-1d4f-4a51-9d3e-7f1b2c3d4e5f";

/// Kills the child on drop so failing tests never leak processes.
struct Proc(Option<Child>);

impl Proc {
    fn child(&mut self) -> &mut Child {
        self.0.as_mut().unwrap()
    }

    /// Wait for it to exit and collect its output.
    fn output(mut self) -> Output {
        self.0.take().unwrap().wait_with_output().unwrap()
    }
}

impl Drop for Proc {
    fn drop(&mut self) {
        if let Some(c) = self.0.as_mut() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

/// `helmd` next to this test's `helm`, built once if it is not there yet.
fn helmd_bin() -> &'static Path {
    static BIN: OnceLock<PathBuf> = OnceLock::new();
    BIN.get_or_init(|| {
        let dir = Path::new(env!("CARGO_BIN_EXE_helm")).parent().unwrap();
        let bin = dir.join(format!("helmd{}", std::env::consts::EXE_SUFFIX));
        let mut build = Command::new(env!("CARGO"));
        build.args(["build", "-p", "helmd", "--quiet"]);
        if dir.file_name().is_some_and(|n| n == "release") {
            build.arg("--release");
        }
        let st = build.status().expect("failed to run cargo build -p helmd");
        assert!(st.success(), "cargo build -p helmd failed");
        assert!(bin.exists(), "helmd not found at {}", bin.display());
        bin
    })
}

/// The shared fake `claude`, so helmd never probes a real install.
fn fake_claude() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../crates/helm-adapters/tests/fixtures/claude_code/fake-claude.sh")
        .canonicalize()
        .unwrap()
}

fn spawn_helmd(home: &Path) -> Proc {
    let child = Command::new(helmd_bin())
        .arg("--enable-fake")
        .arg("--claude-bin")
        .arg(fake_claude())
        .env("HELM_HOME", home)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let pid = child.id();
    let d = Proc(Some(child));
    let deadline = Instant::now() + Duration::from_secs(10);
    while !matches!(discovery::read(home), Ok(Some(i)) if i.pid == pid) {
        assert!(Instant::now() < deadline, "discovery file did not appear");
        std::thread::sleep(Duration::from_millis(50));
    }
    d
}

fn payload(event: &str, extra: Value) -> Value {
    let mut p = json!({
        "session_id": SID,
        "transcript_path": "/home/dev/.claude/projects/x/s.jsonl",
        "cwd": "/home/dev/app",
        "hook_event_name": event,
        "agent_id": "x",
        "agent_type": "general-purpose",
    });
    for (k, v) in extra.as_object().unwrap() {
        p[k] = v.clone();
    }
    p
}

async fn report(c: &Client, event: &str, payload: Value) -> HookReportResult {
    let p = HookReportParams {
        event: event.into(),
        payload,
        helm_agent_id: None,
        claude_pid: None,
        hooks_template: Some(HOOKS_TEMPLATE_VERSION),
    };
    c.request(methods::HOOK_REPORT, p).await.unwrap()
}

/// `helm hook <event> --template <n>` (as the current template runs it) with
/// `stdin` written and closed; not waited for.
fn start_hook(home: &Path, event: &str, stdin: &[u8]) -> Proc {
    let mut child = Command::new(env!("CARGO_BIN_EXE_helm"))
        .args([
            "hook",
            event,
            "--template",
            &HOOKS_TEMPLATE_VERSION.to_string(),
        ])
        .env("HELM_HOME", home)
        .env_remove("HELM_AGENT_ID")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(stdin).unwrap();
    Proc(Some(child))
}

/// Pause subagent `sub_x` and run `helm hook PreToolUse` for one of its
/// calls; returns once the hook is held (and still waiting).
async fn held_hook(home: &Path, c: &Client) -> Proc {
    report(c, "SubagentStart", payload("SubagentStart", json!({}))).await;
    let _: Value = c
        .request(methods::AGENT_PAUSE, json!({"agentId": "sub_x"}))
        .await
        .unwrap();

    let call = payload(
        "PreToolUse",
        json!({"tool_name": "Bash", "tool_input": {"command": "ls"}, "tool_use_id": "tu_1"}),
    );
    let mut hook = start_hook(home, "PreToolUse", call.to_string().as_bytes());

    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let list: AgentsListResult = c.request(methods::AGENTS_LIST, json!({})).await.unwrap();
        let held = list
            .agents
            .iter()
            .any(|a| a.agent_id == "sub_x" && a.state == helm_protocol::AgentState::Paused);
        if held {
            break;
        }
        assert!(Instant::now() < deadline, "the hook was never held");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(
        hook.child().try_wait().unwrap().is_none(),
        "helm hook did not wait"
    );
    hook
}

/// The two-phase wait end to end: Stop releases the held hook with the deny.
#[tokio::test(flavor = "multi_thread")]
async fn held_hook_prints_the_stop() {
    let home = tempfile::tempdir().unwrap();
    let _daemon = spawn_helmd(home.path());
    let c = Client::connect_discovered(home.path()).await.unwrap();
    let hook = held_hook(home.path(), &c).await;
    let _: Value = c
        .request(methods::AGENT_STOP, json!({"agentId": "sub_x"}))
        .await
        .unwrap();
    let out = tokio::task::spawn_blocking(move || hook.output())
        .await
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["hookSpecificOutput"]["permissionDecision"], "deny");
    assert_eq!(
        v["hookSpecificOutput"]["permissionDecisionReason"],
        "Helm: the developer stopped this subagent. Do not run any more tools. Reply now with what you have so far."
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn hold_fails_open_when_daemon_dies() {
    let home = tempfile::tempdir().unwrap();
    let mut daemon = spawn_helmd(home.path());
    let c = Client::connect_discovered(home.path()).await.unwrap();
    let mut hook = held_hook(home.path(), &c).await;

    daemon.child().kill().unwrap();
    let killed = Instant::now();
    let _ = daemon.child().wait();
    let status = loop {
        if let Some(s) = hook.child().try_wait().unwrap() {
            break s;
        }
        assert!(
            killed.elapsed() < Duration::from_secs(1),
            "helm hook still waiting 1 s after the daemon died"
        );
        std::thread::sleep(Duration::from_millis(10));
    };
    assert_eq!(status.code(), Some(0));
    let out = hook.output();
    assert!(out.stdout.is_empty(), "stdout: {:?}", out.stdout);
    assert!(out.stderr.is_empty(), "stderr: {:?}", out.stderr);
}

#[test]
fn no_daemon_exits_fast() {
    let home = tempfile::tempdir().unwrap();
    let call = payload(
        "PreToolUse",
        json!({"tool_name": "Bash", "tool_input": {"command": "ls"}}),
    );
    let started = Instant::now();
    let out = start_hook(home.path(), "PreToolUse", call.to_string().as_bytes()).output();
    let dt = started.elapsed();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert!(out.stdout.is_empty(), "stdout: {:?}", out.stdout);
    assert!(dt < Duration::from_millis(500), "took {dt:?}");
}

/// Wall time of `helm hook <event>` for a Helm-run agent's main-thread
/// `PreToolUse` payload, `n` runs, sorted.
fn time_hook_runs(home: &Path, event: &str, agent: &str, n: usize) -> Vec<Duration> {
    let call = json!({
        "session_id": SID,
        "transcript_path": "/home/dev/.claude/projects/x/s.jsonl",
        "cwd": "/home/dev/app",
        "hook_event_name": event,
        "tool_name": "Bash",
        "tool_input": {"command": "ls"},
        "tool_use_id": "tu_1",
    })
    .to_string();
    let mut times: Vec<Duration> = (0..n)
        .map(|_| {
            let started = Instant::now();
            let mut child = Command::new(env!("CARGO_BIN_EXE_helm"))
                .args([
                    "hook",
                    event,
                    "--template",
                    &HOOKS_TEMPLATE_VERSION.to_string(),
                ])
                .env("HELM_HOME", home)
                .env("HELM_AGENT_ID", agent)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            child
                .stdin
                .take()
                .unwrap()
                .write_all(call.as_bytes())
                .unwrap();
            let out = child.wait_with_output().unwrap();
            let dt = started.elapsed();
            assert_eq!(out.status.code(), Some(0), "{out:?}");
            assert!(out.stdout.is_empty(), "stdout: {:?}", out.stdout);
            dt
        })
        .collect();
    times.sort();
    times
}

/// R10 (spec §5.2 speed budget): a Helm-run agent's `PreToolUse` now makes a
/// daemon round-trip on every tool call; p95 must stay under 50 ms. A
/// measurement, not a test of the normal suite (timings flake under load):
/// `cargo test -p helm --test hook_hold -- --ignored --nocapture pre_tool_use_latency`,
/// ideally with `--release`.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "measurement: run on demand with --ignored --nocapture"]
async fn helm_run_pre_tool_use_latency() {
    const RUNS: usize = 50;
    let home = tempfile::tempdir().unwrap();
    let _daemon = spawn_helmd(home.path());
    let c = Client::connect_discovered(home.path()).await.unwrap();
    // A live Helm-run agent (the endless fake adapter) to report for.
    let dispatched: Value = c
        .request(
            methods::TASK_DISPATCH,
            json!({
                "prompt": "latency",
                "provider": "fake",
                "cwd": std::env::temp_dir().to_string_lossy(),
                "finishAfterFirstResult": false,
            }),
        )
        .await
        .unwrap();
    let agent = dispatched["agentId"].as_str().unwrap().to_string();
    let home_path = home.path().to_path_buf();
    let (forwarded, local) = tokio::task::spawn_blocking(move || {
        // Warm-up (page cache, first connection).
        time_hook_runs(&home_path, "PreToolUse", &agent, 5);
        (
            time_hook_runs(&home_path, "PreToolUse", &agent, RUNS),
            // Not forwarded: process start-up and stdin only.
            time_hook_runs(&home_path, "Stop", &agent, RUNS),
        )
    })
    .await
    .unwrap();
    let pct = |t: &[Duration], p: usize| t[(t.len() * p / 100).min(t.len() - 1)];
    for (what, t) in [
        ("PreToolUse (forwarded)", &forwarded),
        ("Stop (local)", &local),
    ] {
        println!(
            "{what}: n={} p50={:?} p95={:?} max={:?}",
            t.len(),
            pct(t, 50),
            pct(t, 95),
            t[t.len() - 1]
        );
    }
}
