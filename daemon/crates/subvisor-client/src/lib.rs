//! Subvisor daemon client: discovery file plus JSON-RPC over WebSocket.

pub mod discovery;
mod plugin;

pub use plugin::{MARKETPLACE_NAME, PLUGIN_NAME, materialize_plugin};

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use futures_util::stream::SplitSink;
use futures_util::{SinkExt, StreamExt};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use subvisor_protocol::rpc::{
    DispatchParams, DispatchResult, HelloParams, KillParams, KillResult, RpcError, SubscribeParams,
    methods,
};
use subvisor_protocol::{Event, PROTOCOL_VERSION};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, oneshot};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    #[error("the Subvisor daemon is not running")]
    NotRunning,
    #[error("rpc error {}: {}", .0.code, .0.message)]
    Rpc(RpcError),
    #[error("transport: {0}")]
    Transport(String),
    #[error("protocol: {0}")]
    Protocol(String),
}

type Sink = SplitSink<WebSocketStream<MaybeTlsStream<TcpStream>>, Message>;
type Waiter = oneshot::Sender<Result<Value, ClientError>>;

/// In-flight requests plus a `closed` flag, both guarded by one lock so a
/// request can never be registered after the reader has drained the map.
#[derive(Default)]
struct PendingState {
    map: HashMap<u64, Waiter>,
    closed: bool,
}
type Pending = Arc<Mutex<PendingState>>;

pub struct Client {
    sink: tokio::sync::Mutex<Sink>,
    pending: Pending,
    next_id: AtomicU64,
    events: mpsc::UnboundedReceiver<Event>,
}

fn lock(p: &Pending) -> std::sync::MutexGuard<'_, PendingState> {
    p.lock().unwrap_or_else(|e| e.into_inner())
}

impl Client {
    /// Connect, authenticate and complete `session.hello`.
    pub async fn connect(port: u16, token: &str) -> Result<Client, ClientError> {
        let mut req = format!("ws://127.0.0.1:{port}/rpc")
            .into_client_request()
            .map_err(|e| ClientError::Transport(e.to_string()))?;
        req.headers_mut().insert(
            "Authorization",
            format!("Bearer {token}")
                .parse()
                .map_err(|_| ClientError::Protocol("invalid token".into()))?,
        );
        let (ws, _) = tokio_tungstenite::connect_async(req)
            .await
            .map_err(|e| ClientError::Transport(e.to_string()))?;
        let (sink, mut stream) = ws.split();
        let pending: Pending = Arc::default();
        let (etx, events) = mpsc::unbounded_channel();

        let reader_pending = pending.clone();
        tokio::spawn(async move {
            while let Some(Ok(msg)) = stream.next().await {
                let Message::Text(t) = msg else { continue };
                let Ok(v) = serde_json::from_str::<Value>(t.as_str()) else {
                    continue;
                };
                if v.get("method").and_then(Value::as_str) == Some(methods::EVENT) {
                    if let Some(ev) = v
                        .get("params")
                        .and_then(|p| serde_json::from_value(p.clone()).ok())
                    {
                        let _ = etx.send(ev);
                    }
                    continue;
                }
                let Some(id) = v.get("id").and_then(Value::as_u64) else {
                    continue;
                };
                let outcome = match v.get("error") {
                    Some(e) => Err(serde_json::from_value::<RpcError>(e.clone())
                        .map(ClientError::Rpc)
                        .unwrap_or_else(|e| ClientError::Protocol(e.to_string()))),
                    None => Ok(v.get("result").cloned().unwrap_or(Value::Null)),
                };
                if let Some(tx) = lock(&reader_pending).map.remove(&id) {
                    let _ = tx.send(outcome);
                }
            }
            // Connection closed: fail everything still waiting.
            let mut st = lock(&reader_pending);
            st.closed = true;
            for (_, tx) in st.map.drain() {
                let _ = tx.send(Err(ClientError::Transport("connection closed".into())));
            }
        });

        let client = Client {
            sink: tokio::sync::Mutex::new(sink),
            pending,
            next_id: AtomicU64::new(1),
            events,
        };
        let _: Value = client
            .request(
                methods::SESSION_HELLO,
                HelloParams {
                    client: "subvisor-cli".into(),
                    protocol: PROTOCOL_VERSION,
                    approvals: false,
                },
            )
            .await?;
        Ok(client)
    }

    /// Like [`Client::connect`], but gives up (including the `session.hello` round trip)
    /// after `timeout`.
    pub async fn connect_timeout(
        port: u16,
        token: &str,
        timeout: std::time::Duration,
    ) -> Result<Client, ClientError> {
        tokio::time::timeout(timeout, Client::connect(port, token))
            .await
            .map_err(|_| ClientError::Transport("connect timed out".into()))?
    }

    /// Connect using the discovery file under `home`.
    pub async fn connect_discovered(home: &Path) -> Result<Client, ClientError> {
        match discovery::read(home) {
            Ok(Some(info)) if discovery::is_alive(&info).await => {
                Client::connect(info.port, &info.token).await
            }
            Ok(_) => Err(ClientError::NotRunning),
            Err(e) => Err(ClientError::Protocol(format!("discovery file: {e}"))),
        }
    }

    pub async fn request<P: Serialize, R: DeserializeOwned>(
        &self,
        method: &str,
        params: P,
    ) -> Result<R, ClientError> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let params =
            serde_json::to_value(params).map_err(|e| ClientError::Protocol(e.to_string()))?;
        let (tx, rx) = oneshot::channel();
        {
            let mut st = lock(&self.pending);
            if st.closed {
                return Err(ClientError::Transport("connection closed".into()));
            }
            st.map.insert(id, tx);
        }
        let text =
            json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}).to_string();
        if let Err(e) = self.sink.lock().await.send(Message::text(text)).await {
            lock(&self.pending).map.remove(&id);
            return Err(ClientError::Transport(e.to_string()));
        }
        let v = rx
            .await
            .map_err(|_| ClientError::Transport("connection closed".into()))??;
        serde_json::from_value(v).map_err(|e| ClientError::Protocol(e.to_string()))
    }

    /// Next event notification; `None` once the connection is closed.
    pub async fn next_event(&mut self) -> Option<Event> {
        self.events.recv().await
    }

    pub async fn dispatch(&self, p: DispatchParams) -> Result<DispatchResult, ClientError> {
        self.request(methods::TASK_DISPATCH, p).await
    }

    pub async fn kill(&self, agent_id: &str) -> Result<KillResult, ClientError> {
        self.request(
            methods::AGENT_KILL,
            KillParams {
                agent_id: agent_id.into(),
            },
        )
        .await
    }

    pub async fn subscribe(&self, p: SubscribeParams) -> Result<(), ClientError> {
        let _: Value = self.request(methods::EVENTS_SUBSCRIBE, p).await?;
        Ok(())
    }
}
