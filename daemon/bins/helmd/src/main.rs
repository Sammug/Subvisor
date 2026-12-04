//! `helmd` — the Helm daemon.

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use clap::Parser;
use helm_adapters::Adapter;
use helm_adapters::claude_code::locate::{claude_version, find_claude};
use helm_adapters::claude_code::{ClaudeCodeAdapter, ClaudeCodeConfig};
use helm_adapters::fake::FakeAdapter;
use helm_client::discovery;
use helm_core::bus::EventBus;
use helm_core::supervisor::{Supervisor, SupervisorConfig};
use helm_protocol::{DaemonInfo, EventKind};
use helm_server::{AppState, bind, router};
use helm_store::{EventDraft, Store};
use tracing_subscriber::EnvFilter;

#[derive(Parser)]
#[command(version, about = "Helm daemon")]
struct Cli {
    /// Port to listen on (0 = pick a free port).
    #[arg(long, default_value_t = 0)]
    port: u16,
    /// Register the deterministic fake adapter (testing).
    #[arg(long)]
    enable_fake: bool,
    /// Path to the `claude` binary.
    #[arg(long)]
    claude_bin: Option<PathBuf>,
}

#[tokio::main]
async fn main() -> anyhow::Result<ExitCode> {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .init();
    let cli = Cli::parse();

    let home = discovery::helm_home();
    discovery::ensure_home(&home).context("creating helm home")?;

    // Single-instance lock, held (via `_lock`) for the daemon's lifetime.
    let lock_path = home.join("helmd.lock");
    let mut opts = std::fs::OpenOptions::new();
    opts.create(true).truncate(false).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let _lock = opts.open(&lock_path).context("opening lock file")?;
    let existing = discovery::read(&home).unwrap_or(None);
    match _lock.try_lock() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => {
            match existing {
                Some(i) => eprintln!("helmd already running on port {} (pid {})", i.port, i.pid),
                None => eprintln!("helmd already running (starting up)"),
            }
            return Ok(ExitCode::from(1));
        }
        Err(std::fs::TryLockError::Error(e)) => return Err(e).context("locking helmd.lock"),
    }
    // Also covers a daemon from an older version that does not take the lock.
    if let Some(info) = existing
        && discovery::is_alive(&info).await
    {
        eprintln!(
            "helmd already running on port {} (pid {})",
            info.port, info.pid
        );
        return Ok(ExitCode::from(1));
    }

    let store = Store::open(&home.join("helm.db"))
        .await
        .context("opening store")?;
    let bus = Arc::new(
        EventBus::open(store.clone(), 1024)
            .await
            .context("reading event log")?,
    );
    reconcile(&store, &bus)
        .await
        .context("reconciling unfinished agents")?;

    match find_claude(cli.claude_bin.as_deref()) {
        Some(bin) => {
            let v = claude_version(&bin)
                .await
                .unwrap_or_else(|| "unknown version".into());
            tracing::info!("claude-code: {v} at {}", bin.display());
        }
        None => tracing::info!("claude-code: not installed"),
    }
    let mut adapters: Vec<Arc<dyn Adapter>> =
        vec![Arc::new(ClaudeCodeAdapter::new(ClaudeCodeConfig {
            binary: cli.claude_bin.clone(),
            kill_grace: Duration::from_secs(3),
        }))];
    if cli.enable_fake {
        adapters.push(Arc::new(FakeAdapter {
            interval: Duration::from_millis(200),
            ticks: None,
        }));
    }
    let plugin_dir = prepare_plugin(&home);
    let supervisor = Supervisor::new(
        bus.clone(),
        adapters,
        SupervisorConfig {
            plugin_dir,
            ..SupervisorConfig::default()
        },
    );

    let (listener, addr) = bind(cli.port).await.context("binding listener")?;
    let mut raw = [0u8; 32];
    getrandom::fill(&mut raw).map_err(|e| anyhow::anyhow!("getrandom: {e}"))?;
    let token = hex::encode(raw);
    let pid = std::process::id();
    let version = env!("CARGO_PKG_VERSION");
    discovery::write(
        &home,
        &DaemonInfo {
            port: addr.port(),
            token: token.clone(),
            pid,
            version: version.into(),
        },
    )
    .context("writing discovery file")?;
    tracing::info!(port = addr.port(), pid, "helmd listening on {addr}");

    let state = AppState {
        supervisor: supervisor.clone(),
        bus,
        token: token.into(),
        port: addr.port(),
        version,
    };
    let served = axum::serve(listener, router(state))
        .with_graceful_shutdown(shutdown_signal())
        .await;

    tracing::info!("helmd shutting down");
    supervisor.shutdown().await;
    if let Err(e) = discovery::remove_if_owned(&home, pid) {
        tracing::warn!("removing discovery file: {e}");
    }
    served.context("server error")?;
    Ok(ExitCode::SUCCESS)
}

/// `helm` next to this executable, else on `PATH`.
fn find_helm() -> Option<PathBuf> {
    let name = format!("helm{}", std::env::consts::EXE_SUFFIX);
    if let Ok(me) = std::env::current_exe()
        && let Some(sibling) = me.parent().map(|d| d.join(&name))
        && sibling.is_file()
    {
        return Some(sibling);
    }
    std::env::var_os("PATH").and_then(|paths| {
        std::env::split_paths(&paths)
            .map(|d| d.join(&name))
            .find(|p| p.is_file())
    })
}

/// Materialize the hooks plugin under `home`. `None` means Helm-run approvals are
/// unavailable (`Settings.approvalsAvailable` is `plugin_dir.is_some()`).
fn prepare_plugin(home: &std::path::Path) -> Option<PathBuf> {
    let Some(helm) = find_helm() else {
        tracing::warn!("`helm` binary not found; approvals for Helm-run agents are unavailable");
        return None;
    };
    let dir = home.join("claude-plugin");
    match helm_client::materialize_plugin(&dir, &helm) {
        Ok(()) => Some(dir),
        Err(e) => {
            tracing::warn!(
                "writing plugin to {}: {e}; approvals unavailable",
                dir.display()
            );
            None
        }
    }
}

/// Agents left non-terminal by an unclean exit can never finish: mark them failed so
/// `tail` terminates and the history is consistent.
async fn reconcile(store: &Store, bus: &EventBus) -> anyhow::Result<()> {
    let orphans = store.agents_without_terminal_state().await?;
    for o in orphans {
        tracing::warn!(agent = %o.agent_id, "marking agent from previous run as failed");
        bus.publish(EventDraft {
            agent_id: o.agent_id,
            task_id: o.task_id,
            provider: o.provider,
            model: o.model,
            kind: EventKind::State,
            payload: serde_json::json!({"state": "failed", "reason": "daemon restarted"}),
            usage: None,
        })
        .await?;
    }
    Ok(())
}

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        // SIGHUP (terminal closed) is treated exactly like SIGTERM.
        match (
            signal(SignalKind::terminate()),
            signal(SignalKind::hangup()),
        ) {
            (Ok(mut term), Ok(mut hup)) => {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {}
                    _ = term.recv() => {}
                    _ = hup.recv() => {}
                }
            }
            _ => {
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}
