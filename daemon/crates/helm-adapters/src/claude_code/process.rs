//! Subprocess lifecycle for one `claude -p` run.

use std::collections::VecDeque;
use std::process::{ExitStatus, Stdio};
use std::sync::{Arc, Mutex};

use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio_util::sync::CancellationToken;

use super::ClaudeCodeConfig;
use super::locate::{claude_version, find_claude};
use super::mapper::Mapper;
use crate::{AdapterError, RunContext};

const STDERR_TAIL_BYTES: usize = 2048;

type Tail = Arc<Mutex<VecDeque<u8>>>;

pub(super) async fn run(cfg: &ClaudeCodeConfig, ctx: RunContext) -> Result<(), AdapterError> {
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
        "--output-format",
        "stream-json",
        "--verbose",
        "--include-partial-messages",
        "--permission-prompts",
        "none",
        "--session-id",
    ])
    .arg(uuid::Uuid::new_v4().to_string());
    if let Some(model) = &ctx.model {
        cmd.arg("--model").arg(model);
    }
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

    // Prompt goes on stdin (never argv), then stdin is closed.
    let prompt = ctx.prompt.clone();
    let write = tokio::spawn(async move {
        // A fast-exiting child may close the pipe first; that is not an error here.
        let _ = stdin.write_all(prompt.as_bytes()).await;
        let _ = stdin.shutdown().await;
    });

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

    // Set once the `result` line has been seen: claude then gets `kill_grace` to close
    // stdout and exit before its process group is killed.
    let mut linger: Option<tokio::time::Instant> = None;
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
            line = lines.next_line() => match line {
                Ok(Some(line)) => {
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
                    if linger.is_none() && mapper.outcome().is_some() {
                        linger = Some(tokio::time::Instant::now() + cfg.kill_grace);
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
    // With a recorded outcome the wait is bounded by the post-result deadline.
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
