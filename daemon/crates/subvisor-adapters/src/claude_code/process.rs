//! Subprocess lifecycle for one `claude -p` conversation.

use std::collections::VecDeque;
use std::process::{ExitStatus, Stdio};
use std::sync::{Arc, Mutex};

use serde_json::Value;
use subvisor_protocol::EventKind;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::ClaudeCodeConfig;
use super::locate::{claude_version, find_claude};
use super::mapper::Mapper;
use crate::{AdapterError, AdapterInput, RunContext};

const STDERR_TAIL_BYTES: usize = 2048;

type Tail = Arc<Mutex<VecDeque<u8>>>;

/// One stream-json user message line (ADR-0003 finding 4).
fn user_line(text: &str) -> String {
    format!(
        "{{\"type\":\"user\",\"message\":{{\"role\":\"user\",\"content\":{}}}}}\n",
        Value::String(text.to_string())
    )
}

/// Nested-session markers an enclosing Claude Code session leaks into its
/// children; agents inheriting them are not saved and cannot be resumed
/// (ADR-0003 decision 5). Deliberate user configuration such as
/// `CLAUDE_CODE_USE_BEDROCK` or `CLAUDE_CODE_OAUTH_TOKEN` is kept.
const INHERITED_SESSION_VARS: &[&str] = &[
    "CLAUDECODE",
    "CLAUDE_PID",
    "CLAUDE_AGENT_SDK_VERSION",
    "CLAUDE_EFFORT",
    "CLAUDE_CODE_ENTRYPOINT",
    "CLAUDE_CODE_EXECPATH",
    "CLAUDE_CODE_SESSION_ID",
    "CLAUDE_CODE_SESSION_ATTENDED",
    "CLAUDE_CODE_EMIT_STARTUP_TIMING",
    "CLAUDE_CODE_STARTUP_FAILURE_RESULTS",
    "CLAUDE_CODE_QUESTION_PREVIEW_FORMAT",
    "CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING",
    "CLAUDE_CODE_ENABLE_TASKS",
];
/// Prefixes of the same kind of marker (see [`INHERITED_SESSION_VARS`]).
const INHERITED_SESSION_PREFIXES: &[&str] = &["CLAUDE_CODE_CHILD_", "CLAUDE_CODE_MESSAGING_"];

fn is_inherited_claude_var(name: &str) -> bool {
    INHERITED_SESSION_VARS.contains(&name)
        || INHERITED_SESSION_PREFIXES
            .iter()
            .any(|p| name.starts_with(p))
}

fn scrub_env(cmd: &mut Command, agent_id: &str) {
    for (name, _) in std::env::vars_os() {
        if name.to_str().is_some_and(is_inherited_claude_var) {
            cmd.env_remove(&name);
        }
    }
    cmd.env("SUBVISOR_AGENT_ID", agent_id);
}

