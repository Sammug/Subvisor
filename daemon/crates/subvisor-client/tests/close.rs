//! A request issued after the server closed the socket must fail, not hang.

use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::Value;
use subvisor_client::{Client, ClientError};
use tokio_tungstenite::tungstenite::Message;

#[tokio::test]
async fn request_after_server_close_errors_promptly() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let (sock, _) = listener.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(sock).await.unwrap();
        // Answer hello, then drop the connection.
        let Some(Ok(Message::Text(t))) = ws.next().await else {
            return;
        };
        let req: Value = serde_json::from_str(t.as_str()).unwrap();
        let resp = serde_json::json!({
            "jsonrpc": "2.0", "id": req["id"],
            "result": {"daemonVersion": "0", "protocol": 1}
        });
        ws.send(Message::text(resp.to_string())).await.unwrap();
        drop(ws);
    });

    let client = Client::connect(port, "tok").await.unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    for _ in 0..3 {
        let r = tokio::time::timeout(
            Duration::from_secs(5),
            client.request::<_, Value>("anything", serde_json::json!({})),
        )
        .await
        .expect("request hung after close");
        assert!(matches!(r, Err(ClientError::Transport(_))), "{r:?}");
    }
}
