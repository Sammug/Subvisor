#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use serde_json::Value;
use subvisor_adapters::claude_code::{ClaudeCodeAdapter, ClaudeCodeConfig};
use subvisor_adapters::{Adapter, AdapterError, AdapterInput, EventSink, RunContext};
use subvisor_protocol::{EventKind, Usage};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

type Recorded = (EventKind, Value, Option<Usage>);

/// Events, the number of messages each `turn.completed` answered, each
/// background task count reported, and each task notification
/// (`task_id`, `status`, `summary`).
#[derive(Default)]
struct Rec(
    Mutex<Vec<Recorded>>,
    Mutex<Vec<u32>>,
    Mutex<Vec<usize>>,
    Mutex<Vec<(String, String, String)>>,
);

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

    async fn turn_completed(&self, payload: Value, messages: u32) -> anyhow::Result<()> {
        self.1.lock().unwrap().push(messages);
        self.emit(EventKind::TurnCompleted, payload, None).await
    }

    async fn background_tasks(&self, n: usize) {
        self.2.lock().unwrap().push(n);
    }

    async fn task_notification(&self, task_id: &str, status: &str, summary: &str) {
        self.3
            .lock()
            .unwrap()
            .push((task_id.into(), status.into(), summary.into()));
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

/// A context whose inbox sender is returned to the caller (dropping it means `Finish`).
fn ctx_with(
    rec: Arc<Rec>,
    prompt: &str,
    cancel: CancellationToken,
) -> (RunContext, mpsc::Sender<AdapterInput>) {
    let (tx, inbox) = mpsc::channel(8);
    let ctx = RunContext {
        agent_id: "agent_1".into(),
        prompt: prompt.into(),
        model: None,
        cwd: std::env::temp_dir(),
        sink: rec,
        cancel,
        inbox,
        resume_session_id: None,
        plugin_dir: None,
        finish_after_first_result: false,
    };
    (ctx, tx)
}

fn adapter(bin: PathBuf, kill_grace: Duration) -> ClaudeCodeAdapter {
    ClaudeCodeAdapter::new(ClaudeCodeConfig {
        binary: Some(bin),
        kill_grace,
    })
}

/// M0-style one-shot run: stdin is closed by the adapter after the first result.
/// The inbox sender stays alive for the whole run.
async fn run_with(bin: PathBuf, prompt: &str, model: Option<&str>) -> Run {
    let rec = Arc::new(Rec::default());
    let (mut ctx, _tx) = ctx_with(rec.clone(), prompt, CancellationToken::new());
    ctx.model = model.map(str::to_string);
    ctx.finish_after_first_result = true;
    let result = adapter(bin, Duration::from_secs(1)).run(ctx).await;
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
    assert_eq!(
        &k[k.len() - 2..],
        &[EventKind::Usage, EventKind::TurnCompleted]
    );
    let ev = r.rec.0.lock().unwrap();
    assert_eq!(
        ev.last().unwrap().1,
        serde_json::json!({"ok": true, "subtype": "success"})
    );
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
        "--input-format",
        "--output-format",
        "stream-json",
        "--verbose",
        "--include-partial-messages",
        "--replay-user-messages",
        "--permission-prompts",
        "none",
        "--session-id",
    ] {
        assert!(args.contains(&want), "missing {want}: {args:?}");
    }
    let i = args
        .iter()
        .position(|a| *a == "--include-partial-messages")
        .unwrap();
    assert_eq!(args[i + 1], "--replay-user-messages", "{args:?}");
    for bad in [
        "--bare",
        "--dangerously-skip-permissions",
        "bypassPermissions",
        prompt,
    ] {
        assert!(!args.contains(&bad), "unexpected {bad}: {args:?}");
    }
    let i = args.iter().position(|a| *a == "--input-format").unwrap();
    assert_eq!(args[i + 1], "stream-json");
    assert_eq!(
        std::fs::read_to_string(&stdin).unwrap(),
        format!(
            "{{\"type\":\"user\",\"message\":{{\"role\":\"user\",\"content\":\"{prompt}\"}}}}\n"
        )
    );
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
    // No `result` line, so no post-result deadline can race the cancel.
    let bin = fake(
        d.path(),
        &[
            fixture("no_result.jsonl"),
            ("FAKE_CLAUDE_HANG", "1".into()),
            ("FAKE_CLAUDE_SPAWN_CHILD", "1".into()),
            ("FAKE_CLAUDE_CHILD_PID_OUT", pid_file.display().to_string()),
        ],
    );
    let grace = Duration::from_millis(500);
    let cancel = CancellationToken::new();
    let (ctx, _tx) = ctx_with(Arc::new(Rec::default()), "p", cancel.clone());
    let a = adapter(bin, grace);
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
    assert_eq!(r.rec.kinds().last(), Some(&EventKind::TurnCompleted));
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

fn lines(path: &Path) -> Vec<String> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect()
}

