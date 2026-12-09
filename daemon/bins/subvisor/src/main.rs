//! `subvisor` — the Subvisor daemon (`subvisor serve`) and its command-line client.

mod format;
mod hook;
mod hooks_cmd;
mod serve;

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use subvisor_client::{Client, ClientError, discovery};
use subvisor_protocol::rpc::{DispatchParams, SubscribeParams};
use subvisor_protocol::{AgentState, Event, EventKind};

const NOT_RUNNING: &str = "the Subvisor daemon is not running — start it with: subvisor serve";

#[derive(Parser)]
#[command(name = "subvisor", version, about = "Control plane for AI agents")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run the daemon in the foreground.
    Serve(serve::ServeArgs),
    /// Start the daemon in the background.
    Start,
    /// Stop the running daemon.
    Stop,
    /// Dispatch a task to a new agent.
    Run {
        prompt: String,
        /// Agent provider.
        #[arg(long, default_value = "claude-code")]
        provider: String,
        /// Model id.
        #[arg(long)]
        model: Option<String>,
        /// Working directory for the agent.
        #[arg(long, default_value = ".")]
        cwd: PathBuf,
        /// Print the agent id and exit without following.
        #[arg(long)]
        detach: bool,
    },
    /// Stream normalized events.
    Tail {
        /// Only show events for this agent.
        agent: Option<String>,
        /// Replay events after this sequence number.
        #[arg(long, default_value_t = 0)]
        after_seq: u64,
        /// Print one JSON event per line.
        #[arg(long)]
        json: bool,
    },
    /// Kill an agent.
    Kill { agent: String },
    /// Manage Subvisor's Claude Code hooks for terminal sessions.
    Hooks {
        #[command(subcommand)]
        action: HooksAction,
    },
}

#[derive(Subcommand)]
enum HooksAction {
    /// Register the Subvisor plugin with Claude Code.
    Install {
        /// Path to the `claude` binary.
        #[arg(long)]
        claude_bin: Option<PathBuf>,
    },
    /// Remove the Subvisor plugin from Claude Code.
    Uninstall {
        /// Path to the `claude` binary.
        #[arg(long)]
        claude_bin: Option<PathBuf>,
    },
    /// Report whether the hooks are installed and working.
    Status {
        /// Path to the `claude` binary.
        #[arg(long)]
        claude_bin: Option<PathBuf>,
        /// Print machine-readable JSON.
        #[arg(long)]
        json: bool,
    },
}

#[tokio::main]
async fn main() -> ExitCode {
    let home = discovery::subvisor_home();
    // `hook` bypasses clap: a parse error exits 2, which Claude Code treats as "block".
    let mut args = std::env::args().skip(1);
    if args.next().as_deref() == Some("hook") {
        let event = args.next().unwrap_or_default();
        let template = hook::template_arg(args);
        return hook::run(&home, &event, template).await;
    }
    let cli = Cli::parse();
    let result = match cli.command {
        Command::Serve(args) => {
            return match serve::run(args).await {
                Ok(code) => code,
                Err(e) => {
                    eprintln!("Error: {e:?}");
                    ExitCode::from(1)
                }
            };
        }
        Command::Start => return unimplemented_cmd("start"),
        Command::Stop => return unimplemented_cmd("stop"),
        Command::Hooks { action } => {
            return match action {
                HooksAction::Install { claude_bin } => {
                    hooks_cmd::install(&home, claude_bin.as_deref())
                }
                HooksAction::Uninstall { claude_bin } => {
                    hooks_cmd::uninstall(claude_bin.as_deref())
                }
                HooksAction::Status { claude_bin, json } => {
                    hooks_cmd::status(&home, claude_bin.as_deref(), json)
                }
            };
        }
        Command::Run {
            prompt,
            provider,
            model,
            cwd,
            detach,
        } => run(&home, prompt, provider, model, &cwd, detach).await,
        Command::Tail {
            agent,
            after_seq,
            json,
        } => tail(&home, agent, after_seq, json).await,
        Command::Kill { agent } => kill(&home, &agent).await,
    };
    match result {
        Ok(code) => ExitCode::from(code),
        Err(ClientError::NotRunning) => {
            eprintln!("{NOT_RUNNING}");
            ExitCode::from(2)
        }
        Err(ClientError::Rpc(e)) => {
            eprintln!("{}", e.message);
            ExitCode::from(1)
        }
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::from(1)
        }
    }
}

