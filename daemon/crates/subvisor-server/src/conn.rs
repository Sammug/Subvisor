//! One WebSocket connection: reader loop, single writer task, JSON-RPC dispatch.
//!
//! `session.hello` and `events.subscribe` are handled inline by the reader loop
//! because their ordering matters. Every other request runs in its own task, so
//! a slow request (e.g. `hook.report` waiting on an approval) never blocks the
//! connection's other requests or its Close frame.

use std::sync::Arc;
use std::time::Duration;

use axum::extract::ws::{Message, WebSocket};
use futures_util::{SinkExt, StreamExt};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use subvisor_core::RequestCtx;
use subvisor_core::approvals::ApprovalError;
use subvisor_core::supervisor::{ApprovalsClientGuard, SupervisorError};
use subvisor_protocol::Event;
use subvisor_protocol::rpc::{codes, methods};
use subvisor_protocol::{
    AgentIdParams, AgentStateResult, AgentsListResult, ApprovalDecision, ApprovalRespondParams,
    ApprovalsListResult, DispatchParams, HelloParams, HelloResult, HookReportParams,
    HookWaitParams, InjectParams, InjectResult, KillParams, KillResult, PROTOCOL_VERSION,
    RequestId, RpcError, RpcRequest, RpcResponse, Settings, SubscribeParams, TakeOverParams,
    TakeOverResult, WorktreeRemoveParams,
};
use tokio::sync::{Semaphore, broadcast, mpsc};
use tokio::task::{JoinError, JoinHandle, JoinSet};
use tokio_util::sync::CancellationToken;

use crate::AppState;
use crate::subscribe;

#[cfg(test)]
mod tests;

const WRITER_CAPACITY: usize = 1024;
/// Requests (other than hello/subscribe) that may run at once per connection.
const MAX_IN_FLIGHT: usize = 64;
/// Reserved queue for request responses, polled before notifications so a
/// catching-up subscription can never crowd a response out. Room for every
/// in-flight response plus the reader's inline ones.
const PRIORITY_CAPACITY: usize = 2 * MAX_IN_FLIGHT;
/// After the connection closes, how long in-flight handlers get to react to
/// `conn_closed` before they are aborted.
const HANDLER_GRACE: Duration = Duration::from_secs(2);
/// How long a producer may wait for room in a full writer queue before the
/// connection is dropped as a stalled client.
const STALL_TIMEOUT: Duration = Duration::from_secs(30);

/// Handle to a connection's writer queue.
#[derive(Clone)]
pub(crate) struct Out {
    /// Notifications (bounded, backpressured).
    tx: mpsc::Sender<Message>,
    /// Responses (small, polled first by the writer).
    prio: mpsc::Sender<Message>,
    /// Cancelled when the connection must be torn down.
    pub(crate) dead: CancellationToken,
}

impl Out {
    pub(crate) fn new(
        tx: mpsc::Sender<Message>,
        prio: mpsc::Sender<Message>,
        dead: CancellationToken,
    ) -> Out {
        Out { tx, prio, dead }
    }

    fn encode(v: &impl Serialize) -> Option<Message> {
        match serde_json::to_string(v) {
            Ok(s) => Some(Message::Text(s.into())),
            Err(e) => {
                tracing::error!(error = %e, "failed to serialize outbound message");
                None
            }
        }
    }

    /// Non-blocking send of a response on the priority queue. It only fills if
    /// the client sends requests without ever reading responses: drop it then.
    pub(crate) fn send(&self, v: &impl Serialize) -> bool {
        let Some(m) = Self::encode(v) else {
            return false;
        };
        match self.prio.try_send(m) {
            Ok(()) => true,
            // The connection is already gone (e.g. a handler finishing after close).
            Err(_) if self.dead.is_cancelled() => false,
            Err(mpsc::error::TrySendError::Closed(_)) => {
                tracing::debug!("response queue closed; dropping response");
                self.dead.cancel();
                false
            }
            Err(mpsc::error::TrySendError::Full(_)) => {
                tracing::warn!("response queue full; dropping connection");
                self.dead.cancel();
                false
            }
        }
    }

