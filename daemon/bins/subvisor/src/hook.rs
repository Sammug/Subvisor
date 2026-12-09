//! `subvisor hook <Event>`: forward a Claude Code hook event to the daemon.
//!
//! This runs inside Claude Code's hook machinery, so it must never get in the way:
//! every failure exits 0 with empty stdout. Set `SUBVISOR_HOOK_DEBUG=1` to see why on stderr.
//!
//! A Subvisor-run agent (`SUBVISOR_AGENT_ID` set) has its main thread in its
//! stream-json output, so it forwards only approvals, subagent tracking and
//! holds: `PermissionRequest`, `PreToolUse` (Pause All may hold its main
//! thread), `SubagentStart`, `SubagentStop`, and `PostToolUse` fired inside a
//! subagent (its payload has `agent_id`). Every other event exits at once
//! without connecting to the daemon, and none asks `ps` for the pid.
//!
//! The hook command passes its template's version (`--template <n>`), which
//! is forwarded as `hooksTemplate`: without it (an M1-era template) the
//! daemon handles the session as M1 did. Anything unreadable there counts as
//! no version.
//!
//! A held `PreToolUse` (a paused agent) is two calls on one connection:
//! `hook.report` answers at once with a hold id, then `hook.wait` waits, with
//! no timeout of its own, until the daemon releases the hold. If the daemon
//! dies meanwhile, the connection closes and the tool call goes ahead.

use std::io::{Read, Write};
use std::path::Path;
use std::process::ExitCode;
use std::time::Duration;

use serde_json::Value;
use subvisor_client::{Client, discovery};
use subvisor_protocol::rpc::{HookReportParams, HookReportResult, HookWaitParams, methods};

/// Largest hook payload forwarded; anything bigger fails open.
const MAX_STDIN: u64 = 4 * 1024 * 1024;
const CONNECT_TIMEOUT: Duration = Duration::from_millis(300);
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(2);
const PERMISSION_REQUEST: &str = "PermissionRequest";
const POST_TOOL_USE: &str = "PostToolUse";
/// The events a Subvisor-run agent forwards (`PostToolUse` only from a subagent).
const SUBVISOR_AGENT_EVENTS: [&str; 5] = [
    PERMISSION_REQUEST,
    "PreToolUse",
    "SubagentStart",
    "SubagentStop",
    POST_TOOL_USE,
];

/// The version in `--template <n>` among the arguments after the event, if
/// any. Never fails: anything else is no version.
pub fn template_arg(mut args: impl Iterator<Item = String>) -> Option<u32> {
    while let Some(arg) = args.next() {
        if arg == "--template" {
            return args.next()?.parse().ok();
        }
        if let Some(v) = arg.strip_prefix("--template=") {
            return v.parse().ok();
        }
    }
    None
}

pub async fn run(home: &Path, event: &str, template: Option<u32>) -> ExitCode {
    let debug = std::env::var_os("SUBVISOR_HOOK_DEBUG").is_some_and(|v| v == "1");
    if !debug {
        // A panic must stay silent: this process never gets in Claude Code's way.
        std::panic::set_hook(Box::new(|_| {}));
    }
    let (home, ev) = (home.to_owned(), event.to_owned());
    // A panic inside `forward` surfaces as a JoinError and fails open.
    let outcome = tokio::spawn(async move { forward(&home, &ev, template).await })
        .await
        .map_err(|e| format!("internal error: {e}"))
        .and_then(|r| r);
    match outcome {
        Ok(Some(output)) => {
            // Ignore write errors (e.g. EPIPE when Claude Code closed the pipe).
            let mut out = std::io::stdout().lock();
            let _ = writeln!(out, "{output}");
            let _ = out.flush();
        }
        Ok(None) => {}
        Err(e) => {
            if debug {
                eprintln!("subvisor hook {event}: {e}");
            }
        }
    }
    ExitCode::SUCCESS
}