fn unimplemented_cmd(name: &str) -> ExitCode {
    eprintln!("`subvisor {name}` is not implemented yet (M0)");
    ExitCode::from(1)
}

/// Terminal state carried by a `state` event, if any.
fn terminal_state(e: &Event) -> Option<AgentState> {
    if e.kind != EventKind::State {
        return None;
    }
    let s: AgentState = serde_json::from_value(e.payload.get("state")?.clone()).ok()?;
    s.is_terminal().then_some(s)
}

async fn run(
    home: &Path,
    prompt: String,
    provider: String,
    model: Option<String>,
    cwd: &Path,
    detach: bool,
) -> Result<u8, ClientError> {
    let cwd = match cwd.canonicalize() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("error: cannot resolve --cwd {}: {e}", cwd.display());
            return Ok(1);
        }
    };
    let mut client = Client::connect_discovered(home).await?;
    let res = client
        .dispatch(DispatchParams {
            prompt,
            provider,
            model,
            cwd: cwd.to_string_lossy().into_owned(),
            context: None,
            worktree: false,
            // One prompt, one result: the daemon closes the conversation after it.
            finish_after_first_result: true,
            resume_session_id: None,
        })
        .await?;
    let id = res.agent_id;
    eprintln!("agent {id}");
    if detach {
        return Ok(0);
    }
    client
        .subscribe(SubscribeParams {
            agent_id: Some(id.clone()),
            after_seq: 0,
        })
        .await?;
    use std::io::Write;
    let mut wrote_text = false;
    let end_line = |wrote: bool| {
        if wrote {
            let mut out = std::io::stdout();
            let _ = out.write_all(b"\n");
            let _ = out.flush();
        }
    };
    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                end_line(wrote_text);
                eprintln!("detached — agent still running; stop it with: subvisor kill {id}");
                return Ok(0);
            }
            ev = client.next_event() => {
                let Some(ev) = ev else {
                    end_line(wrote_text);
                    eprintln!("error: connection to the Subvisor daemon closed");
                    return Ok(1);
                };
                if ev.kind == EventKind::MessageDelta {
                    if let Some(t) = ev.payload.get("text").and_then(|t| t.as_str()) {
                        wrote_text |= !t.is_empty();
                        let mut out = std::io::stdout();
                        let _ = out.write_all(t.as_bytes());
                        let _ = out.flush();
                    }
                } else {
                    eprintln!("{}", format::format_event(&ev));
                }
                let term = terminal_state(&ev);
                if term.is_some() {
                    end_line(wrote_text);
                }
                match term {
                    Some(AgentState::Completed) => return Ok(0),
                    Some(AgentState::Failed) => return Ok(1),
                    Some(_) => return Ok(130),
                    None => {}
                }
            }
        }
    }
}

async fn tail(
    home: &Path,
    agent: Option<String>,
    after_seq: u64,
    json: bool,
) -> Result<u8, ClientError> {
    let mut client = Client::connect_discovered(home).await?;
    client
        .subscribe(SubscribeParams {
            agent_id: agent.clone(),
            after_seq,
        })
        .await?;
    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => return Ok(0),
            ev = client.next_event() => {
                let Some(ev) = ev else {
                    eprintln!("error: connection to the Subvisor daemon closed");
                    return Ok(1);
                };
                if json {
                    match serde_json::to_string(&ev) {
                        Ok(line) => println!("{line}"),
                        Err(e) => eprintln!("error: {e}"),
                    }
                } else {
                    println!("{}", format::format_event(&ev));
                }
                if agent.is_some() && terminal_state(&ev).is_some() {
                    return Ok(0);
                }
            }
        }
    }
}

async fn kill(home: &Path, agent: &str) -> Result<u8, ClientError> {
    let client = Client::connect_discovered(home).await?;
    let res = client.kill(agent).await?;
    let state = serde_json::to_value(res.state)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default();
    println!("{state}");
    Ok(0)
}
