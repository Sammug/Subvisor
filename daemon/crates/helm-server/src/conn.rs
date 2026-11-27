//! One WebSocket connection: reader loop, single writer task, JSON-RPC dispatch.

use std::time::Duration;

use axum::extract::ws::{Message, WebSocket};
use futures_util::{SinkExt, StreamExt};
use helm_protocol::Event;
use helm_protocol::rpc::{codes, methods};
use helm_protocol::{
    DispatchParams, HelloParams, HelloResult, KillParams, KillResult, PROTOCOL_VERSION, RequestId,
    RpcError, RpcRequest, RpcResponse, SubscribeParams,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::sync::{broadcast, mpsc};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::AppState;
use crate::subscribe;

const WRITER_CAPACITY: usize = 1024;
/// Reserved queue for request responses, polled before notifications so a
/// catching-up subscription can never crowd a response out.
const PRIORITY_CAPACITY: usize = 64;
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
        if self.prio.try_send(m).is_err() {
            tracing::warn!("response queue full or closed; dropping connection");
            self.dead.cancel();
            return false;
        }
        true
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

    let mut conn = Conn {
        state,
        out,
        hello_done: false,
        sub: None,
        pending_sub: None,
    };

    loop {
        let msg = tokio::select! {
            () = dead.cancelled() => break,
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

    if let Some(h) = conn.sub.take() {
        h.abort();
    }
    drop(conn);
    // All senders are gone (the subscription task was aborted), so the writer
    // drains what is queued and closes. Do not wait on a stalled socket.
    if tokio::time::timeout(Duration::from_secs(2), &mut writer)
        .await
        .is_err()
    {
        writer.abort();
    }
}

struct Conn {
    state: AppState,
    out: Out,
    hello_done: bool,
    sub: Option<JoinHandle<()>>,
    /// Set by `events.subscribe`; spawned only after the response is queued so
    /// the response always precedes the first notification.
    pending_sub: Option<(SubscribeParams, broadcast::Receiver<Event>)>,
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

        let id = req.id.clone();
        let resp = match self.call(req).await {
            Ok(v) => RpcResponse::ok(id, v),
            Err(e) => RpcResponse::err(Some(id), e),
        };
        self.out.send(&resp);
        self.start_pending_sub();
    }

    async fn call(&mut self, req: RpcRequest) -> Result<Value, RpcError> {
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
                to_result(&HelloResult {
                    daemon_version: self.state.version.to_string(),
                    protocol: PROTOCOL_VERSION,
                })
            }
            methods::TASK_DISPATCH => {
                let p: DispatchParams = parse_params(req.params)?;
                let r = self
                    .state
                    .supervisor
                    .dispatch(p)
                    .await
                    .map_err(|e| rpc_err(e.rpc_code(), e.to_string()))?;
                to_result(&r)
            }
            methods::AGENT_KILL => {
                let p: KillParams = parse_params(req.params)?;
                let state = self
                    .state
                    .supervisor
                    .kill(&p.agent_id)
                    .await
                    .map_err(|e| rpc_err(e.rpc_code(), e.to_string()))?;
                to_result(&KillResult { state })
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
            other => Err(rpc_err(
                codes::METHOD_NOT_FOUND,
                format!("method not found: {other}"),
            )),
        }
    }
}