    /// Backpressured send used by the subscription task (which only ever blocks
    /// itself, never the bus). A client stalled past `STALL_TIMEOUT` is dropped.
    pub(crate) async fn send_wait(&self, v: &impl Serialize) -> bool {
        let Some(m) = Self::encode(v) else {
            return false;
        };
        match self.tx.send_timeout(m, STALL_TIMEOUT).await {
            Ok(()) => true,
            Err(_) => {
                tracing::warn!("client stalled or gone; dropping connection");
                self.dead.cancel();
                false
            }
        }
    }
}

fn rpc_err(code: i32, message: impl Into<String>) -> RpcError {
    RpcError {
        code,
        message: message.into(),
        data: None,
    }
}

fn parse_params<T: DeserializeOwned>(params: Value) -> Result<T, RpcError> {
    serde_json::from_value(params)
        .map_err(|e| rpc_err(codes::INVALID_PARAMS, format!("invalid params: {e}")))
}

fn sup_err(e: SupervisorError) -> RpcError {
    RpcError {
        code: e.rpc_code(),
        message: e.to_string(),
        data: e.data(),
    }
}

fn approval_err(e: ApprovalError) -> RpcError {
    rpc_err(e.rpc_code(), e.to_string())
}

fn to_result<T: Serialize>(v: &T) -> Result<Value, RpcError> {
    serde_json::to_value(v).map_err(|e| rpc_err(codes::INTERNAL_ERROR, e.to_string()))
}

pub(crate) async fn run(socket: WebSocket, state: AppState) {
    let (mut sink, mut stream) = socket.split();
    let (tx, mut rx) = mpsc::channel::<Message>(WRITER_CAPACITY);
    let dead = CancellationToken::new();
    let (ptx, mut prx) = mpsc::channel::<Message>(PRIORITY_CAPACITY);
    let out = Out::new(tx, ptx, dead.clone());

    let writer_dead = dead.clone();
    let mut writer = tokio::spawn(async move {
        let (mut prio_open, mut events_open) = (true, true);
        while prio_open || events_open {
            let m = tokio::select! {
                biased;
                m = prx.recv(), if prio_open => m,
                m = rx.recv(), if events_open => m,
            };
            match m {
                Some(m) => {
                    if sink.send(m).await.is_err() {
                        writer_dead.cancel();
                        return;
                    }
                }
                None => {
                    // Whichever queue just closed; the other branch re-checks.
                    if prx.is_closed() && prx.is_empty() {
                        prio_open = false;
                    }
                    if rx.is_closed() && rx.is_empty() {
                        events_open = false;
                    }
                }
            }
        }
        let _ = sink.close().await;
    });

    let conn_closed = CancellationToken::new();
    let mut conn = Conn {
        state,
        out,
        hello_done: false,
        approvals_capable: false,
        approvals_client: None,
        sub: None,
        pending_sub: None,
        conn_closed: conn_closed.clone(),
        tasks: JoinSet::new(),
        in_flight: Arc::new(Semaphore::new(MAX_IN_FLIGHT)),
    };

    loop {
        let msg = tokio::select! {
            () = dead.cancelled() => break,
            // Reap finished request tasks so the set does not grow unbounded.
            Some(res) = conn.tasks.join_next() => {
                reap(res, &dead);
                continue;
            }
            m = stream.next() => m,
        };
        match msg {
            Some(Ok(Message::Text(t))) => conn.handle_text(t.as_str()).await,
            Some(Ok(Message::Binary(_))) => {
                let r = RpcResponse::err(
                    None,
                    rpc_err(codes::PARSE_ERROR, "binary messages are not supported"),
                );
                conn.out.send(&r);
            }
            Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
            Some(Ok(_)) => {} // ping/pong handled by axum
        }
    }

    conn_closed.cancel();
    if let Some(h) = conn.sub.take() {
        h.abort();
    }
    // Handlers watching `conn_closed` get a moment to finish (and answer, if
    // the socket is still writable); anything still running is aborted.
    let mut tasks = std::mem::take(&mut conn.tasks);
    drop(conn);
    let drain = async {
        while let Some(res) = tasks.join_next().await {
            reap(res, &dead);
        }
    };
    if tokio::time::timeout(HANDLER_GRACE, drain).await.is_err() {
        tasks.shutdown().await;
    }
    // All senders are gone (the subscription and request tasks have ended), so the writer
    // drains what is queued and closes. Do not wait on a stalled socket.
    if tokio::time::timeout(Duration::from_secs(2), &mut writer)
        .await
        .is_err()
    {
        writer.abort();
    }
}

