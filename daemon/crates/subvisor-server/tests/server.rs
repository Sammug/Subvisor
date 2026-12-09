//! End-to-end tests against a real server on an ephemeral port.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use subvisor_adapters::Adapter;
use subvisor_adapters::fake::FakeAdapter;
use subvisor_core::bus::EventBus;
use subvisor_core::supervisor::{Supervisor, SupervisorConfig};
use subvisor_server::{AppState, bind, router};
use subvisor_store::Store;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

const TOKEN: &str = "test-token-0123456789";

struct Server {
    port: u16,
    bus: Arc<EventBus>,
}

async fn start(adapter: FakeAdapter, capacity: usize) -> Server {
    let store = Store::open_memory().await.unwrap();
    let bus = Arc::new(EventBus::new(store, capacity));
    let adapters: Vec<Arc<dyn Adapter>> = vec![Arc::new(adapter)];
    let supervisor = Supervisor::new(bus.clone(), adapters, SupervisorConfig::default());
    let (listener, addr) = bind(0).await.unwrap();
    let state = AppState {
        supervisor,
        bus: bus.clone(),
        token: TOKEN.into(),
        port: addr.port(),
        version: "test",
    };
    let app = router(state);
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    Server {
        port: addr.port(),
        bus,
    }
}

fn fake(interval_ms: u64, ticks: Option<usize>) -> FakeAdapter {
    FakeAdapter {
        interval: Duration::from_millis(interval_ms),
        ticks,
    }
}

/// Send a hand-written upgrade request and return the HTTP status code.
async fn raw_status(port: u16, host: &str, origin: Option<&str>, auth: Option<&str>) -> u16 {
    let mut req = format!(
        "GET /rpc HTTP/1.1\r\nHost: {host}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\
         Sec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n"
    );
    if let Some(o) = origin {
        req.push_str(&format!("Origin: {o}\r\n"));
    }
    if let Some(a) = auth {
        req.push_str(&format!("Authorization: {a}\r\n"));
    }
    req.push_str("\r\n");
    let mut s = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    s.write_all(req.as_bytes()).await.unwrap();
    let mut buf = vec![0u8; 512];
    let n = s.read(&mut buf).await.unwrap();
    let head = String::from_utf8_lossy(&buf[..n]).to_string();
    head.split_whitespace().nth(1).unwrap().parse().unwrap()
}

type Ws = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<TcpStream>>;

struct Client {
    ws: Ws,
    next_id: i64,
    pending: Vec<Value>,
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
            pending: vec![],
        }
    }

    async fn hello(&mut self) {
        let r = self
            .call("session.hello", json!({"client": "test", "protocol": 1}))
            .await;
        assert!(r.get("result").is_some(), "hello failed: {r}");
    }

    /// `session.hello` as a client that answers approvals (the IDE).
    async fn hello_approvals(&mut self) {
        let r = self
            .call(
                "session.hello",
                json!({"client": "ide", "protocol": 1, "approvals": true}),
            )
            .await;
        assert!(r.get("result").is_some(), "hello failed: {r}");
    }

    async fn send_raw(&mut self, text: &str) {
        self.ws.send(Message::text(text)).await.unwrap();
    }

    async fn read_json(&mut self) -> Value {
        loop {
            let m = tokio::time::timeout(Duration::from_secs(10), self.ws.next())
                .await
                .expect("timed out waiting for message")
                .expect("stream ended")
                .expect("ws error");
            if let Message::Text(t) = m {
                return serde_json::from_str(t.as_str()).unwrap();
            }
        }
    }

    /// Send a request and return its response; notifications seen meanwhile are queued.
    async fn call(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        let req = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        self.send_raw(&req.to_string()).await;
        loop {
            let v = self.read_json().await;
            if v.get("method").is_some() {
                self.pending.push(v);
            } else {
                assert_eq!(v["id"], json!(id));
                return v;
            }
        }
    }

    async fn next_event(&mut self) -> Value {
        let v = if self.pending.is_empty() {
            self.read_json().await
        } else {
            self.pending.remove(0)
        };
        assert_eq!(v["method"], "event");
        v["params"].clone()
    }
}

