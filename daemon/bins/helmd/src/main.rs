//! `helmd` — the Helm daemon. M0 will add the axum WS server, token auth,
//! discovery file and SQLite event log (PLAN.md §5, Phase 0).

use tracing_subscriber::EnvFilter;

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .init();
    tracing::info!(
        version = env!("CARGO_PKG_VERSION"),
        "helmd: not implemented yet"
    );
    Ok(())
}
