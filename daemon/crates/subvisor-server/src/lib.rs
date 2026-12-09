//! axum WebSocket server: JSON-RPC 2.0 over `GET /rpc`, token auth, Origin/Host checks.
//!
//! This crate is the daemon's security boundary: [`auth::check`] runs before the
//! WebSocket upgrade, so unauthenticated or cross-origin requests never reach the
//! JSON-RPC layer. See ADR-001 (`docs/adr/0001-protocol-and-transport.md`).
//!
//! There is deliberately no `serve` wrapper: `subvisor serve` calls
//! `axum::serve(listener, router(state))` itself (with its own graceful shutdown).

pub mod auth;
mod conn;
mod subscribe;

use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;

use axum::Router;
use axum::extract::State;
use axum::extract::ws::WebSocketUpgrade;
use axum::extract::ws::rejection::WebSocketUpgradeRejection;
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use subvisor_core::bus::EventBus;
use subvisor_core::supervisor::Supervisor;

/// Maximum size of one inbound WebSocket message.
pub(crate) const MAX_MESSAGE_BYTES: usize = 1024 * 1024;

#[derive(Clone)]
pub struct AppState {
    pub supervisor: Arc<Supervisor>,
    pub bus: Arc<EventBus>,
    pub token: Arc<str>,
    /// The port the listener is bound to (used for the Host/Origin checks).
    pub port: u16,
    pub version: &'static str,
}

/// Bind on `127.0.0.1` only. `port == 0` picks an ephemeral port.
pub async fn bind(port: u16) -> io::Result<(tokio::net::TcpListener, SocketAddr)> {
    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await?;
    let addr = listener.local_addr()?;
    Ok((listener, addr))
}

/// Router with the single route `GET /rpc`.
pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/rpc", get(rpc_handler))
        .with_state(state)
}

async fn rpc_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ws: Result<WebSocketUpgrade, WebSocketUpgradeRejection>,
) -> Response {
    // Auth first, so a bad request learns nothing about upgrade handling.
    if let Err(status) = auth::check(&headers, state.port, &state.token) {
        tracing::warn!(%status, "rejected /rpc request");
        return status.into_response();
    }
    match ws {
        Ok(ws) => ws
            .max_message_size(MAX_MESSAGE_BYTES)
            .max_frame_size(MAX_MESSAGE_BYTES)
            .on_upgrade(move |socket| conn::run(socket, state)),
        Err(rejection) => rejection.into_response(),
    }
}