/// A request task ended. A panicking handler never answers, so drop the
/// connection rather than leave the client waiting forever.
fn reap(res: Result<(), JoinError>, dead: &CancellationToken) {
    if let Err(e) = res
        && e.is_panic()
    {
        tracing::error!("request handler panicked; dropping connection");
        dead.cancel();
    }
}

struct Conn {
    state: AppState,
    out: Out,
    hello_done: bool,
    /// From the last successful `session.hello`.
    approvals_capable: bool,
    /// Counts this connection as able to answer approvals (dropped with it).
    approvals_client: Option<ApprovalsClientGuard>,
    sub: Option<JoinHandle<()>>,
    /// Set by `events.subscribe`; spawned only after the response is queued so
    /// the response always precedes the first notification.
    pending_sub: Option<(SubscribeParams, broadcast::Receiver<Event>)>,
    /// Cancelled when the reader loop ends for any reason.
    conn_closed: CancellationToken,
    /// Spawned request handlers.
    tasks: JoinSet<()>,
    /// Bounds `tasks` to `MAX_IN_FLIGHT`.
    in_flight: Arc<Semaphore>,
}

impl Conn {
    fn start_pending_sub(&mut self) {
        let Some((p, rx)) = self.pending_sub.take() else {
            return;
        };
        self.sub = Some(tokio::spawn(subscribe::run(
            self.state.bus.clone(),
            rx,
            self.out.clone(),
            p.agent_id,
            p.after_seq,
        )));
    }

    async fn handle_text(&mut self, text: &str) {
        let value: Value = match serde_json::from_str(text) {
            Ok(v) => v,
            Err(_) => {
                self.out.send(&RpcResponse::err(
                    None,
                    rpc_err(codes::PARSE_ERROR, "parse error"),
                ));
                return;
            }
        };
        // Echo the id in errors only when it is a valid one.
        let echo_id = value
            .get("id")
            .and_then(|v| serde_json::from_value::<RequestId>(v.clone()).ok());
        let req: RpcRequest = match serde_json::from_value(value) {
            Ok(r) => r,
            Err(_) => {
                self.out.send(&RpcResponse::err(
                    echo_id,
                    rpc_err(codes::INVALID_REQUEST, "invalid request"),
                ));
                return;
            }
        };
        if req.jsonrpc != "2.0" {
            self.out.send(&RpcResponse::err(
                Some(req.id),
                rpc_err(codes::INVALID_REQUEST, "jsonrpc must be \"2.0\""),
            ));
            return;
        }

        let inline = req.method == methods::SESSION_HELLO
            || req.method == methods::EVENTS_SUBSCRIBE
            || !self.hello_done;
        if !inline {
            self.spawn_request(req);
            return;
        }
        let id = req.id.clone();
        let resp = match self.call_inline(req).await {
            Ok(v) => RpcResponse::ok(id, v),
            Err(e) => RpcResponse::err(Some(id), e),
        };
        self.out.send(&resp);
        self.start_pending_sub();
    }

    /// Run `req` in its own task; its response goes out on the priority queue.
    fn spawn_request(&mut self, req: RpcRequest) {
        let Ok(permit) = self.in_flight.clone().try_acquire_owned() else {
            self.out.send(&RpcResponse::err(
                Some(req.id),
                rpc_err(codes::INTERNAL_ERROR, "too many concurrent requests"),
            ));
            return;
        };
        let state = self.state.clone();
        let out = self.out.clone();
        let ctx = RequestCtx {
            conn_closed: self.conn_closed.clone(),
            approvals_capable: self.approvals_capable,
        };
        self.tasks.spawn(async move {
            // Held until the response is queued, so at most MAX_IN_FLIGHT
            // responses from handlers can be pending at once.
            let _permit = permit;
            let id = req.id.clone();
            let resp = match call(&state, req, ctx).await {
                Ok(v) => RpcResponse::ok(id, v),
                Err(e) => RpcResponse::err(Some(id), e),
            };
            out.send(&resp);
        });
    }

