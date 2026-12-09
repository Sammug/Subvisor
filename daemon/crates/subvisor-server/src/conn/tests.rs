//! Connection-level tests that need test-only JSON-RPC methods (`test.*`),
//! which exist only in `cfg(test)` builds and so cannot be reached from the
//! integration tests in `tests/`.

use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use subvisor_adapters::Adapter;
use subvisor_adapters::fake::FakeAdapter;
use subvisor_core::RequestCtx;
use subvisor_core::bus::EventBus;
use subvisor_core::supervisor::{Supervisor, SupervisorConfig};
use subvisor_protocol::RpcError;
use subvisor_protocol::rpc::codes;
use subvisor_store::Store;
use tokio::net::TcpStream;
use tokio::sync::broadcast;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

use super::rpc_err;
use crate::{AppState, bind, router};

/// Tags of `test.awaitClose` handlers that observed `conn_closed`.
static CLOSE_SEEN: LazyLock<broadcast::Sender<String>> = LazyLock::new(|| broadcast::channel(64).0);

/// Test-only methods, dispatched like any spawned request.
pub(super) async fn call(method: &str, params: Value, ctx: &RequestCtx) -> Result<Value, RpcError> {
    match method {
        // {"ms": u64}: answer `{}` after sleeping.
        "test.sleep" => {
            let ms = params["ms"].as_u64().unwrap_or(0);
            tokio::time::sleep(Duration::from_millis(ms)).await;
            Ok(json!({}))
        }
        // {"tag": str}: wait for the connection to close, then report `tag`.
        "test.awaitClose" => {
            let tag = params["tag"].as_str().unwrap_or_default().to_string();
            ctx.conn_closed.cancelled().await;
            let _ = CLOSE_SEEN.send(tag);
            Ok(json!({}))
        }
        "test.ctx" => Ok(json!({"approvalsCapable": ctx.approvals_capable})),
        other => Err(rpc_err(
            codes::METHOD_NOT_FOUND,
            format!("method not found: {other}"),
        )),
    }
}

const TOKEN: &str = "test-token-0123456789";

async fn start() -> u16 {
    let store = Store::open_memory().await.unwrap();
    let bus = Arc::new(EventBus::new(store, 64));
    let adapters: Vec<Arc<dyn Adapter>> = vec![Arc::new(FakeAdapter {
        interval: Duration::from_millis(5),
        ticks: Some(1),
    })];
    let supervisor = Supervisor::new(bus.clone(), adapters, SupervisorConfig::default());
    let (listener, addr) = bind(0).await.unwrap();
    let state = AppState {
        supervisor,
        bus,
        token: TOKEN.into(),
        port: addr.port(),
        version: "test",
    };
    let app = router(state);
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    addr.port()
}

type Ws = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<TcpStream>>;

struct Client {
    ws: Ws,
    next_id: i64,
    /// Responses read while waiting for a different id.
    stash: Vec<Value>,
}

impl Client {
    async fn connect(port: u16) -> Client {
        let mut req = format!("ws://127.0.0.1:{port}/rpc")
            .into_client_request()
            .unwrap();
        req.headers_mut()
            .insert("Authorization", format!("Bearer {TOKEN}").parse().unwrap());
        let (ws, _) = tokio_tungstenite::connect_async(req).await.unwrap();
        Client {
            ws,
            next_id: 1,
            stash: vec![],
        }
    }

    /// Send a request without waiting; returns its id.
    async fn send(&mut self, method: &str, params: Value) -> i64 {
        let id = self.next_id;
        self.next_id += 1;
        let req = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        self.ws.send(Message::text(req.to_string())).await.unwrap();
        id
    }

