//! Subprocess lifecycle for one `claude -p` conversation.

use std::collections::VecDeque;
use std::process::{ExitStatus, Stdio};
use std::sync::{Arc, Mutex};

use serde_json::Value;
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

/// Variables an enclosing Claude Code session leaks into its children. Agents
/// inheriting them are not saved and cannot be resumed (ADR-0003 decision 5).
fn is_inherited_claude_var(name: &str) -> bool {
    name == "CLAUDECODE" || name == "CLAUDE_PID" || name.starts_with("CLAUDE_CODE_")
}

fn scrub_env(cmd: &mut Command, agent_id: &str) {
    for (name, _) in std::env::vars_os() {
        if name.to_str().is_some_and(is_inherited_claude_var) {
            cmd.env_remove(&name);
        }
    }
    cmd.env("HELM_AGENT_ID", agent_id);
}

pub(super) async fn run(cfg: &ClaudeCodeConfig, mut ctx: RunContext) -> Result<(), AdapterError> {
    let Some(bin) = find_claude(cfg.binary.as_deref()) else {
        return Err(AdapterError::Unavailable(
            "Claude Code (claude) not found on PATH — install it and sign in, or set HELM_CLAUDE_BIN"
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
    // Messages sent whose `result` has not arrived yet (a message sent mid-turn
    // is answered as its own turn, ADR-0003 finding 4).
    let mut pending: u64 = 1;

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

    // Set once stdin is closed and every message has its `result`: claude then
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
                break finish(&mut child, &mapper, (&tail, &stderr_task), &ctx.cancel, pgid, linger, cfg).await;
            }
            msg = ctx.inbox.recv(), if input.is_some() => match msg {
                Some(AdapterInput::Message(text)) => {
                    if let Some(tx) = &input {
                        let _ = tx.send(user_line(&text));
                        pending += 1;
                    }
                }
                Some(AdapterInput::Finish) | None => {
                    input = None;
                    if pending == 0 {
                        start_linger(&mut linger);
                    }
                }
            },
            line = lines.next_line() => match line {
                Ok(Some(line)) => {
                    let results = mapper.results();
                    for (kind, payload, usage) in mapper.map_line(&line) {
                        tokio::select! {
                            () = ctx.cancel.cancelled() => {
                                terminate(&mut child, pgid, cfg).await;
                                write.abort();
                                stderr_task.abort();
                                return Err(AdapterError::Cancelled);
                            }
                            r = ctx.sink.emit(kind, payload, usage) => {
                                if let Err(e) = r {
                                    terminate(&mut child, pgid, cfg).await;
                                    write.abort();
                                    stderr_task.abort();
                                    return Err(e.into());
                                }
                            }
                        }
                    }
                    if mapper.results() > results {
                        pending = pending.saturating_sub(1);
                        if ctx.finish_after_first_result {
                            input = None;
                        }
                        if input.is_none() && pending == 0 {
                            start_linger(&mut linger);
                        }
                    }
                }
                Ok(None) => break finish(&mut child, &mapper, (&tail, &stderr_task), &ctx.cancel, pgid, linger, cfg).await,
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

/// Stdout hit EOF: wait for exit and decide the outcome.
async fn finish(
    child: &mut Child,
    mapper: &Mapper,
    (tail, stderr_task): (&Tail, &tokio::task::JoinHandle<()>),
    cancel: &CancellationToken,
    pgid: Option<u32>,
    linger: Option<tokio::time::Instant>,
    cfg: &ClaudeCodeConfig,
) -> Result<(), AdapterError> {
    // With a recorded outcome the wait is bounded: by the post-result deadline
    // once stdin is closed, else (the CLI closed stdout on its own) by `kill_grace`.
    let linger = linger.or_else(|| {
        mapper
            .outcome()
            .map(|_| tokio::time::Instant::now() + cfg.kill_grace)
    });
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
    match mapper.outcome() {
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