    /// Requests whose ordering relative to later requests matters.
    async fn call_inline(&mut self, req: RpcRequest) -> Result<Value, RpcError> {
        if req.method != methods::SESSION_HELLO && !self.hello_done {
            return Err(rpc_err(
                codes::HELLO_REQUIRED,
                "session.hello must be the first call",
            ));
        }
        match req.method.as_str() {
            methods::SESSION_HELLO => {
                let p: HelloParams = parse_params(req.params)?;
                if p.protocol != PROTOCOL_VERSION {
                    return Err(rpc_err(
                        codes::PROTOCOL_MISMATCH,
                        format!(
                            "unsupported protocol {}; server speaks {PROTOCOL_VERSION}",
                            p.protocol
                        ),
                    ));
                }
                self.hello_done = true;
                self.approvals_capable = p.approvals;
                if !p.approvals {
                    self.approvals_client = None;
                } else if self.approvals_client.is_none() {
                    self.approvals_client =
                        Some(self.state.supervisor.approvals_client_connected());
                }
                to_result(&HelloResult {
                    daemon_version: self.state.version.to_string(),
                    protocol: PROTOCOL_VERSION,
                })
            }
            methods::EVENTS_SUBSCRIBE => {
                let p: SubscribeParams = parse_params(req.params)?;
                // Subscribe to the bus *before* replaying so nothing is missed.
                let rx = self.state.bus.subscribe();
                // Stop the old subscription before replying so it cannot emit
                // after the new response.
                if let Some(old) = self.sub.take() {
                    old.abort();
                    let _ = old.await;
                }
                self.pending_sub = Some((p, rx));
                Ok(json!({}))
            }
            // Not reached: `handle_text` only routes the methods above here.
            other => Err(rpc_err(
                codes::METHOD_NOT_FOUND,
                format!("method not found: {other}"),
            )),
        }
    }
}