    /// Wait for the response with `id`, stashing other responses.
    async fn response(&mut self, id: i64) -> Value {
        if let Some(i) = self.stash.iter().position(|v| v["id"] == json!(id)) {
            return self.stash.remove(i);
        }
        loop {
            let m = tokio::time::timeout(Duration::from_secs(10), self.ws.next())
                .await
                .expect("timed out waiting for message")
                .expect("stream ended")
                .expect("ws error");
            let Message::Text(t) = m else { continue };
            let v: Value = serde_json::from_str(t.as_str()).unwrap();
            if v.get("method").is_some() {
                continue; // notification
            }
            if v["id"] == json!(id) {
                return v;
            }
            self.stash.push(v);
        }
    }

    async fn call(&mut self, method: &str, params: Value) -> Value {
        let id = self.send(method, params).await;
        self.response(id).await
    }

    async fn hello(&mut self, approvals: bool) {
        let r = self
            .call(
                "session.hello",
                json!({"client": "test", "protocol": 1, "approvals": approvals}),
            )
            .await;
        assert!(r.get("result").is_some(), "hello failed: {r}");
    }
}

#[tokio::test]
async fn slow_request_does_not_block_others() {
    let port = start().await;
    let mut c = Client::connect(port).await;
    c.hello(false).await;

    let slow = c.send("test.sleep", json!({"ms": 2000})).await;
    let started = Instant::now();
    let fast = c.call("agent.kill", json!({"agentId": "nope"})).await;
    let elapsed = started.elapsed();
    assert_eq!(fast["error"]["code"], -32001, "{fast}");
    assert!(
        elapsed < Duration::from_millis(200),
        "fast request took {elapsed:?} behind a slow one"
    );

    let r = c.response(slow).await;
    assert_eq!(r["result"], json!({}), "{r}");
}

#[tokio::test]
async fn conn_closed_token_fires_on_disconnect() {
    let port = start().await;
    let mut seen = CLOSE_SEEN.subscribe();
    let mut c = Client::connect(port).await;
    c.hello(false).await;

    let tag = "conn-closed-1";
    c.send("test.awaitClose", json!({"tag": tag})).await;
    // Requests are read in order, so once this answers the waiter is in flight.
    let r = c.call("agent.kill", json!({"agentId": "nope"})).await;
    assert_eq!(r["error"]["code"], -32001, "{r}");

    drop(c); // drop the socket without a Close frame
    let dropped = Instant::now();
    let wait = async {
        loop {
            if seen.recv().await.unwrap() == tag {
                return;
            }
        }
    };
    tokio::time::timeout(Duration::from_millis(500), wait)
        .await
        .expect("handler did not observe conn_closed within 500 ms");
    assert!(dropped.elapsed() < Duration::from_millis(500));
}

#[tokio::test]
async fn request_ctx_carries_approvals_capability_from_hello() {
    let port = start().await;
    let mut c = Client::connect(port).await;
    c.hello(true).await;
    let r = c.call("test.ctx", json!({})).await;
    assert_eq!(r["result"], json!({"approvalsCapable": true}), "{r}");

    let mut c = Client::connect(port).await;
    c.hello(false).await;
    let r = c.call("test.ctx", json!({})).await;
    assert_eq!(r["result"], json!({"approvalsCapable": false}), "{r}");
}

#[tokio::test]
async fn sixty_fifth_in_flight_request_is_rejected() {
    let port = start().await;
    let mut c = Client::connect(port).await;
    c.hello(false).await;

    let mut slow = vec![];
    for _ in 0..64 {
        slow.push(c.send("test.sleep", json!({"ms": 5000})).await);
    }
    let r = c.call("agent.kill", json!({"agentId": "nope"})).await;
    assert_eq!(r["error"]["code"], -32603, "{r}");
    assert_eq!(r["error"]["message"], "too many concurrent requests");

    for id in slow {
        let r = c.response(id).await;
        assert_eq!(r["result"], json!({}), "{r}");
    }
    // Permits are released once the slow requests finish.
    let r = c.call("agent.kill", json!({"agentId": "nope"})).await;
    assert_eq!(r["error"]["code"], -32001, "{r}");
}