pub(super) async fn run(cfg: &ClaudeCodeConfig, mut ctx: RunContext) -> Result<(), AdapterError> {
    let Some(bin) = find_claude(cfg.binary.as_deref()) else {
        return Err(AdapterError::Unavailable(
            "Claude Code (claude) not found on PATH — install it and sign in, or set SUBVISOR_CLAUDE_BIN"
                .into(),
        ));
    };
    let cli_version = tokio::select! {
        () = ctx.cancel.cancelled() => return Err(AdapterError::Cancelled),
        v = claude_version(&bin) => v,
    };

    let mut cmd = Command::new(&bin);
    cmd.args([
        "-p",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--verbose",
        "--include-partial-messages",
        "--replay-user-messages",
        "--permission-prompts",
        "none",
    ]);
    match &ctx.resume_session_id {
        Some(id) => cmd.arg("--resume").arg(id),
        None => cmd
            .arg("--session-id")
            .arg(uuid::Uuid::new_v4().to_string()),
    };
    if let Some(model) = &ctx.model {
        cmd.arg("--model").arg(model);
    }
    if let Some(dir) = &ctx.plugin_dir {
        cmd.arg("--plugin-dir").arg(dir);
    }
    scrub_env(&mut cmd, &ctx.agent_id);
    cmd.current_dir(&ctx.cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    cmd.process_group(0);

    let mut child = cmd
        .spawn()
        .map_err(|e| AdapterError::Internal(anyhow::anyhow!("failed to spawn claude: {e}")))?;
    let pgid = child.id();

    let (Some(mut stdin), Some(stdout), Some(mut stderr)) =
        (child.stdin.take(), child.stdout.take(), child.stderr.take())
    else {
        return Err(AdapterError::Internal(anyhow::anyhow!(
            "claude pipes unavailable"
        )));
    };

    // User messages go on stdin (never argv), one JSON line each. Stdin stays
    // open until `Finish`; dropping `input` closes it (EOF ends the CLI).
    let (input_tx, mut input_rx) = mpsc::unbounded_channel::<String>();
    let write = tokio::spawn(async move {
        while let Some(line) = input_rx.recv().await {
            // A fast-exiting child may close the pipe first; that is not an error here.
            if stdin.write_all(line.as_bytes()).await.is_err() || stdin.flush().await.is_err() {
                return;
            }
        }
        let _ = stdin.shutdown().await;
    });
    // The writer task holds the receiver until stdin closes, so this cannot fail.
    let _ = input_tx.send(user_line(&ctx.prompt));
    let mut input = Some(input_tx);
    // Sent versus acknowledged (ADR-0003 finding 4b): a message sent mid-turn
    // may be answered as its own turn or folded into the current one, so
    // `result` lines do not pair with messages. `--replay-user-messages` echoes
    // each message as the CLI consumes it (before the `result` of the turn that
    // consumed it). `sent`: written to stdin; `acked`: echoed back.
    let mut sent: u64 = 1;
    let mut acked: u64 = 0;
    // `acked` at the latest `result`; the difference is what that turn answered.
    let mut acked_at_result: u64 = 0;
    // The latest line of note was a `result` and every message sent had been
    // consumed by then: no turn is under way.
    let mut turn_settled = false;
    // A background subagent's `task_notification` came, and no `result`
    // since: its handback turn is due or under way (finding 9c). Cleared at
    // the next `result`, which may also fold in several handbacks.
    let mut handback_pending = false;
    // Every message sent has its `result` and no background subagent runs:
    // the conversation ended normally if the process exits now.
    let ended =
        |turn_settled: bool, mapper: &Mapper| turn_settled && mapper.background_tasks() == 0;
    // ... and no handback turn is due either: only then may the process be
    // given `kill_grace` to exit (ADR-0003 findings 4b and 9c).
    let settled = |turn_settled: bool, handback_pending: bool, mapper: &Mapper| {
        ended(turn_settled, mapper) && !handback_pending
    };
    // `Finish` (or a one-shot run's first `result`) came while background
    // tasks ran: stdin closes once they are done.
    let mut finish_deferred = false;

    let tail: Tail = Arc::default();
    let tail_w = tail.clone();
    let stderr_task = tokio::spawn(async move {
        let mut buf = [0u8; 1024];
        while let Ok(n) = stderr.read(&mut buf).await {
            if n == 0 {
                break;
            }
            let mut t = tail_w.lock().unwrap_or_else(|p| p.into_inner());
            t.extend(&buf[..n]);
            while t.len() > STDERR_TAIL_BYTES {
                t.pop_front();
            }
        }
    });

    let mut mapper = Mapper::new(ctx.cwd.display().to_string(), cli_version);
    let mut lines = BufReader::new(stdout).lines();

    // Set once stdin is closed and the conversation is settled: claude then
    // gets `kill_grace` to exit before its process group is killed.
    let mut linger: Option<tokio::time::Instant> = None;
    let grace = cfg.kill_grace;
    let start_linger = |linger: &mut Option<tokio::time::Instant>| {
        linger.get_or_insert_with(|| tokio::time::Instant::now() + grace);
    };
    let res = loop {
        tokio::select! {
            () = ctx.cancel.cancelled() => {
                terminate(&mut child, pgid, cfg).await;
                break Err(AdapterError::Cancelled);
            }
            () = async { tokio::time::sleep_until(linger.unwrap_or_else(tokio::time::Instant::now)).await },
                if linger.is_some() =>
            {
                kill_group(pgid);
                break finish(&mut child, mapper.outcome(), (&tail, &stderr_task), &ctx.cancel, pgid, linger, cfg).await;
            }
            msg = ctx.inbox.recv(), if input.is_some() && !finish_deferred => match msg {
                Some(AdapterInput::Message(text)) => {
                    if let Some(tx) = &input {
                        let _ = tx.send(user_line(&text));
                        sent += 1;
                        turn_settled = false;
                    }
                }
                Some(AdapterInput::Finish) | None => {
                    if mapper.background_tasks() > 0 {
                        finish_deferred = true;
                    } else {
                        input = None;
                        if settled(turn_settled, handback_pending, &mapper) {
                            start_linger(&mut linger);
                        }
                    }
                }
            },
            line = lines.next_line() => match line {
                Ok(Some(line)) => {
                    let (results, replays) = (mapper.results(), mapper.replays());
                    let background = mapper.background_tasks();
                    let mapped = mapper.map_line(&line);
                    if mapper.replays() > replays {
                        acked = (acked + (mapper.replays() - replays)).min(sent);
                        turn_settled = false;
                    }
                    let is_result = mapper.results() > results;
                    let notifications = mapper.take_task_notifications();
                    let mut answered = 0;
                    if is_result {
                        // No echo since the previous `result`: a handback turn
                        // Claude Code ran on its own (finding 9c) if one was
                        // due, which answered no message, even with one
                        // pending. Otherwise (e.g. an error before the message
                        // was consumed) the turn answered one message, as
                        // without replays; with nothing pending, none.
                        if acked == acked_at_result && acked < sent && !handback_pending {
                            acked += 1;
                        }
                        handback_pending = false;
                        answered = u32::try_from(acked - acked_at_result).unwrap_or(u32::MAX);
                        acked_at_result = acked;
                        turn_settled = acked == sent;
                    }
                    if mapper.background_tasks() != background {
                        ctx.sink.background_tasks(mapper.background_tasks()).await;
                    }
                    if !notifications.is_empty() {
                        handback_pending = true;
                    }
                    for n in notifications {
                        ctx.sink.task_notification(&n.task_id, &n.status, &n.summary).await;
                    }
                    for (kind, payload, usage) in mapped {
                        let emit = if kind == EventKind::TurnCompleted {
                            ctx.sink.turn_completed(payload, answered)
                        } else {
                            ctx.sink.emit(kind, payload, usage)
                        };
                        tokio::select! {
                            () = ctx.cancel.cancelled() => {
                                terminate(&mut child, pgid, cfg).await;
                                write.abort();
                                stderr_task.abort();
                                return Err(AdapterError::Cancelled);
                            }
                            r = emit => {
                                if let Err(e) = r {
                                    terminate(&mut child, pgid, cfg).await;
                                    write.abort();
                                    stderr_task.abort();
                                    return Err(e.into());
                                }
                            }
                        }
                    }
                    // A one-shot run ends after its first settled `result`,
                    // or, if background tasks still run then, once they are done.
                    if is_result && turn_settled && ctx.finish_after_first_result && input.is_some() {
                        finish_deferred = true;
                    }
                    if finish_deferred && mapper.background_tasks() == 0 {
                        finish_deferred = false;
                        input = None;
                    }
                    if is_result
                        && input.is_none()
                        && settled(turn_settled, handback_pending, &mapper)
                    {
                        start_linger(&mut linger);
                    }
                }
                Ok(None) => {
                    // Stdout ended. Only after `Finish` with the conversation settled
                    // is that the normal end; otherwise (stdin open, a message not
                    // consumed, or a consumed one without its `result`) the CLI died
                    // mid-conversation and an earlier turn's success must not be
                    // reported as the outcome.
                    let expected = input.is_none() && ended(turn_settled, &mapper);
                    let outcome = if expected { mapper.outcome() } else { None };
                    // Once a result was seen, the exit wait is bounded either way.
                    let deadline = linger.or_else(|| {
                        (mapper.results() > 0).then(|| tokio::time::Instant::now() + grace)
                    });
                    break finish(&mut child, outcome, (&tail, &stderr_task), &ctx.cancel, pgid, deadline, cfg).await;
                }
                Err(e) => {
                    terminate(&mut child, pgid, cfg).await;
                    break Err(AdapterError::Protocol(format!("reading claude stdout: {e}")));
                }
            }
        }
    };
    // Whatever happened, nothing in the agent's process group may outlive the run.
    kill_group(pgid);
    write.abort();
    stderr_task.abort();
    res
}

/// Stdout hit EOF (or the post-result deadline passed): wait for exit and decide
/// the outcome. `outcome` is the last turn's result if the run ended normally,
/// `None` for an unexpected end (reported as a process failure).
async fn finish(
    child: &mut Child,
    outcome: Option<Result<(), String>>,
    (tail, stderr_task): (&Tail, &tokio::task::JoinHandle<()>),
    cancel: &CancellationToken,
    pgid: Option<u32>,
    linger: Option<tokio::time::Instant>,
    cfg: &ClaudeCodeConfig,
) -> Result<(), AdapterError> {
    // With a deadline (a result was seen) the wait for exit is bounded.
    let wait = async {
        match linger {
            Some(deadline) => match tokio::time::timeout_at(deadline, child.wait()).await {
                Ok(s) => s.ok(),
                Err(_) => {
                    kill_group(pgid);
                    child.wait().await.ok()
                }
            },
            None => child.wait().await.ok(),
        }
    };
    let status: Option<ExitStatus> = tokio::select! {
        () = cancel.cancelled() => {
            terminate(child, pgid, cfg).await;
            return Err(AdapterError::Cancelled);
        }
        s = wait => s,
    };
    // Let the stderr reader drain what the exited process wrote.
    let _ = tokio::time::timeout(std::time::Duration::from_millis(500), async {
        while !stderr_task.is_finished() {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await;
    match outcome {
        Some(Ok(())) => Ok(()),
        Some(Err(msg)) => Err(AdapterError::Agent(msg)),
        None => {
            let bytes: Vec<u8> = tail
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .iter()
                .copied()
                .collect();
            Err(AdapterError::Process {
                exit_code: status.and_then(|s| s.code()),
                stderr_tail: String::from_utf8_lossy(&bytes).trim().to_string(),
            })
        }
    }
}

/// SIGKILL the whole process group; a group that is already gone (ESRCH) is fine.
fn kill_group(pgid: Option<u32>) {
    #[cfg(unix)]
    {
        use nix::sys::signal::{Signal, killpg};
        use nix::unistd::Pid;
        if let Some(pgid) = pgid.and_then(|p| i32::try_from(p).ok()) {
            let _ = killpg(Pid::from_raw(pgid), Signal::SIGKILL);
        }
    }
    #[cfg(not(unix))]
    let _ = pgid;
}

/// Stop the child and its whole process group: SIGINT, grace period, then SIGKILL.
async fn terminate(child: &mut Child, pgid: Option<u32>, cfg: &ClaudeCodeConfig) {
    #[cfg(unix)]
    {
        use nix::sys::signal::{Signal, killpg};
        use nix::unistd::Pid;
        if let Some(pgid) = pgid.and_then(|p| i32::try_from(p).ok()) {
            let pg = Pid::from_raw(pgid);
            let _ = killpg(pg, Signal::SIGINT);
            let exited = tokio::time::timeout(cfg.kill_grace, child.wait())
                .await
                .is_ok();
            // Descendants may ignore SIGINT or outlive the leader; always finish the group.
            let _ = killpg(pg, Signal::SIGKILL);
            if !exited {
                let _ = child.wait().await;
            }
            return;
        }
    }
    let _ = (pgid, cfg);
    let _ = child.kill().await;
}
