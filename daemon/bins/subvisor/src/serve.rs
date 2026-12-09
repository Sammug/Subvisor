//! `subvisor serve` — the Subvisor daemon, in the foreground.

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use subvisor_adapters::Adapter;
use subvisor_adapters::claude_code::locate::{claude_version, find_claude};
use subvisor_adapters::claude_code::{ClaudeCodeAdapter, ClaudeCodeConfig};
use subvisor_adapters::fake::FakeAdapter;
use subvisor_client::discovery;
use subvisor_core::bus::EventBus;
use subvisor_core::supervisor::{Supervisor, SupervisorConfig, reconcile};
use subvisor_protocol::DaemonInfo;
use subvisor_server::{AppState, bind, router};
use subvisor_store::Store;
use tracing_subscriber::EnvFilter;

/// Options of `subvisor serve`.
#[derive(clap::Args)]
pub struct ServeArgs {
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

/// Runs the daemon until Ctrl-C, SIGTERM or SIGHUP.
pub async fn run(cli: ServeArgs) -> anyhow::Result<ExitCode> {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .init();

    let home = discovery::subvisor_home();
    discovery::ensure_home(&home).context("creating subvisor home")?;

    // Single-instance lock, held (via `_lock`) for the daemon's lifetime.
    let lock_path = home.join("daemon.lock");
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
                Some(i) => eprintln!(
                    "the Subvisor daemon is already running on port {} (pid {})",
                    i.port, i.pid
                ),
                None => eprintln!("the Subvisor daemon is already running (starting up)"),
            }
            return Ok(ExitCode::from(1));
        }
        Err(std::fs::TryLockError::Error(e)) => return Err(e).context("locking daemon.lock"),
    }
    // Also covers a daemon from an older version that does not take the lock.
    if let Some(info) = existing
        && discovery::is_alive(&info).await
    {
        eprintln!(
            "the Subvisor daemon is already running on port {} (pid {})",
            info.port, info.pid
        );
        return Ok(ExitCode::from(1));
    }

    let store = Store::open(&home.join("subvisor.db"))
        .await
        .context("opening store")?;
    let bus = Arc::new(
        EventBus::open(store, 1024)
            .await
            .context("reading event log")?,
    );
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
    // Before `reconcile` ends the paused agents of the previous run, and
    // before any hook: a pause survives a restart (spec §5.3).
    let pauses = bus
        .store()
        .unreleased_pauses()
        .await
        .context("reading pauses")?;
    supervisor.restore_pauses(pauses);
    // Before `reconcile` ends the terminal sessions of the previous run: their
    // processes are not "unconnected" until their next hook (spec §5.5).
    let terminal_pids = bus
        .store()
        .terminal_session_pids()
        .await
        .context("reading terminal sessions")?;
    supervisor.seed_terminal_pids(terminal_pids);
    for agent in reconcile(&bus)
        .await
        .context("reconciling unfinished agents")?
    {
        tracing::warn!(%agent, "agent from previous run: marked ended (terminal) or failed");
    }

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
    tracing::info!(port = addr.port(), pid, "daemon listening on {addr}");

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

    tracing::info!("daemon shutting down");
    supervisor.shutdown().await;
    if let Err(e) = discovery::remove_if_owned(&home, pid) {
        tracing::warn!("removing discovery file: {e}");
    }
    served.context("server error")?;
    Ok(ExitCode::SUCCESS)
}

/// Materialize the hooks plugin under `home`. `None` means Subvisor-run approvals are
/// unavailable (`Settings.approvalsAvailable` is `plugin_dir.is_some()`).
fn prepare_plugin(home: &std::path::Path) -> Option<PathBuf> {
    // The hooks run this same binary (`subvisor hook <Event>`).
    let subvisor = match std::env::current_exe() {
        Ok(me) => me,
        Err(e) => {
            tracing::warn!(
                "cannot locate this executable ({e}); approvals for Subvisor-run agents are unavailable"
            );
            return None;
        }
    };
    let dir = home.join("claude-plugin");
    match subvisor_client::materialize_plugin(&dir, &subvisor) {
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
