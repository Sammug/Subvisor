//! Controlling a terminal session (the developer's own `claude`, observed via
//! hooks) from Subvisor (ADR-0003 decision 4):
//!
//! - **Queued messages** are delivered when the turn ends: the `Stop` hook
//!   blocks with them as its reason, which continues the turn (finding 3).
//! - **Stop** is soft: the next `PreToolUse` is denied with a stop
//!   instruction, ending the turn at the next tool boundary (finding 5c). A
//!   stopped subagent is denied with its own instruction (finding 9).
//! - **End session** sends SIGINT, which ends an interactive session
//!   gracefully (finding 5), then SIGTERM if it did not.
//! - **Take over** is End session plus `claude -p --resume` (finding 5b).
//!
//! The pid a hook reported may have been reused by the time it is signalled,
//! so every signal is preceded by [`verify_claude_pid`].

use std::time::Duration;

use serde_json::{Value, json};

/// Prefixes the queued messages in the `Stop` hook's block reason.
const STOP_PREAMBLE: &str = "Message from the developer via Subvisor:\n";
/// The `PreToolUse` deny reason while a soft stop is requested.
const SOFT_STOP_REASON: &str = "The developer stopped this task from Subvisor. Do not call any more tools; end your turn now with a one-line summary.";
/// The `PreToolUse` deny reason of a subagent the developer stopped.
pub(crate) const SUBAGENT_STOP_REASON: &str = "Subvisor: the developer stopped this subagent. Do not run any more tools. Reply now with what you have so far.";
/// The resumed agent's first message when Take over has nothing else to say.
const TAKE_OVER_PROMPT: &str = "Continue where you left off.";
/// How often End session checks whether the process has exited.
#[cfg(unix)]
const EXIT_POLL: Duration = Duration::from_millis(100);

/// Queued messages (non-empty) as Claude is told them.
fn from_developer(messages: &[String]) -> String {
    format!("{STOP_PREAMBLE}{}", messages.join("\n\n"))
}

/// The `Stop` hook output delivering `messages` (non-empty) to Claude.
pub(crate) fn stop_block_output(messages: &[String]) -> Value {
    json!({
        "decision": "block",
        "reason": from_developer(messages),
    })
}

/// The first message of a taken-over session: the developer's take-over
/// message, then any messages still queued for the terminal session (as the
/// `Stop` hook would have delivered them), else "Continue where you left off.".
pub(crate) fn take_over_prompt(message: Option<&str>, queued: &[String]) -> String {
    let mut parts = Vec::with_capacity(2);
    if let Some(m) = message.filter(|m| !m.trim().is_empty()) {
        parts.push(m.to_string());
    }
    if !queued.is_empty() {
        parts.push(from_developer(queued));
    }
    if parts.is_empty() {
        TAKE_OVER_PROMPT.to_string()
    } else {
        parts.join("\n\n")
    }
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

/// The `PreToolUse` hook output for a stopped subagent.
pub(crate) fn subagent_stop_output() -> Value {
    json!({
        "hookSpecificOutput": {
            "hookEventName": "PreToolUse",
            "permissionDecision": "deny",
            "permissionDecisionReason": SUBAGENT_STOP_REASON,
        }
    })
}

/// Whether `pid` is a live process of the current user whose executable is
/// named `claude` (the same name check as `subvisor hook`, ADR-0003 #6). A pid
/// reused by an unrelated process, or a zombie, fails it.
pub fn verify_claude_pid(pid: u32) -> bool {
    check_pid(pid) == PidCheck::Claude
}

/// What [`check_pid`] found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PidCheck {
    /// A live `claude` process of this user.
    Claude,
    /// Gone, a zombie, someone else's, or not `claude`.
    NotClaude,
    /// `ps` could not be run: nothing is known.
    Unknown,
}

#[cfg(unix)]
pub(crate) fn check_pid(pid: u32) -> PidCheck {
    // 0 and anything past `i32::MAX` address process groups or nothing.
    if pid == 0 || i32::try_from(pid).is_err() {
        return PidCheck::NotClaude;
    }
    // An absolute path: never a `ps` found on the daemon's PATH.
    let Some(ps) = ["/bin/ps", "/usr/bin/ps"]
        .into_iter()
        .find(|p| std::path::Path::new(p).exists())
    else {
        return PidCheck::Unknown;
    };
    let Ok(out) = std::process::Command::new(ps)
        .args(["-o", "uid=,stat=,comm=", "-p", &pid.to_string()])
        .output()
    else {
        return PidCheck::Unknown;
    };
    // `ps -p` exits non-zero when there is no such process.
    let text = String::from_utf8_lossy(&out.stdout);
    let Some(line) = text.lines().next().filter(|_| out.status.success()) else {
        return PidCheck::NotClaude;
    };
    let mut fields = line.trim_start().splitn(2, char::is_whitespace);
    let (Some(uid), Some(rest)) = (fields.next(), fields.next()) else {
        return PidCheck::NotClaude;
    };
    let mut fields = rest.trim_start().splitn(2, char::is_whitespace);
    let (Some(stat), Some(comm)) = (fields.next(), fields.next()) else {
        return PidCheck::NotClaude;
    };
    let ours = uid.parse::<u32>().ok() == Some(nix::unistd::getuid().as_raw());
    let name = comm.trim().rsplit('/').next().unwrap_or_default();
    if ours && !stat.starts_with('Z') && name == "claude" {
        PidCheck::Claude
    } else {
        PidCheck::NotClaude
    }
}

#[cfg(not(unix))]
pub(crate) fn check_pid(_pid: u32) -> PidCheck {
    PidCheck::Unknown
}

/// [`check_pid`] off the async runtime's worker threads.
#[cfg(unix)]
pub(crate) async fn check_pid_async(pid: u32) -> PidCheck {
    tokio::task::spawn_blocking(move || check_pid(pid))
        .await
        .unwrap_or(PidCheck::Unknown)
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

/// Wait up to `within` for `pid` to stop being a `claude` process or, if
/// `ended` is given, for it to fire (the session's `SessionEnd` was
/// recorded). True if either happened. A check that could not run counts as
/// still running.
#[cfg(unix)]
pub(crate) async fn wait_gone(
    pid: u32,
    ended: Option<&tokio_util::sync::CancellationToken>,
    within: Duration,
) -> bool {
    let deadline = tokio::time::Instant::now() + within;
    let fired = async {
        match ended {
            Some(t) => t.cancelled().await,
            None => std::future::pending().await,
        }
    };
    tokio::pin!(fired);
    loop {
        if ended.is_some_and(|t| t.is_cancelled())
            || check_pid_async(pid).await == PidCheck::NotClaude
        {
            return true;
        }
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        if left.is_zero() {
            return false;
        }
        tokio::select! {
            () = &mut fired => return true,
            () = tokio::time::sleep(left.min(EXIT_POLL)) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn take_over_prompt_combines_message_and_queue() {
        let q = vec!["a".to_string(), "b".to_string()];
        let from = "Message from the developer via Subvisor:\na\n\nb";
        assert_eq!(take_over_prompt(None, &[]), "Continue where you left off.");
        assert_eq!(
            take_over_prompt(Some("  "), &[]),
            "Continue where you left off."
        );
        assert_eq!(take_over_prompt(Some("go"), &[]), "go");
        assert_eq!(take_over_prompt(None, &q), from);
        assert_eq!(take_over_prompt(Some("go"), &q), format!("go\n\n{from}"));
    }
}
