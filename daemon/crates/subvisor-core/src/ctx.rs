//! Per-request context the server hands to request handlers.

use tokio_util::sync::CancellationToken;

/// Context for one JSON-RPC request, built by the server from the connection
/// it arrived on.
#[derive(Debug, Clone)]
pub struct RequestCtx {
    /// Cancelled when the request's connection closes for any reason. A
    /// handler that may wait a long time (e.g. `hook.report` awaiting an
    /// approval) must stop waiting when this fires.
    pub conn_closed: CancellationToken,
    /// Copied from the connection's `session.hello` (`approvals`).
    pub approvals_capable: bool,
}
