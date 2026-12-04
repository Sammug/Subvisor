//! Controlling a terminal session (the developer's own `claude`, observed via
//! hooks) from Helm (ADR-0003 decision 4):
//!
//! - **Queued messages** are delivered when the turn ends: the `Stop` hook
//!   blocks with them as its reason, which continues the turn (finding 3).
//! - **Stop** is soft: the next `PreToolUse` is denied with a stop
//!   instruction, ending the turn at the next tool boundary (finding 5c).
//! - **End session** sends SIGINT, which ends an interactive session
//!   gracefully (finding 5), then SIGTERM if it did not.
//! - **Take over** is End session plus `claude -p --resume` (finding 5b).
//!
//! The pid a hook reported may have been reused by the time it is signalled,
//! so every signal is preceded by [`verify_claude_pid`].

use std::time::Duration;

use serde_json::{Value, json};

/// Prefixes the queued messages in the `Stop` hook's block reason.
const STOP_PREAMBLE: &str = "Message from the developer via Helm:\n";
/// The `PreToolUse` deny reason while a soft stop is requested.
const SOFT_STOP_REASON: &str = "The developer stopped this task from Helm. Do not call any more tools; end your turn now with a one-line summary.";
/// The resumed agent's first message when Take over was given none.
pub(crate) const TAKE_OVER_PROMPT: &str = "Continue where you left off.";
/// How long End session waits after SIGINT, and again after SIGTERM.
pub(crate) const END_SESSION_GRACE: Duration = Duration::from_secs(5);
/// How often End session checks whether the process has exited.
#[cfg(unix)]
const EXIT_POLL: Duration = Duration::from_millis(100);

/// The `Stop` hook output delivering `messages` (non-empty) to Claude.
pub(crate) fn stop_block_output(messages: &[String]) -> Value {
    json!({
        "decision": "block",
        "reason": format!("{STOP_PREAMBLE}{}", messages.join("\n\n")),
    })
}

/// The `PreToolUse` hook output for a soft stop.
pub(crate) fn soft_stop_output() -> Value {
    json!({
        "hookSpecificOutput": {
            "hookEventName": "PreToolUse",
            "permissionDecision": "deny",
            "permissionDecisionReason": SOFT_STOP_REASON,
        }
    })
}

/// Whether `pid` is a live process of the current user whose executable is
/// named `claude` (the same name check as `helm hook`, ADR-0003 #6). A pid
/// reused by an unrelated process, or a zombie, fails it.
#[cfg(unix)]
pub fn verify_claude_pid(pid: u32) -> bool {
    // 0 and anything past `i32::MAX` address process groups or nothing.
    if pid == 0 || i32::try_from(pid).is_err() {
        return false;
    }
    let Ok(out) = std::process::Command::new("ps")
        .args(["-o", "uid=,stat=,comm=", "-p", &pid.to_string()])
        .output()
    else {
        return false;
    };
    if !out.status.success() {
        return false;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let Some(line) = text.lines().next() else {
        return false;
    };
    let mut fields = line.trim_start().splitn(2, char::is_whitespace);
    let (Some(uid), Some(rest)) = (fields.next(), fields.next()) else {
        return false;
    };
    let mut fields = rest.trim_start().splitn(2, char::is_whitespace);
    let (Some(stat), Some(comm)) = (fields.next(), fields.next()) else {
        return false;
    };
    let ours = uid.parse::<u32>().ok() == Some(nix::unistd::getuid().as_raw());
    let name = comm.trim().rsplit('/').next().unwrap_or_default();
    ours && !stat.starts_with('Z') && name == "claude"
}

#[cfg(not(unix))]
pub fn verify_claude_pid(_pid: u32) -> bool {
    false
}

/// [`verify_claude_pid`] off the async runtime's worker threads.
#[cfg(unix)]
pub(crate) async fn verify_claude_pid_async(pid: u32) -> bool {
    tokio::task::spawn_blocking(move || verify_claude_pid(pid))
        .await
        .unwrap_or(false)
}

/// The signals End session sends.
#[cfg(unix)]
#[derive(Debug, Clone, Copy)]
pub(crate) enum EndSignal {
    Interrupt,
    Terminate,
}

/// Send `sig` to `pid` (verified by the caller). False if it does not exist.
#[cfg(unix)]
pub(crate) fn send(pid: u32, sig: EndSignal) -> bool {
    use nix::sys::signal::{Signal, kill};
    use nix::unistd::Pid;
    let Ok(raw) = i32::try_from(pid) else {
        return false;
    };
    let sig = match sig {
        EndSignal::Interrupt => Signal::SIGINT,
        EndSignal::Terminate => Signal::SIGTERM,
    };
    kill(Pid::from_raw(raw), sig).is_ok()
}

/// Wait up to `within` for `ended` (the session's `SessionEnd` was recorded)
/// or for `pid` to stop being a `claude` process. True if either happened.
#[cfg(unix)]
pub(crate) async fn wait_gone(
    pid: u32,
    ended: &tokio_util::sync::CancellationToken,
    within: Duration,
) -> bool {
    let deadline = tokio::time::Instant::now() + within;
    loop {
        if ended.is_cancelled() || !verify_claude_pid_async(pid).await {
            return true;
        }
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        if left.is_zero() {
            return false;
        }
        tokio::select! {
            () = ended.cancelled() => return true,
            () = tokio::time::sleep(left.min(EXIT_POLL)) => {}
        }
    }
}
