#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use helm_adapters::claude_code::{ClaudeCodeAdapter, ClaudeCodeConfig};
use helm_adapters::{Adapter, AdapterError, EventSink, RunContext};
use helm_protocol::{EventKind, Usage};
use serde_json::Value;
use tokio_util::sync::CancellationToken;

type Recorded = (EventKind, Value, Option<Usage>);

#[derive(Default)]
struct Rec(Mutex<Vec<Recorded>>);

#[async_trait]
impl EventSink for Rec {
    async fn emit(
        &self,
        kind: EventKind,
        payload: Value,
        usage: Option<Usage>,
    ) -> anyhow::Result<()> {
        self.0.lock().unwrap().push((kind, payload, usage));
        Ok(())
    }
}

impl Rec {
    fn kinds(&self) -> Vec<EventKind> {
        self.0.lock().unwrap().iter().map(|e| e.0).collect()
    }
}

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/claude_code")
}

/// Writes a wrapper script that exports `vars` and execs the shared fake `claude`.
/// (Avoids mutating the test process environment, which is unsafe in edition 2024.)
fn fake(dir: &Path, vars: &[(&str, String)]) -> PathBuf {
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

fn fixture(name: &str) -> (&'static str, String) {
    (
        "FAKE_CLAUDE_FIXTURE",
        fixtures().join(name).display().to_string(),
    )
}

struct Run {
    rec: Arc<Rec>,
    result: Result<(), AdapterError>,
}

async fn run_with(bin: PathBuf, prompt: &str, model: Option<&str>) -> Run {
    let rec = Arc::new(Rec::default());
    let ctx = RunContext {
        agent_id: "agent_1".into(),
        prompt: prompt.into(),
        model: model.map(str::to_string),
        cwd: std::env::temp_dir(),
        sink: rec.clone(),
        cancel: CancellationToken::new(),
    };
    let a = ClaudeCodeAdapter::new(ClaudeCodeConfig {
        binary: Some(bin),
        kill_grace: Duration::from_secs(1),
    });
    let result = a.run(ctx).await;
    Run { rec, result }
}

#[tokio::test]
async fn runs_text_only_to_completion() {
    let d = tempfile::tempdir().unwrap();
    let bin = fake(d.path(), &[fixture("text_only.jsonl")]);
    let r = run_with(bin, "hello", None).await;
    r.result.unwrap();
    let k = r.rec.kinds();
    assert_eq!(k.first(), Some(&EventKind::SessionStarted));
    assert!(k.contains(&EventKind::MessageDelta));
    assert_eq!(k.last(), Some(&EventKind::Usage));
}

#[tokio::test]
async fn passes_expected_flags_and_prompt_on_stdin() {
    let d = tempfile::tempdir().unwrap();
    let args = d.path().join("args.txt");
    let stdin = d.path().join("stdin.txt");
    let bin = fake(
        d.path(),
        &[
            fixture("text_only.jsonl"),
            ("FAKE_CLAUDE_ARGS_OUT", args.display().to_string()),
            ("FAKE_CLAUDE_STDIN_OUT", stdin.display().to_string()),
        ],
    );
    let prompt = "secret prompt text";
    run_with(bin, prompt, None).await.result.unwrap();
    let args = std::fs::read_to_string(&args).unwrap();
    let args: Vec<&str> = args.lines().collect();
    for want in [
        "-p",
        "--output-format",
        "stream-json",
        "--verbose",
        "--include-partial-messages",
        "--permission-prompts",
        "none",
        "--session-id",
    ] {
        assert!(args.contains(&want), "missing {want}: {args:?}");
    }
    for bad in [
        "--bare",
        "--dangerously-skip-permissions",
        "bypassPermissions",
        prompt,
    ] {
        assert!(!args.contains(&bad), "unexpected {bad}: {args:?}");
    }
    assert_eq!(std::fs::read_to_string(&stdin).unwrap(), prompt);
}

#[tokio::test]
async fn model_flag_only_when_set() {
    for (model, expect) in [(None, false), (Some("opus"), true)] {
        let d = tempfile::tempdir().unwrap();
        let args = d.path().join("args.txt");
        let bin = fake(
            d.path(),
            &[
                fixture("text_only.jsonl"),
                ("FAKE_CLAUDE_ARGS_OUT", args.display().to_string()),
            ],
        );
        run_with(bin, "p", model).await.result.unwrap();
        let args = std::fs::read_to_string(&args).unwrap();
        let args: Vec<&str> = args.lines().collect();
        assert_eq!(args.contains(&"--model"), expect, "{args:?}");
        if expect {
            let i = args.iter().position(|a| *a == "--model").unwrap();
            assert_eq!(args[i + 1], "opus");
        }
    }
}

#[tokio::test]
async fn tool_use_round_trip() {
    let d = tempfile::tempdir().unwrap();
    let bin = fake(d.path(), &[fixture("tool_use.jsonl")]);
    let r = run_with(bin, "p", None).await;
    r.result.unwrap();
    let ev = r.rec.0.lock().unwrap();
    let req = ev
        .iter()
        .position(|e| e.0 == EventKind::ToolCallRequested)
        .unwrap();
    assert_eq!(ev[req].1["risk"], "low");
    assert_eq!(ev[req].1["tool"], "Read");
    let done = ev
        .iter()
        .position(|e| e.0 == EventKind::ToolCallCompleted)
        .unwrap();
    assert!(req < done);
    assert_eq!(ev[done].1["ok"], true);
    assert_eq!(ev[done].1["tool"], "Read");
}

#[tokio::test]
async fn missing_binary_is_unavailable() {
    let r = run_with(PathBuf::from("/nonexistent"), "p", None).await;
    assert!(matches!(r.result, Err(AdapterError::Unavailable(_))));
}

#[tokio::test]
async fn nonzero_exit_without_result_is_process_error() {
    let d = tempfile::tempdir().unwrap();
    let bin = fake(
        d.path(),
        &[
            fixture("no_result.jsonl"),
            ("FAKE_CLAUDE_EXIT", "1".into()),
            ("FAKE_CLAUDE_STDERR", "Not logged in".into()),
        ],
    );
    match run_with(bin, "p", None).await.result {
        Err(AdapterError::Process {
            exit_code,
            stderr_tail,
        }) => {
            assert_eq!(exit_code, Some(1));
            assert!(stderr_tail.contains("Not logged in"), "{stderr_tail}");
        }
        other => panic!("unexpected: {other:?}"),
    }
}

#[tokio::test]
async fn result_error_is_agent_error() {
    let d = tempfile::tempdir().unwrap();
    let bin = fake(d.path(), &[fixture("result_error.jsonl")]);
    match run_with(bin, "p", None).await.result {
        Err(AdapterError::Agent(m)) => assert_eq!(m, "synthetic failure"),
        other => panic!("unexpected: {other:?}"),
    }
}

#[tokio::test]
async fn garbage_lines_do_not_break_the_run() {
    let d = tempfile::tempdir().unwrap();
    let bin = fake(d.path(), &[fixture("garbage.jsonl")]);
    // No result line and exit 0 => Process error, but no panic and no events.
    let r = run_with(bin, "p", None).await;
    assert!(matches!(r.result, Err(AdapterError::Process { .. })));
    assert!(r.rec.kinds().is_empty());
}

#[tokio::test]
async fn cancel_kills_process_group() {
    let d = tempfile::tempdir().unwrap();
    let pid_file = d.path().join("child.pid");
    let bin = fake(
        d.path(),
        &[
            fixture("text_only.jsonl"),
            ("FAKE_CLAUDE_HANG", "1".into()),
            ("FAKE_CLAUDE_SPAWN_CHILD", "1".into()),
            ("FAKE_CLAUDE_CHILD_PID_OUT", pid_file.display().to_string()),
        ],
    );
    let grace = Duration::from_millis(500);
    let cancel = CancellationToken::new();
    let rec = Arc::new(Rec::default());
    let ctx = RunContext {
        agent_id: "a".into(),
        prompt: "p".into(),
        model: None,
        cwd: std::env::temp_dir(),
        sink: rec,
        cancel: cancel.clone(),
    };
    let a = ClaudeCodeAdapter::new(ClaudeCodeConfig {
        binary: Some(bin),
        kill_grace: grace,
    });
    let handle = tokio::spawn(async move { a.run(ctx).await });
    // Wait until the fake has started its grandchild, then give it a moment more.
    let started = Instant::now();
    while std::fs::read_to_string(&pid_file).map_or(true, |s| s.trim().is_empty()) {
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "fake never started"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    let t = Instant::now();
    cancel.cancel();
    let res = handle.await.unwrap();
    assert!(matches!(res, Err(AdapterError::Cancelled)), "{res:?}");
    assert!(
        t.elapsed() < grace + Duration::from_secs(1),
        "{:?}",
        t.elapsed()
    );
    let pid: u32 = std::fs::read_to_string(&pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    // Allow the kernel a moment to reap the killed grandchild.
    tokio::time::sleep(Duration::from_millis(100)).await;
    let alive = std::process::Command::new("kill")
        .args(["-0", &pid.to_string()])
        .status()
        .unwrap()
        .success();
    assert!(!alive, "grandchild {pid} still alive");
}

fn pid_alive(pid: u32) -> bool {
    std::process::Command::new("kill")
        .args(["-0", &pid.to_string()])
        .status()
        .unwrap()
        .success()
}

/// claude prints its `result` line and then lingers (never closes stdout / exits):
/// the run must finish with the recorded outcome within `kill_grace`, and no
/// process in the group may survive.
#[tokio::test]
async fn lingering_after_result_is_bounded_and_group_is_cleaned_up() {
    let d = tempfile::tempdir().unwrap();
    let pid_file = d.path().join("child.pid");
    let bin = fake(
        d.path(),
        &[
            fixture("text_only.jsonl"),
            ("FAKE_CLAUDE_HANG", "1".into()),
            ("FAKE_CLAUDE_SPAWN_CHILD", "1".into()),
            ("FAKE_CLAUDE_CHILD_PID_OUT", pid_file.display().to_string()),
        ],
    );
    let t = Instant::now();
    let r = run_with(bin, "p", None).await; // kill_grace = 1 s
    let elapsed = t.elapsed();
    r.result.unwrap();
    assert!(elapsed < Duration::from_secs(2), "{elapsed:?}");
    assert_eq!(r.rec.kinds().last(), Some(&EventKind::Usage));
    let pid: u32 = std::fs::read_to_string(&pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!pid_alive(pid), "grandchild {pid} still alive");
}

/// A clean exit that leaves a descendant holding the pipes must not leak it either.
#[tokio::test]
async fn leftover_group_members_are_killed_after_normal_exit() {
    let d = tempfile::tempdir().unwrap();
    let pid_file = d.path().join("child.pid");
    let bin = fake(
        d.path(),
        &[
            fixture("text_only.jsonl"),
            ("FAKE_CLAUDE_SPAWN_CHILD", "1".into()),
            ("FAKE_CLAUDE_CHILD_PID_OUT", pid_file.display().to_string()),
        ],
    );
    run_with(bin, "p", None).await.result.unwrap();
    let pid: u32 = std::fs::read_to_string(&pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!pid_alive(pid), "grandchild {pid} still alive");
}