/// A conversation driven through the inbox: two user messages on stdin, one
/// `turn.completed` per `result`, and `Finish` closes stdin so the CLI exits.
#[tokio::test]
async fn inbox_messages_become_stdin_lines_until_finish() {
    let d = tempfile::tempdir().unwrap();
    let stdin = d.path().join("stdin.txt");
    let bin = fake(
        d.path(),
        &[
            fixture("text_only.jsonl"),
            ("FAKE_CLAUDE_CONVERSATION", "1".into()),
            ("FAKE_CLAUDE_STDIN_OUT", stdin.display().to_string()),
        ],
    );
    let rec = Arc::new(Rec::default());
    let (ctx, tx) = ctx_with(rec.clone(), "first", CancellationToken::new());
    let a = adapter(bin, Duration::from_secs(1));
    let handle = tokio::spawn(async move { a.run(ctx).await });
    let turns = |rec: &Rec| {
        rec.kinds()
            .iter()
            .filter(|k| **k == EventKind::TurnCompleted)
            .count()
    };
    let wait_turns = async |n: usize| {
        let started = Instant::now();
        while turns(&rec) < n {
            assert!(
                started.elapsed() < Duration::from_secs(5),
                "turn {n} never completed"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    wait_turns(1).await;
    tx.send(AdapterInput::Message("second".into()))
        .await
        .unwrap();
    wait_turns(2).await;
    tx.send(AdapterInput::Finish).await.unwrap();
    let res = tokio::time::timeout(Duration::from_secs(5), handle)
        .await
        .expect("adapter did not end after Finish")
        .unwrap();
    res.unwrap();
    let got = lines(&stdin);
    assert_eq!(got.len(), 2, "{got:?}");
    assert!(got[1].contains("\"content\":\"second\""), "{got:?}");
    // session.started is reported once even though the CLI re-sends init each turn.
    let started = rec
        .kinds()
        .iter()
        .filter(|k| **k == EventKind::SessionStarted)
        .count();
    assert_eq!(started, 1);
}

#[tokio::test]
async fn plugin_dir_and_resume_args() {
    let d = tempfile::tempdir().unwrap();
    let args = d.path().join("args.txt");
    let bin = fake(
        d.path(),
        &[
            fixture("text_only.jsonl"),
            ("FAKE_CLAUDE_ARGS_OUT", args.display().to_string()),
        ],
    );
    let plugin = d.path().join("plugin");
    let rec = Arc::new(Rec::default());
    let (mut ctx, _tx) = ctx_with(rec, "p", CancellationToken::new());
    ctx.finish_after_first_result = true;
    ctx.resume_session_id = Some("abc".into());
    ctx.plugin_dir = Some(plugin.clone());
    adapter(bin, Duration::from_secs(1)).run(ctx).await.unwrap();
    let args = lines(&args);
    let after = |flag: &str| {
        let i = args
            .iter()
            .position(|a| a == flag)
            .unwrap_or_else(|| panic!("missing {flag}: {args:?}"));
        args[i + 1].clone()
    };
    assert_eq!(after("--plugin-dir"), plugin.display().to_string());
    assert_eq!(after("--resume"), "abc");
    assert!(!args.iter().any(|a| a == "--session-id"), "{args:?}");
}

const SCRUB_CHILD: &str = "SUBVISOR_TEST_SCRUB_ENV_OUT";

/// Runs in a child copy of this test binary (see `spawn_env_is_scrubbed`), whose
/// environment carries the variables an outer Claude Code session would leak.
#[tokio::test]
#[ignore = "helper: run only by spawn_env_is_scrubbed"]
async fn spawn_env_is_scrubbed_child() {
    let Some(out) = std::env::var_os(SCRUB_CHILD) else {
        return;
    };
    let d = tempfile::tempdir().unwrap();
    let bin = fake(
        d.path(),
        &[
            fixture("text_only.jsonl"),
            (
                "FAKE_CLAUDE_ENV_OUT",
                PathBuf::from(out).display().to_string(),
            ),
        ],
    );
    run_with(bin, "p", None).await.result.unwrap();
}

/// The agent's environment drops the nested-session markers (`CLAUDECODE`,
/// `CLAUDE_PID`, `CLAUDE_CODE_ENTRYPOINT`, …) but keeps deliberate user
/// configuration, and gains `SUBVISOR_AGENT_ID` (ADR-0003 decision 5). The leaked
/// variables are set on a child test process so this process's environment is
/// never mutated.
#[test]
fn spawn_env_is_scrubbed() {
    let d = tempfile::tempdir().unwrap();
    let out = d.path().join("env.txt");
    let st = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "spawn_env_is_scrubbed_child",
            "--ignored",
            "--quiet",
        ])
        .env(SCRUB_CHILD, &out)
        .env("CLAUDECODE", "1")
        .env("CLAUDE_PID", "1")
        .env("CLAUDE_CODE_ENTRYPOINT", "cli")
        .env("CLAUDE_CODE_SESSION_ID", "s")
        .env("CLAUDE_CODE_CHILD_X", "1")
        .env("CLAUDE_CODE_MESSAGING_Y", "1")
        .env("CLAUDE_CODE_USE_BEDROCK", "1")
        .status()
        .unwrap();
    assert!(st.success(), "child test failed: {st:?}");
    let env = lines(&out);
    assert!(!env.is_empty(), "env dump missing");
    for bad in [
        "CLAUDECODE=",
        "CLAUDE_PID=",
        "CLAUDE_CODE_ENTRYPOINT=",
        "CLAUDE_CODE_SESSION_ID=",
        "CLAUDE_CODE_CHILD_X=",
        "CLAUDE_CODE_MESSAGING_Y=",
    ] {
        assert!(
            !env.iter().any(|l| l.starts_with(bad)),
            "{bad} leaked: {env:?}"
        );
    }
    assert!(
        env.iter().any(|l| l == "SUBVISOR_AGENT_ID=agent_1"),
        "{env:?}"
    );
    // Deliberate user configuration passes through.
    assert!(
        env.iter().any(|l| l == "CLAUDE_CODE_USE_BEDROCK=1"),
        "{env:?}"
    );
}

/// Quotes and newlines in a message stay inside one JSON line.
#[tokio::test]
async fn message_is_escaped_to_one_stdin_line() {
    let d = tempfile::tempdir().unwrap();
    let stdin = d.path().join("stdin.txt");
    let bin = fake(
        d.path(),
        &[
            fixture("text_only.jsonl"),
            ("FAKE_CLAUDE_STDIN_OUT", stdin.display().to_string()),
        ],
    );
    let prompt = "say \"hi\"\nthen {\"type\":\"x\"}\\ done";
    run_with(bin, prompt, None).await.result.unwrap();
    let got = lines(&stdin);
    assert_eq!(got.len(), 1, "{got:?}");
    let v: Value = serde_json::from_str(&got[0]).unwrap();
    assert_eq!(v["type"], "user");
    assert_eq!(v["message"]["content"], prompt);
}

/// The CLI dying between turns (stdin still open) is a process failure, not
/// the previous turn's success.
#[tokio::test]
async fn cli_exit_with_stdin_open_is_process_error() {
    let d = tempfile::tempdir().unwrap();
    let bin = fake(
        d.path(),
        &[
            fixture("text_only.jsonl"),
            ("FAKE_CLAUDE_CONVERSATION", "1".into()),
            ("FAKE_CLAUDE_EXIT_AFTER_TURNS", "1".into()),
            ("FAKE_CLAUDE_EXIT", "3".into()),
            ("FAKE_CLAUDE_STDERR", "crashed".into()),
        ],
    );
    let rec = Arc::new(Rec::default());
    let (ctx, _tx) = ctx_with(rec, "p", CancellationToken::new());
    let res = tokio::time::timeout(
        Duration::from_secs(5),
        adapter(bin, Duration::from_secs(1)).run(ctx),
    )
    .await
    .expect("run did not end");
    match res {
        Err(AdapterError::Process {
            exit_code,
            stderr_tail,
        }) => {
            assert_eq!(exit_code, Some(3));
            assert!(stderr_tail.contains("crashed"), "{stderr_tail}");
        }
        other => panic!("unexpected: {other:?}"),
    }
}

fn count(rec: &Rec, kind: EventKind) -> usize {
    rec.kinds().iter().filter(|k| **k == kind).count()
}

async fn wait_count(rec: &Rec, kind: EventKind, n: usize) {
    let started = Instant::now();
    while count(rec, kind) < n {
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "never saw {n} {kind:?}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// Claude Code 2.1.336 folds a message sent mid-turn into the current turn:
/// one `result` for both messages (ADR-0003 finding 4b). That turn settles the
/// conversation, so `Finish` then ends the run with the turn's outcome.
#[tokio::test]
async fn merged_mid_turn_message_settles_with_one_result() {
    let d = tempfile::tempdir().unwrap();
    let stdin = d.path().join("stdin.txt");
    let bin = fake(
        d.path(),
        &[
            fixture("tool_use.jsonl"),
            ("FAKE_CLAUDE_CONVERSATION", "1".into()),
            ("FAKE_CLAUDE_MERGE", "1".into()),
            ("FAKE_CLAUDE_STDIN_OUT", stdin.display().to_string()),
        ],
    );
    let rec = Arc::new(Rec::default());
    let (ctx, tx) = ctx_with(rec.clone(), "create c.txt", CancellationToken::new());
    let a = adapter(bin, Duration::from_secs(1));
    let handle = tokio::spawn(async move { a.run(ctx).await });
    // Mid-turn: the tool call has run, the turn has not ended.
    wait_count(&rec, EventKind::ToolCallCompleted, 1).await;
    assert_eq!(count(&rec, EventKind::TurnCompleted), 0);
    tx.send(AdapterInput::Message("reply done".into()))
        .await
        .unwrap();
    wait_count(&rec, EventKind::TurnCompleted, 1).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(count(&rec, EventKind::TurnCompleted), 1);
    assert_eq!(*rec.1.lock().unwrap(), vec![2]);
    assert!(!handle.is_finished(), "conversation ended before Finish");
    tx.send(AdapterInput::Finish).await.unwrap();
    let res = tokio::time::timeout(Duration::from_secs(5), handle)
        .await
        .expect("adapter did not end after Finish")
        .unwrap();
    res.unwrap();
    let got = lines(&stdin);
    assert_eq!(got.len(), 2, "{got:?}");
    assert!(got[0].contains("\"content\":\"create c.txt\""), "{got:?}");
    assert!(got[1].contains("\"content\":\"reply done\""), "{got:?}");
    // Replayed user messages are not output; tool results still are.
    assert_eq!(count(&rec, EventKind::MessageUser), 0);
    assert_eq!(count(&rec, EventKind::ToolCallCompleted), 1);
}

/// `subvisor run` (`finish_after_first_result`) with a merged turn: the one result
/// answers everything sent, so stdin closes and the run succeeds.
#[tokio::test]
async fn merged_turn_ends_one_shot_run() {
    let d = tempfile::tempdir().unwrap();
    let bin = fake(
        d.path(),
        &[
            fixture("tool_use.jsonl"),
            ("FAKE_CLAUDE_CONVERSATION", "1".into()),
            ("FAKE_CLAUDE_MERGE", "1".into()),
        ],
    );
    let rec = Arc::new(Rec::default());
    let (mut ctx, tx) = ctx_with(rec.clone(), "p", CancellationToken::new());
    ctx.finish_after_first_result = true;
    let a = adapter(bin, Duration::from_secs(1));
    let handle = tokio::spawn(async move { a.run(ctx).await });
    wait_count(&rec, EventKind::ToolCallCompleted, 1).await;
    tx.send(AdapterInput::Message("more".into())).await.unwrap();
    let res = tokio::time::timeout(Duration::from_secs(5), handle)
        .await
        .expect("one-shot run did not end after its merged turn")
        .unwrap();
    res.unwrap();
    assert_eq!(count(&rec, EventKind::TurnCompleted), 1);
}

/// A message sent after a turn ended is still its own turn: two results, each
/// answering one message.
#[tokio::test]
async fn separate_turns_still_two_results() {
    let d = tempfile::tempdir().unwrap();
    let stdin = d.path().join("stdin.txt");
    let bin = fake(
        d.path(),
        &[
            fixture("tool_use.jsonl"),
            ("FAKE_CLAUDE_CONVERSATION", "1".into()),
            ("FAKE_CLAUDE_STDIN_OUT", stdin.display().to_string()),
        ],
    );
    let rec = Arc::new(Rec::default());
    let (ctx, tx) = ctx_with(rec.clone(), "first", CancellationToken::new());
    let a = adapter(bin, Duration::from_secs(1));
    let handle = tokio::spawn(async move { a.run(ctx).await });
    wait_count(&rec, EventKind::TurnCompleted, 1).await;
    tx.send(AdapterInput::Message("second".into()))
        .await
        .unwrap();
    wait_count(&rec, EventKind::TurnCompleted, 2).await;
    tx.send(AdapterInput::Finish).await.unwrap();
    let res = tokio::time::timeout(Duration::from_secs(5), handle)
        .await
        .expect("adapter did not end after Finish")
        .unwrap();
    res.unwrap();
    assert_eq!(count(&rec, EventKind::TurnCompleted), 2);
    assert_eq!(*rec.1.lock().unwrap(), vec![1, 1]);
    assert_eq!(lines(&stdin).len(), 2);
    assert_eq!(count(&rec, EventKind::MessageUser), 0);
    assert_eq!(count(&rec, EventKind::ToolCallCompleted), 2);
}

/// The CLI dying after consuming a message but before that turn's result is a
/// process failure, even though every message sent was acknowledged.
#[tokio::test]
async fn exit_after_replay_without_result_is_process_error() {
    let d = tempfile::tempdir().unwrap();
    let bin = fake(
        d.path(),
        &[fixture("no_result.jsonl"), ("FAKE_CLAUDE_EXIT", "0".into())],
    );
    let rec = Arc::new(Rec::default());
    let (mut ctx, _tx) = ctx_with(rec, "p", CancellationToken::new());
    ctx.finish_after_first_result = true;
    let res = tokio::time::timeout(
        Duration::from_secs(5),
        adapter(bin, Duration::from_secs(1)).run(ctx),
    )
    .await
    .expect("run did not end");
    assert!(matches!(res, Err(AdapterError::Process { .. })), "{res:?}");
}

/// A `result` with no replayed message since the previous one (e.g. an error
/// before the message was consumed) answers one message, as before replays.
#[tokio::test]
async fn result_without_replay_answers_one_message() {
    let d = tempfile::tempdir().unwrap();
    let bin = fake(
        d.path(),
        &[
            fixture("text_only.jsonl"),
            ("FAKE_CLAUDE_CONVERSATION", "1".into()),
            ("FAKE_CLAUDE_NO_REPLAY", "1".into()),
        ],
    );
    let rec = Arc::new(Rec::default());
    let (ctx, tx) = ctx_with(rec.clone(), "first", CancellationToken::new());
    let a = adapter(bin, Duration::from_secs(1));
    let handle = tokio::spawn(async move { a.run(ctx).await });
    wait_count(&rec, EventKind::TurnCompleted, 1).await;
    tx.send(AdapterInput::Message("second".into()))
        .await
        .unwrap();
    wait_count(&rec, EventKind::TurnCompleted, 2).await;
    tx.send(AdapterInput::Finish).await.unwrap();
    let res = tokio::time::timeout(Duration::from_secs(5), handle)
        .await
        .expect("adapter did not end after Finish")
        .unwrap();
    res.unwrap();
    assert_eq!(*rec.1.lock().unwrap(), vec![1, 1]);
}

/// The fake CLI in background mode (see `fake-claude.sh`): a first turn
/// that launches a background subagent, held after its `result` until the
/// returned gate file exists, then the unprompted handback turn. Returns the
/// binary, the gate, the stdin-closed marker and the log of whether stdin
/// was open at `background_tasks_changed []`.
fn background_fake(dir: &Path) -> (PathBuf, PathBuf, PathBuf, PathBuf) {
    let (gate, closed, log) = (
        dir.join("gate"),
        dir.join("stdin-closed"),
        dir.join("bg.log"),
    );
    let bin = fake(
        dir,
        &[
            fixture("background_subagent.jsonl"),
            ("FAKE_CLAUDE_BACKGROUND", "1".into()),
            ("FAKE_CLAUDE_GATE", gate.display().to_string()),
            ("FAKE_CLAUDE_STDIN_CLOSED", closed.display().to_string()),
            ("FAKE_CLAUDE_BG_LOG", log.display().to_string()),
        ],
    );
    (bin, gate, closed, log)
}

/// Background subagents (ADR-0003 finding 9c): the handback turn's `result`
/// follows no message Subvisor sent, so it answers none; the background task
/// count and the subagent's notification reach the sink.
#[tokio::test]
async fn handback_result_is_zero_message_turn() {
    let d = tempfile::tempdir().unwrap();
    let (bin, gate, _, _) = background_fake(d.path());
    std::fs::write(&gate, "").unwrap();
    let rec = Arc::new(Rec::default());
    let (ctx, tx) = ctx_with(rec.clone(), "launch", CancellationToken::new());
    let a = adapter(bin, Duration::from_secs(1));
    let handle = tokio::spawn(async move { a.run(ctx).await });
    wait_count(&rec, EventKind::TurnCompleted, 2).await;
    tx.send(AdapterInput::Finish).await.unwrap();
    let res = tokio::time::timeout(Duration::from_secs(5), handle)
        .await
        .expect("adapter did not end after Finish")
        .unwrap();
    res.unwrap();
    assert_eq!(*rec.1.lock().unwrap(), vec![1, 0]);
    assert_eq!(*rec.2.lock().unwrap(), vec![1, 0]);
    assert_eq!(
        *rec.3.lock().unwrap(),
        vec![(
            "afd34d4195ba58e55".to_string(),
            "completed".to_string(),
            "done A".to_string()
        )]
    );
}

/// `Finish` while a background subagent runs keeps stdin open (and the
/// process alive) until `background_tasks_changed []`; the run then ends
/// with the handback turn's outcome.
#[tokio::test]
async fn finish_waits_for_background_tasks() {
    let d = tempfile::tempdir().unwrap();
    let (bin, gate, closed, log) = background_fake(d.path());
    let rec = Arc::new(Rec::default());
    let (ctx, tx) = ctx_with(rec.clone(), "launch", CancellationToken::new());
    let a = adapter(bin, Duration::from_millis(300));
    let handle = tokio::spawn(async move { a.run(ctx).await });
    wait_count(&rec, EventKind::TurnCompleted, 1).await;
    tx.send(AdapterInput::Finish).await.unwrap();
    // Longer than the kill grace: a lingering process would be killed by now.
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert!(!closed.exists(), "stdin closed while the subagent ran");
    assert!(!handle.is_finished(), "run ended while the subagent ran");
    std::fs::write(&gate, "").unwrap();
    let res = tokio::time::timeout(Duration::from_secs(5), handle)
        .await
        .expect("run did not end after the background task")
        .unwrap();
    res.unwrap();
    assert_eq!(std::fs::read_to_string(&log).unwrap(), "stdin open\n");
    assert!(closed.exists(), "stdin never closed");
    assert_eq!(*rec.1.lock().unwrap(), vec![1, 0]);
}

/// `subvisor run` (`finish_after_first_result`): the first `result` comes while
/// the background subagent runs, so the run waits for it and its handback.
#[tokio::test]
async fn one_shot_run_waits_for_background_tasks() {
    let d = tempfile::tempdir().unwrap();
    let (bin, gate, closed, log) = background_fake(d.path());
    let rec = Arc::new(Rec::default());
    let (mut ctx, _tx) = ctx_with(rec.clone(), "launch", CancellationToken::new());
    ctx.finish_after_first_result = true;
    let a = adapter(bin, Duration::from_millis(300));
    let handle = tokio::spawn(async move { a.run(ctx).await });
    wait_count(&rec, EventKind::TurnCompleted, 1).await;
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert!(!closed.exists(), "stdin closed while the subagent ran");
    assert!(!handle.is_finished(), "run ended while the subagent ran");
    std::fs::write(&gate, "").unwrap();
    let res = tokio::time::timeout(Duration::from_secs(5), handle)
        .await
        .expect("run did not end after the background task")
        .unwrap();
    res.unwrap();
    assert_eq!(std::fs::read_to_string(&log).unwrap(), "stdin open\n");
    assert_eq!(count(&rec, EventKind::TurnCompleted), 2);
}

/// *Done* after `background_tasks_changed []` but before the handback
/// turn's `result`: that turn is still under way, so the run waits for it
/// instead of killing it after the kill grace.
#[tokio::test]
async fn finish_during_handback_turn_waits_for_it() {
    let d = tempfile::tempdir().unwrap();
    let handback_gate = d.path().join("handback-gate");
    let (gate, closed) = (d.path().join("gate"), d.path().join("stdin-closed"));
    let bin = fake(
        d.path(),
        &[
            fixture("background_subagent.jsonl"),
            ("FAKE_CLAUDE_BACKGROUND", "1".into()),
            ("FAKE_CLAUDE_GATE", gate.display().to_string()),
            (
                "FAKE_CLAUDE_HANDBACK_GATE",
                handback_gate.display().to_string(),
            ),
            ("FAKE_CLAUDE_STDIN_CLOSED", closed.display().to_string()),
        ],
    );
    std::fs::write(&gate, "").unwrap();
    let rec = Arc::new(Rec::default());
    let (ctx, tx) = ctx_with(rec.clone(), "launch", CancellationToken::new());
    let a = adapter(bin, Duration::from_millis(300));
    let handle = tokio::spawn(async move { a.run(ctx).await });
    let started = Instant::now();
    while *rec.2.lock().unwrap() != vec![1, 0] {
        assert!(started.elapsed() < Duration::from_secs(5), "never saw []");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(count(&rec, EventKind::TurnCompleted), 1);
    tx.send(AdapterInput::Finish).await.unwrap();
    // Longer than the kill grace: a lingering process would be killed by now.
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert!(!handle.is_finished(), "the handback turn was cut short");
    std::fs::write(&handback_gate, "").unwrap();
    let res = tokio::time::timeout(Duration::from_secs(5), handle)
        .await
        .expect("run did not end after the handback turn")
        .unwrap();
    res.unwrap();
    assert_eq!(*rec.1.lock().unwrap(), vec![1, 0]);
    assert!(closed.exists());
}

/// A handback turn's `result` (no replay) while a message sent meanwhile is
/// still pending answers no message: the message's own turn is yet to come.
#[tokio::test]
async fn handback_result_with_message_pending_answers_none() {
    let d = tempfile::tempdir().unwrap();
    let (bin, gate, _, _) = background_fake(d.path());
    let rec = Arc::new(Rec::default());
    let cancel = CancellationToken::new();
    let (ctx, tx) = ctx_with(rec.clone(), "launch", cancel.clone());
    let a = adapter(bin, Duration::from_millis(300));
    let handle = tokio::spawn(async move { a.run(ctx).await });
    wait_count(&rec, EventKind::TurnCompleted, 1).await;
    tx.send(AdapterInput::Message("more".into())).await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    std::fs::write(&gate, "").unwrap();
    wait_count(&rec, EventKind::TurnCompleted, 2).await;
    assert_eq!(*rec.1.lock().unwrap(), vec![1, 0]);
    cancel.cancel();
    let res = tokio::time::timeout(Duration::from_secs(5), handle)
        .await
        .expect("run did not end on cancel")
        .unwrap();
    assert!(matches!(res, Err(AdapterError::Cancelled)), "{res:?}");
}