/// Every request except `session.hello` and `events.subscribe`, run in its own
/// task after hello.
async fn call(state: &AppState, req: RpcRequest, ctx: RequestCtx) -> Result<Value, RpcError> {
    match req.method.as_str() {
        methods::TASK_DISPATCH => {
            let p: DispatchParams = parse_params(req.params)?;
            let r = state
                .supervisor
                .dispatch_from(p, ctx.approvals_capable)
                .await
                .map_err(sup_err)?;
            to_result(&r)
        }
        methods::AGENT_KILL => {
            let p: KillParams = parse_params(req.params)?;
            let agent_state = state.supervisor.kill(&p.agent_id).await.map_err(sup_err)?;
            to_result(&KillResult { state: agent_state })
        }
        methods::AGENTS_LIST => {
            // `lastSeq` first: subscribing after it replays anything newer than the snapshot.
            let last_seq = state.supervisor.last_seq();
            to_result(&AgentsListResult {
                agents: state.supervisor.list(),
                last_seq,
            })
        }
        methods::AGENT_INJECT => {
            let p: InjectParams = parse_params(req.params)?;
            let delivered = state
                .supervisor
                .inject(&p.agent_id, &p.text)
                .await
                .map_err(sup_err)?;
            to_result(&InjectResult { delivered })
        }
        methods::AGENT_FINISH => {
            let p: AgentIdParams = parse_params(req.params)?;
            let agent_state = state
                .supervisor
                .finish(&p.agent_id)
                .await
                .map_err(sup_err)?;
            to_result(&AgentStateResult { state: agent_state })
        }
        // Subvisor-run agents: `agent.kill`. Terminal sessions: soft stop at the
        // next tool call, and every running subagent stopped. Subagents: denied
        // at their next tool call.
        methods::AGENT_STOP => {
            let p: AgentIdParams = parse_params(req.params)?;
            let agent_state = state.supervisor.stop(&p.agent_id).await.map_err(sup_err)?;
            to_result(&AgentStateResult { state: agent_state })
        }
        // Subagents and terminal sessions (Pause All): held at the next tool call.
        methods::AGENT_PAUSE => {
            let p: AgentIdParams = parse_params(req.params)?;
            let agent_state = state.supervisor.pause(&p.agent_id).await.map_err(sup_err)?;
            to_result(&AgentStateResult { state: agent_state })
        }
        methods::AGENT_RESUME => {
            let p: AgentIdParams = parse_params(req.params)?;
            let agent_state = state
                .supervisor
                .resume(&p.agent_id)
                .await
                .map_err(sup_err)?;
            to_result(&AgentStateResult { state: agent_state })
        }
        // Subagents only: their result, once they have one.
        methods::AGENT_RESULT => {
            let p: AgentIdParams = parse_params(req.params)?;
            to_result(
                &state
                    .supervisor
                    .result(&p.agent_id)
                    .await
                    .map_err(sup_err)?,
            )
        }
        methods::SESSIONS_UNCONNECTED => to_result(&state.supervisor.unconnected_sessions()),
        methods::WORKTREE_REMOVE => {
            let p: WorktreeRemoveParams = parse_params(req.params)?;
            state
                .supervisor
                .remove_worktree(&p.agent_id, p.force)
                .await
                .map_err(sup_err)?;
            to_result(&serde_json::json!({}))
        }
        // Terminal sessions only; waits up to twice the end-session grace (2 × 5 s).
        methods::AGENT_END_SESSION => {
            let p: AgentIdParams = parse_params(req.params)?;
            let agent_state = state
                .supervisor
                .end_session(&p.agent_id)
                .await
                .map_err(sup_err)?;
            to_result(&AgentStateResult { state: agent_state })
        }
        methods::AGENT_TAKE_OVER => {
            let p: TakeOverParams = parse_params(req.params)?;
            let new_agent_id = state
                .supervisor
                .take_over_from(&p.agent_id, p.message, ctx.approvals_capable)
                .await
                .map_err(sup_err)?;
            to_result(&TakeOverResult { new_agent_id })
        }
        // Waits (watching `ctx.conn_closed`) until a PermissionRequest is answered.
        methods::HOOK_REPORT => {
            let p: HookReportParams = parse_params(req.params)?;
            to_result(&subvisor_core::hooks::handle_hook(&state.supervisor, p, ctx).await)
        }
        // Waits until the hold is released, or this connection closes (which
        // drops the hold: the tool call goes ahead).
        methods::HOOK_WAIT => {
            let p: HookWaitParams = parse_params(req.params)?;
            to_result(
                &state
                    .supervisor
                    .hook_wait(&p.hold_id, ctx.conn_closed)
                    .await,
            )
        }
        methods::APPROVAL_RESPOND => {
            let p: ApprovalRespondParams = parse_params(req.params)?;
            if p.decision == ApprovalDecision::None {
                return Err(rpc_err(
                    codes::INVALID_PARAMS,
                    "decision must be \"allow\" or \"deny\"",
                ));
            }
            state
                .supervisor
                .approvals()
                .respond(&p.approval_id, p.decision, p.message)
                .map_err(approval_err)?;
            Ok(json!({}))
        }
        methods::APPROVALS_LIST => to_result(&ApprovalsListResult {
            approvals: state.supervisor.approvals().pending(),
        }),
        methods::SETTINGS_GET => to_result(&state.supervisor.settings().await.map_err(sup_err)?),
        methods::SETTINGS_SET => {
            let p: Settings = parse_params(req.params)?;
            to_result(&state.supervisor.set_settings(p).await.map_err(sup_err)?)
        }
        #[cfg(test)]
        m if m.starts_with("test.") => tests::call(m, req.params, &ctx).await,
        other => Err(rpc_err(
            codes::METHOD_NOT_FOUND,
            format!("method not found: {other}"),
        )),
    }
}