fn cwd() -> String {
    std::env::temp_dir().to_str().unwrap().to_string()
}

/// One-shot dispatch (M0 / `subvisor run` semantics): the agent completes after its first turn.
async fn dispatch(c: &mut Client) -> String {
    let r = c
        .call(
            "task.dispatch",
            json!({"prompt": "x", "provider": "fake", "cwd": cwd(), "finishAfterFirstResult": true}),
        )
        .await;
    r["result"]["agentId"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn rejects_missing_or_wrong_token() {
    let s = start(fake(5, Some(1)), 64).await;
    let host = format!("127.0.0.1:{}", s.port);
    assert_eq!(raw_status(s.port, &host, None, None).await, 401);
    assert_eq!(
        raw_status(s.port, &host, None, Some("Bearer wrong")).await,
        401
    );
    assert_eq!(
        raw_status(s.port, &host, None, Some(&format!("Basic {TOKEN}"))).await,
        401
    );
    assert_eq!(
        raw_status(s.port, &host, None, Some(&format!("Bearer {TOKEN}"))).await,
        101
    );
}

#[tokio::test]
async fn rejects_foreign_origin() {
    let s = start(fake(5, Some(1)), 64).await;
    let host = format!("127.0.0.1:{}", s.port);
    let auth = format!("Bearer {TOKEN}");
    assert_eq!(
        raw_status(s.port, &host, Some("https://evil.example"), Some(&auth)).await,
        403
    );
}

#[tokio::test]
async fn rejects_foreign_host() {
    let s = start(fake(5, Some(1)), 64).await;
    let auth = format!("Bearer {TOKEN}");
    let host = format!("evil.example:{}", s.port);
    assert_eq!(raw_status(s.port, &host, None, Some(&auth)).await, 403);
}

#[tokio::test]
async fn accepts_localhost_origin() {
    let s = start(fake(5, Some(1)), 64).await;
    let auth = format!("Bearer {TOKEN}");
    let host = format!("localhost:{}", s.port);
    let origin = format!("http://localhost:{}", s.port);
    assert_eq!(
        raw_status(s.port, &host, Some(&origin), Some(&auth)).await,
        101
    );
    let mut req = format!("ws://127.0.0.1:{}/rpc", s.port)
        .into_client_request()
        .unwrap();
    req.headers_mut()
        .insert("Authorization", auth.parse().unwrap());
    req.headers_mut().insert(
        "Origin",
        format!("http://127.0.0.1:{}", s.port).parse().unwrap(),
    );
    assert!(tokio_tungstenite::connect_async(req).await.is_ok());
}

#[tokio::test]
async fn requires_hello_first() {
    let s = start(fake(5, Some(1)), 64).await;
    let mut c = Client::connect(s.port).await;
    let r = c.call("task.dispatch", json!({})).await;
    assert_eq!(r["error"]["code"], -32005);
}

#[tokio::test]
async fn rejects_protocol_mismatch() {
    let s = start(fake(5, Some(1)), 64).await;
    let mut c = Client::connect(s.port).await;
    let r = c
        .call("session.hello", json!({"client": "t", "protocol": 2}))
        .await;
    assert_eq!(r["error"]["code"], -32004);
    let r = c.call("task.dispatch", json!({})).await;
    assert_eq!(r["error"]["code"], -32005);
}

#[tokio::test]
async fn parse_error_on_garbage() {
    let s = start(fake(5, Some(1)), 64).await;
    let mut c = Client::connect(s.port).await;
    c.send_raw("{not json").await;
    let r = c.read_json().await;
    assert_eq!(r["error"]["code"], -32700);
    assert!(r["id"].is_null());
    c.send_raw("[1,2]").await;
    let r = c.read_json().await;
    assert_eq!(r["error"]["code"], -32600);
    assert!(r["id"].is_null());
}

#[tokio::test]
async fn unknown_method() {
    let s = start(fake(5, Some(1)), 64).await;
    let mut c = Client::connect(s.port).await;
    c.hello().await;
    let r = c.call("nope.nothing", json!({})).await;
    assert_eq!(r["error"]["code"], -32601);
    let r = c.call("task.dispatch", json!({"bogus": 1})).await;
    assert_eq!(r["error"]["code"], -32602);
}

#[tokio::test]
async fn dispatch_subscribe_kill_flow() {
    let s = start(fake(10, None), 1024).await;
    let mut c = Client::connect(s.port).await;
    c.hello().await;
    let agent = dispatch(&mut c).await;
    let r = c
        .call("events.subscribe", json!({"agentId": agent, "afterSeq": 0}))
        .await;
    assert_eq!(r["result"], json!({}));
    let mut deltas = 0;
    while deltas < 2 {
        let e = c.next_event().await;
        assert_eq!(e["agentId"], agent);
        if e["kind"] == "message.delta" {
            deltas += 1;
        }
    }
    let r = c.call("agent.kill", json!({"agentId": agent})).await;
    assert_eq!(r["result"], json!({"state": "killed"}));
    loop {
        let e = c.next_event().await;
        if e["kind"] == "state" && e["payload"]["state"] == "killed" {
            break;
        }
    }
}

#[tokio::test]
async fn subscribe_replays_then_streams_without_gaps_or_dupes() {
    let s = start(fake(5, Some(20)), 1024).await;
    let mut c = Client::connect(s.port).await;
    c.hello().await;
    let agent = dispatch(&mut c).await;
    tokio::time::sleep(Duration::from_millis(40)).await; // mid-run
    let r = c
        .call("events.subscribe", json!({"agentId": agent, "afterSeq": 0}))
        .await;
    assert_eq!(r["result"], json!({}));
    let mut seqs = vec![];
    loop {
        let e = c.next_event().await;
        seqs.push(e["seq"].as_u64().unwrap());
        if e["kind"] == "state" && e["payload"]["state"] == "completed" {
            break;
        }
    }
    let stored: Vec<u64> = s
        .bus
        .store()
        .events_after(Some(&agent), 0, 1000)
        .await
        .unwrap()
        .iter()
        .map(|e| e.seq)
        .collect();
    assert_eq!(seqs, stored);
    assert!(seqs.len() >= 20);
}

#[tokio::test]
async fn lagged_subscriber_recovers_from_store() {
    let s = start(fake(0, Some(200)), 4).await;
    let mut c = Client::connect(s.port).await;
    c.hello().await;
    let agent = dispatch(&mut c).await;
    let r = c
        .call("events.subscribe", json!({"agentId": agent, "afterSeq": 0}))
        .await;
    assert_eq!(r["result"], json!({}));
    tokio::time::sleep(Duration::from_millis(300)).await; // slow reader
    let mut seqs = vec![];
    loop {
        let e = c.next_event().await;
        seqs.push(e["seq"].as_u64().unwrap());
        if e["kind"] == "state" && e["payload"]["state"] == "completed" {
            break;
        }
    }
    let stored: Vec<u64> = s
        .bus
        .store()
        .events_after(Some(&agent), 0, 1000)
        .await
        .unwrap()
        .iter()
        .map(|e| e.seq)
        .collect();
    assert_eq!(
        seqs.iter().collect::<HashSet<_>>().len(),
        seqs.len(),
        "dupes"
    );
    assert_eq!(seqs, stored);
}

#[tokio::test]
async fn request_during_backpressured_replay_gets_a_response() {
    use subvisor_protocol::EventKind;
    use subvisor_store::EventDraft;

    let s = start(fake(5, Some(1)), 64).await;
    // ~20 MB of history so the writer queue and socket buffers both fill.
    let blob = "x".repeat(2048);
    for n in 0..10_000u32 {
        s.bus
            .publish(EventDraft {
                agent_id: "hist".into(),
                task_id: None,
                provider: "fake".into(),
                model: None,
                kind: EventKind::MessageDelta,
                payload: json!({ "n": n, "blob": blob }),
                usage: None,
            })
            .await
            .unwrap();
    }
    let mut c = Client::connect(s.port).await;
    c.hello().await;
    let r = c.call("events.subscribe", json!({"afterSeq": 0})).await;
    assert_eq!(r["result"], json!({}));
    tokio::time::sleep(Duration::from_millis(500)).await; // client is not reading
    let r = c.call("agent.kill", json!({"agentId": "nope"})).await;
    assert_eq!(r["error"]["code"], -32001, "connection was dropped: {r}");
}

/// `agents.list`, `agent.inject` and `agent.finish` drive a conversation.
#[tokio::test]
async fn conversation_over_rpc() {
    let s = start(fake(1, Some(1)), 1024).await;
    let mut c = Client::connect(s.port).await;
    c.hello().await;
    let r = c
        .call(
            "task.dispatch",
            json!({"prompt": "first", "provider": "fake", "cwd": cwd()}),
        )
        .await;
    let agent = r["result"]["agentId"].as_str().unwrap().to_string();
    let r = c
        .call("events.subscribe", json!({"agentId": agent, "afterSeq": 0}))
        .await;
    assert_eq!(r["result"], json!({}));
    let wait_idle = async |c: &mut Client| loop {
        let e = c.next_event().await;
        if e["kind"] == "state" && e["payload"]["state"] == "idle" {
            return;
        }
    };
    wait_idle(&mut c).await;

    let r = c.call("agents.list", json!({})).await;
    let agents = r["result"]["agents"].as_array().unwrap();
    assert_eq!(agents.len(), 1, "{r}");
    assert_eq!(agents[0]["agentId"], agent);
    assert_eq!(agents[0]["state"], "idle");
    assert_eq!(agents[0]["title"], "first");
    assert_eq!(agents[0]["origin"], "subvisor");
    assert!(r["result"]["lastSeq"].as_u64().unwrap() > 0, "{r}");

    let r = c
        .call("agent.inject", json!({"agentId": agent, "text": "again"}))
        .await;
    assert_eq!(r["result"], json!({"delivered": "now"}), "{r}");
    wait_idle(&mut c).await;

    let r = c.call("agent.finish", json!({"agentId": agent})).await;
    assert_eq!(r["result"], json!({"state": "completed"}), "{r}");
    let r = c
        .call("agent.inject", json!({"agentId": agent, "text": "late"}))
        .await;
    assert_eq!(r["error"]["code"], -32002, "{r}");
}

#[tokio::test]
async fn agent_stop_kills_subvisor_agent() {
    let s = start(fake(10, None), 1024).await;
    let mut c = Client::connect(s.port).await;
    c.hello().await;
    let agent = dispatch(&mut c).await;
    let r = c.call("agent.stop", json!({"agentId": agent})).await;
    assert_eq!(r["result"], json!({"state": "killed"}), "{r}");
    let r = c.call("agent.finish", json!({"agentId": "nope"})).await;
    assert_eq!(r["error"]["code"], -32001, "{r}");
}

#[tokio::test]
async fn approval_over_rpc() {
    let s = start(fake(10, None), 1024).await;
    let mut ide = Client::connect(s.port).await;
    ide.hello_approvals().await;
    let r = ide
        .call(
            "task.dispatch",
            json!({"prompt": "x", "provider": "fake", "cwd": cwd()}),
        )
        .await;
    let agent = r["result"]["agentId"].as_str().unwrap().to_string();

    // `subvisor hook` for that agent: its response arrives only once answered.
    let mut hook = Client::connect(s.port).await;
    hook.hello().await;
    let req = json!({"jsonrpc": "2.0", "id": 99, "method": "hook.report", "params": {
        "event": "PermissionRequest",
        "subvisorAgentId": agent,
        "payload": {"hook_event_name": "PermissionRequest", "tool_name": "Write",
                    "tool_input": {"file_path": "/tmp/hello.txt", "content": "hi"},
                    "permission_suggestions": []},
    }});
    hook.send_raw(&req.to_string()).await;

    let mut approval = Value::Null;
    for _ in 0..200 {
        let r = ide.call("approvals.list", json!({})).await;
        if let Some(a) = r["result"]["approvals"].as_array().and_then(|a| a.first()) {
            approval = a.clone();
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(approval["agentId"], json!(agent), "{approval}");
    assert_eq!(approval["toolName"], "Write");
    assert_eq!(approval["filePath"], "/tmp/hello.txt");
    assert_eq!(approval["origin"], "subvisor");
    let ap = approval["approvalId"].as_str().unwrap().to_string();

    let r = ide.call("agents.list", json!({})).await;
    let summary = &r["result"]["agents"][0];
    assert_eq!(summary["pendingApprovals"], 1, "{r}");
    assert_eq!(summary["state"], "awaitingApproval", "{r}");

    let r = ide
        .call(
            "approval.respond",
            json!({"approvalId": ap, "decision": "none"}),
        )
        .await;
    assert_eq!(r["error"]["code"], -32602, "{r}");
    let r = ide
        .call(
            "approval.respond",
            json!({"approvalId": "ap_nope", "decision": "allow"}),
        )
        .await;
    assert_eq!(r["error"]["code"], -32007, "{r}");
    let r = ide
        .call(
            "approval.respond",
            json!({"approvalId": ap, "decision": "allow"}),
        )
        .await;
    assert_eq!(r["result"], json!({}), "{r}");
    let r = ide
        .call(
            "approval.respond",
            json!({"approvalId": ap, "decision": "deny"}),
        )
        .await;
    assert_eq!(r["error"]["code"], -32008, "{r}");

    let resp = hook.read_json().await;
    assert_eq!(resp["id"], 99);
    assert_eq!(
        resp["result"],
        json!({"output": {"hookSpecificOutput": {"hookEventName": "PermissionRequest",
                                                  "decision": {"behavior": "allow"}}}}),
        "{resp}"
    );
    let r = ide.call("approvals.list", json!({})).await;
    assert_eq!(r["result"], json!({"approvals": []}), "{r}");

    // Other events and unknown agents: no output.
    let r = hook
        .call(
            "hook.report",
            json!({"event": "PermissionRequest", "subvisorAgentId": "ag_nope",
                   "payload": {"tool_name": "Bash", "tool_input": {}}}),
        )
        .await;
    assert_eq!(r["result"], json!({}), "{r}");
    let r = hook
        .call(
            "hook.report",
            json!({"event": "Stop", "subvisorAgentId": agent, "payload": {}}),
        )
        .await;
    assert_eq!(r["result"], json!({}), "{r}");
}

/// `subvisor run` keeps M0 behaviour: an agent dispatched by a client that cannot
/// answer approvals, with no approvals-capable client connected, gets no
/// decision at once (the CLI denies). Once an IDE is connected, it asks.
#[tokio::test]
async fn cli_dispatched_agent_asks_only_with_ide_connected() {
    let s = start(fake(10, None), 1024).await;
    let mut cli = Client::connect(s.port).await;
    cli.hello().await;
    let r = cli
        .call(
            "task.dispatch",
            json!({"prompt": "x", "provider": "fake", "cwd": cwd(),
                   "finishAfterFirstResult": true}),
        )
        .await;
    let agent = r["result"]["agentId"].as_str().unwrap().to_string();
    let report = json!({"event": "PermissionRequest", "subvisorAgentId": agent,
        "payload": {"tool_name": "Bash", "tool_input": {"command": "ls"}}});
    let mut hook = Client::connect(s.port).await;
    hook.hello().await;
    let r = tokio::time::timeout(
        Duration::from_secs(2),
        hook.call("hook.report", report.clone()),
    )
    .await
    .expect("must not wait without an approvals-capable client");
    assert_eq!(r["result"], json!({}), "{r}");

    let mut ide = Client::connect(s.port).await;
    ide.hello_approvals().await;
    let req = json!({"jsonrpc": "2.0", "id": 7, "method": "hook.report", "params": report});
    hook.send_raw(&req.to_string()).await;
    let mut ap = Value::Null;
    for _ in 0..200 {
        let r = ide.call("approvals.list", json!({})).await;
        if let Some(a) = r["result"]["approvals"].as_array().and_then(|a| a.first()) {
            ap = a["approvalId"].clone();
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(ap.is_string(), "no approval asked with the IDE connected");
    let r = ide
        .call(
            "approval.respond",
            json!({"approvalId": ap, "decision": "allow"}),
        )
        .await;
    assert_eq!(r["result"], json!({}), "{r}");
    let resp = hook.read_json().await;
    assert_eq!(
        resp["result"]["output"]["hookSpecificOutput"]["decision"]["behavior"], "allow",
        "{resp}"
    );
}

#[tokio::test]
async fn hook_disconnect_resolves_subvisor_approval() {
    let s = start(fake(10, None), 1024).await;
    let mut ide = Client::connect(s.port).await;
    ide.hello_approvals().await;
    let r = ide
        .call(
            "task.dispatch",
            json!({"prompt": "x", "provider": "fake", "cwd": cwd()}),
        )
        .await;
    let agent = r["result"]["agentId"].as_str().unwrap().to_string();
    let mut hook = Client::connect(s.port).await;
    hook.hello().await;
    let req = json!({"jsonrpc": "2.0", "id": 1, "method": "hook.report", "params": {
        "event": "PermissionRequest", "subvisorAgentId": agent,
        "payload": {"tool_name": "Bash", "tool_input": {"command": "ls"}},
    }});
    hook.send_raw(&req.to_string()).await;
    let mut pending = 0;
    for _ in 0..200 {
        let r = ide.call("approvals.list", json!({})).await;
        pending = r["result"]["approvals"].as_array().unwrap().len();
        if pending == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(pending, 1);
    drop(hook);
    let mut state = Value::Null;
    for _ in 0..200 {
        let r = ide.call("agents.list", json!({})).await;
        state = r["result"]["agents"][0].clone();
        if state["pendingApprovals"] == 0 && state["state"] == "running" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(state["pendingApprovals"], 0, "{state}");
    assert_eq!(state["state"], "running", "{state}");
    let evs = s
        .bus
        .store()
        .events_after(Some(&agent), 0, 1000)
        .await
        .unwrap();
    let resolved: Vec<&Value> = evs
        .iter()
        .filter(|e| e.kind == subvisor_protocol::EventKind::ApprovalResolved)
        .map(|e| &e.payload)
        .collect();
    assert_eq!(resolved.len(), 1, "{resolved:?}");
    assert_eq!(resolved[0]["by"], "hookDisconnected");
    assert_eq!(resolved[0]["decision"], "none");
}

#[tokio::test]
async fn settings_over_rpc() {
    let s = start(fake(10, None), 1024).await;
    let mut c = Client::connect(s.port).await;
    c.hello().await;
    let r = c.call("settings.get", json!({})).await;
    assert_eq!(
        r["result"],
        json!({"terminalApprovalTimeoutSecs": 30, "approvalsAvailable": false}),
        "{r}"
    );
    let r = c
        .call("settings.set", json!({"terminalApprovalTimeoutSecs": 5000}))
        .await;
    assert_eq!(r["result"]["terminalApprovalTimeoutSecs"], 3600, "{r}");
    let r = c.call("settings.get", json!({})).await;
    assert_eq!(r["result"]["terminalApprovalTimeoutSecs"], 3600, "{r}");
    let r = c.call("settings.set", json!({})).await;
    assert_eq!(r["error"]["code"], -32602, "{r}");
}

fn terminal_permission(id: i64) -> String {
    json!({"jsonrpc": "2.0", "id": id, "method": "hook.report", "params": {
        "event": "PermissionRequest",
        "claudePid": 4242,
        "payload": {"session_id": "s-1", "cwd": "/tmp", "transcript_path": "/tmp/t.jsonl",
                    "hook_event_name": "PermissionRequest", "tool_name": "Bash",
                    "tool_input": {"command": "ls"}, "permission_suggestions": []},
    }})
    .to_string()
}

/// The IDE (hello with `approvals: true`) gets a terminal session's request
/// first; once it disconnects, requests no longer wait for it.
#[tokio::test]
async fn terminal_approval_over_rpc() {
    let s = start(fake(10, None), 1024).await;
    let mut ide = Client::connect(s.port).await;
    ide.hello_approvals().await;
    let mut hook = Client::connect(s.port).await;
    hook.hello().await;
    hook.send_raw(&terminal_permission(7)).await;

    let mut approval = Value::Null;
    for _ in 0..200 {
        let r = ide.call("approvals.list", json!({})).await;
        if let Some(a) = r["result"]["approvals"].as_array().and_then(|a| a.first()) {
            approval = a.clone();
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(approval["agentId"], "term_s-1", "{approval}");
    assert_eq!(approval["origin"], "terminal");
    let r = ide.call("agents.list", json!({})).await;
    let summary = &r["result"]["agents"][0];
    assert_eq!(summary["origin"], "terminal", "{r}");
    assert_eq!(summary["hasPid"], true, "{r}");
    assert_eq!(summary["sessionId"], "s-1", "{r}");
    let r = ide
        .call(
            "approval.respond",
            json!({"approvalId": approval["approvalId"], "decision": "allow"}),
        )
        .await;
    assert_eq!(r["result"], json!({}), "{r}");
    let resp = hook.read_json().await;
    assert_eq!(resp["id"], 7);
    assert_eq!(
        resp["result"]["output"]["hookSpecificOutput"]["decision"],
        json!({"behavior": "allow"}),
        "{resp}"
    );

    // No approvals-capable client any more: no wait, no output.
    drop(ide);
    tokio::time::sleep(Duration::from_millis(200)).await;
    let params = serde_json::from_str::<Value>(&terminal_permission(0)).unwrap()["params"].clone();
    let r = tokio::time::timeout(Duration::from_secs(2), hook.call("hook.report", params))
        .await
        .expect("request kept waiting for a closed IDE");
    assert_eq!(r["result"], json!({}), "{r}");
}

fn terminal_hook(event: &str, extra: Value) -> Value {
    let mut payload = json!({"session_id": "s-2", "cwd": "/tmp", "transcript_path": "/tmp/t.jsonl",
                             "hook_event_name": event});
    for (k, v) in extra.as_object().unwrap() {
        payload[k] = v.clone();
    }
    // From the current hooks template (an M1-era one passes no version).
    json!({"event": event, "payload": payload,
           "hooksTemplate": subvisor_protocol::HOOKS_TEMPLATE_VERSION})
}

/// Terminal-session control over RPC: queued messages, soft stop, and the
/// Subvisor-run-only methods refused for the terminal origin.
#[tokio::test]
async fn terminal_control_over_rpc() {
    let s = start(fake(10, None), 1024).await;
    let mut c = Client::connect(s.port).await;
    c.hello().await;
    let r = c
        .call(
            "hook.report",
            terminal_hook("UserPromptSubmit", json!({"prompt": "hi"})),
        )
        .await;
    assert_eq!(r["result"], json!({}), "{r}");
    let agent = json!({"agentId": "term_s-2"});

    let r = c
        .call(
            "agent.inject",
            json!({"agentId": "term_s-2", "text": "also"}),
        )
        .await;
    assert_eq!(r["result"], json!({"delivered": "queued"}), "{r}");
    let r = c.call("agents.list", json!({})).await;
    assert_eq!(r["result"]["agents"][0]["queuedMessages"], 1, "{r}");

    let r = c.call("agent.stop", agent.clone()).await;
    assert_eq!(r["result"], json!({"state": "running"}), "{r}");
    for m in ["agent.kill", "agent.finish"] {
        let r = c.call(m, agent.clone()).await;
        assert_eq!(r["error"]["code"], -32009, "{m}: {r}");
    }
    // The hooks reported no claude pid.
    let r = c.call("agent.endSession", agent.clone()).await;
    assert_eq!(r["error"]["code"], -32010, "{r}");
    let r = c.call("agent.takeOver", agent.clone()).await;
    assert_eq!(r["error"]["code"], -32011, "{r}");

    let r = c
        .call(
            "hook.report",
            terminal_hook(
                "PreToolUse",
                json!({"tool_name": "Bash", "tool_input": {"command": "ls"}, "tool_use_id": "t1"}),
            ),
        )
        .await;
    assert_eq!(
        r["result"]["output"]["hookSpecificOutput"]["permissionDecision"], "deny",
        "{r}"
    );
    let r = c
        .call(
            "hook.report",
            terminal_hook("Stop", json!({"stop_hook_active": false})),
        )
        .await;
    assert_eq!(r["result"]["output"]["decision"], "block", "{r}");
    assert_eq!(
        r["result"]["output"]["reason"], "Message from the developer via Subvisor:\nalso",
        "{r}"
    );
}

/// `agent.result` over RPC: a subagent's result once `SubagentStop` reported
/// it, and the errors for a session and a subagent still running.
#[tokio::test]
async fn agent_result_over_rpc() {
    let s = start(fake(10, None), 1024).await;
    let mut c = Client::connect(s.port).await;
    c.hello().await;
    for (event, extra) in [
        ("SubagentStart", json!({"agent_id": "r1"})),
        ("SubagentStart", json!({"agent_id": "r2"})),
        (
            "SubagentStop",
            json!({"agent_id": "r1", "last_assistant_message": "done r1"}),
        ),
    ] {
        let r = c.call("hook.report", terminal_hook(event, extra)).await;
        assert_eq!(r["result"], json!({}), "{r}");
    }
    let r = c.call("agent.result", json!({"agentId": "sub_r1"})).await;
    assert_eq!(r["result"]["text"], "done r1", "{r}");
    assert_eq!(r["result"]["status"], "completed", "{r}");
    let r = c.call("agent.result", json!({"agentId": "sub_r2"})).await;
    assert_eq!(r["error"]["code"], -32017, "{r}");
    let r = c.call("agent.result", json!({"agentId": "term_s-2"})).await;
    assert_eq!(r["error"]["code"], -32016, "{r}");
    let r = c
        .call("agent.result", json!({"agentId": "sub_nobody"}))
        .await;
    assert_eq!(r["error"]["code"], -32001, "{r}");
    // A session-only method on a subagent (spec §5.4).
    let r = c
        .call("agent.inject", json!({"agentId": "sub_r2", "text": "hi"}))
        .await;
    assert_eq!(r["error"]["code"], -32016, "{r}");

    let r = c.call("agents.list", json!({})).await;
    let agents = r["result"]["agents"].as_array().unwrap();
    let sub = agents.iter().find(|a| a["agentId"] == "sub_r1").unwrap();
    assert_eq!(sub["kind"], "subagent", "{r}");
    assert_eq!(sub["parentAgentId"], "term_s-2", "{r}");
    assert_eq!(sub["resultAvailable"], true, "{r}");
    let session = agents.iter().find(|a| a["agentId"] == "term_s-2").unwrap();
    assert_eq!(session["runningSubagents"], 1, "{r}");
}
