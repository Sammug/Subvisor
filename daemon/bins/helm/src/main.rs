//! `helm` — command-line client for `helmd`.

use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(name = "helm", version, about = "Control plane for AI agents")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Start the daemon in the background.
    Start,
    /// Stop the running daemon.
    Stop,
    /// Dispatch a task to a new agent.
    Run { prompt: String },
    /// Stream normalized events.
    Tail {
        /// Only show events for this agent.
        agent: Option<String>,
    },
    /// Kill an agent.
    Kill { agent: String },
    /// Hook entrypoint invoked by CLI agents (e.g. Claude Code hooks).
    Hook,
}

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    let name = match cli.command {
        Command::Start => "start",
        Command::Stop => "stop",
        Command::Run { .. } => "run",
        Command::Tail { .. } => "tail",
        Command::Kill { .. } => "kill",
        Command::Hook => "hook",
    };
    anyhow::bail!("`helm {name}` is not implemented yet (M0)")
}