async fn forward(home: &Path, event: &str, template: Option<u32>) -> Result<Option<Value>, String> {
    let subvisor_agent_id = std::env::var("SUBVISOR_AGENT_ID")
        .ok()
        .filter(|s| !s.is_empty());
    if subvisor_agent_id.is_some() && !SUBVISOR_AGENT_EVENTS.contains(&event) {
        // Drained (bounded) so Claude Code's write of the payload never hits a closed pipe.
        let _ = std::io::copy(&mut std::io::stdin().take(MAX_STDIN), &mut std::io::sink());
        return Ok(None);
    }
    let mut raw = Vec::new();
    std::io::stdin()
        .take(MAX_STDIN + 1)
        .read_to_end(&mut raw)
        .map_err(|e| format!("reading stdin: {e}"))?;
    if raw.len() as u64 > MAX_STDIN {
        return Err("payload exceeds 4 MiB".into());
    }
    let payload: Value = serde_json::from_slice(&raw).map_err(|e| format!("bad payload: {e}"))?;
    if subvisor_agent_id.is_some() && event == POST_TOOL_USE && payload.get("agent_id").is_none() {
        // The main thread's tool call: the stream reports it.
        return Ok(None);
    }

    let info = discovery::read(home)
        .map_err(|e| format!("discovery file: {e}"))?
        .ok_or("the Subvisor daemon is not running")?;
    let client = Client::connect_timeout(info.port, &info.token, CONNECT_TIMEOUT)
        .await
        .map_err(|e| e.to_string())?;

    // Subvisor started a Subvisor-run agent's process itself: no `ps` on its hot path.
    let claude_pid = if subvisor_agent_id.is_some() {
        None
    } else {
        claude_parent_pid()
    };
    let params = HookReportParams {
        event: event.to_owned(),
        payload,
        claude_pid,
        subvisor_agent_id,
        hooks_template: template,
    };
    let call = client.request::<_, HookReportResult>(methods::HOOK_REPORT, params);
    let result = if event == PERMISSION_REQUEST {
        // The daemon (or Claude Code's own timeout) decides how long this waits.
        call.await
    } else {
        tokio::time::timeout(RESPONSE_TIMEOUT, call)
            .await
            .map_err(|_| "response timed out".to_owned())?
    };
    let result = result.map_err(|e| e.to_string())?;
    let Some(hold_id) = result.hold else {
        return Ok(result.output);
    };
    // Held: the daemon releases the hold before Claude Code's hook timeout.
    let waited: HookReportResult = client
        .request(methods::HOOK_WAIT, HookWaitParams { hold_id })
        .await
        .map_err(|e| e.to_string())?;
    Ok(waited.output)
}

/// The parent's pid when its process name is `claude` (ADR-0003 #6), else `None`.
#[cfg(unix)]
fn claude_parent_pid() -> Option<u32> {
    let ppid = std::os::unix::process::parent_id();
    let out = std::process::Command::new("ps")
        .args(["-o", "comm=", "-p", &ppid.to_string()])
        .output()
        .ok()?;
    let comm = String::from_utf8_lossy(&out.stdout);
    let name = comm.trim().rsplit('/').next()?;
    (name == "claude").then_some(ppid)
}

#[cfg(not(unix))]
fn claude_parent_pid() -> Option<u32> {
    None
}

#[cfg(test)]
mod tests {
    use super::template_arg;

    fn parse(args: &[&str]) -> Option<u32> {
        template_arg(args.iter().map(|s| (*s).to_string()))
    }

    #[test]
    fn template_arg_reads_the_version_or_none() {
        assert_eq!(parse(&["--template", "2"]), Some(2));
        assert_eq!(parse(&["--template=3"]), Some(3));
        // An M1-era hook command passes nothing after the event.
        assert_eq!(parse(&[]), None);
        // Unreadable is no version, never an error.
        assert_eq!(parse(&["--template"]), None);
        assert_eq!(parse(&["--template", "x"]), None);
        assert_eq!(parse(&["--other", "1"]), None);
    }
}
