//! `events.subscribe`: replay from the store, then tail the live bus, with no
//! gaps and no duplicates.
//!
//! The caller subscribes to the bus *before* calling [`run`], so every event
//! published after that point is either in the receiver or already in the store.
//! Live events with `seq <= last_seq` are skipped (already replayed). If the
//! receiver lags, the missed range is re-read from the store.

use std::sync::Arc;

use subvisor_core::bus::EventBus;
use subvisor_protocol::rpc::methods;
use subvisor_protocol::{Event, RpcNotification};
use tokio::sync::broadcast::{self, error::RecvError};

use crate::conn::Out;

const PAGE: u32 = 500;

fn notification(e: &Event) -> RpcNotification {
    RpcNotification {
        jsonrpc: "2.0".into(),
        method: methods::EVENT.into(),
        params: serde_json::to_value(e).unwrap_or_default(),
    }
}

/// Send every stored event with `seq > *last_seq` (filtered), page by page.
/// Returns `false` if the connection is gone or the store failed.
async fn replay(bus: &EventBus, out: &Out, agent: Option<&str>, last_seq: &mut u64) -> bool {
    loop {
        let page = match bus.store().events_after(agent, *last_seq, PAGE).await {
            Ok(p) => p,
            Err(e) => {
                tracing::error!(error = %e, "subscription replay failed");
                out.dead.cancel();
                return false;
            }
        };
        let n = page.len();
        for ev in page {
            if !out.send_wait(&notification(&ev)).await {
                return false;
            }
            *last_seq = ev.seq;
        }
        if n < PAGE as usize {
            return true;
        }
    }
}

pub(crate) async fn run(
    bus: Arc<EventBus>,
    mut rx: broadcast::Receiver<Event>,
    out: Out,
    agent: Option<String>,
    after_seq: u64,
) {
    let agent = agent.as_deref();
    let mut last_seq = after_seq;
    if !replay(&bus, &out, agent, &mut last_seq).await {
        return;
    }
    loop {
        match rx.recv().await {
            Ok(ev) => {
                if ev.seq <= last_seq || agent.is_some_and(|a| ev.agent_id != a) {
                    continue;
                }
                if !out.send_wait(&notification(&ev)).await {
                    return;
                }
                last_seq = ev.seq;
            }
            Err(RecvError::Lagged(n)) => {
                tracing::debug!(skipped = n, "subscriber lagged; re-replaying from store");
                if !replay(&bus, &out, agent, &mut last_seq).await {
                    return;
                }
            }
            Err(RecvError::Closed) => return,
        }
    }
}

#[cfg(test)]
mod tests {
    use axum::extract::ws::Message;
    use serde_json::{Value, json};
    use subvisor_protocol::EventKind;
    use subvisor_store::{EventDraft, Store};
    use tokio::sync::mpsc;
    use tokio_util::sync::CancellationToken;

    use super::*;

    fn draft(agent: &str, n: u32) -> EventDraft {
        EventDraft {
            agent_id: agent.into(),
            task_id: None,
            provider: "fake".into(),
            model: None,
            kind: EventKind::MessageDelta,
            payload: json!({ "n": n }),
            usage: None,
        }
    }

    /// Deterministic lag: overflow the broadcast buffer before the task polls it.
    #[tokio::test]
    async fn lag_is_recovered_from_store_exactly_once() {
        let store = Store::open_memory().await.unwrap();
        let bus = Arc::new(EventBus::new(store, 4));
        let rx = bus.subscribe();
        for n in 0..50 {
            bus.publish(draft("a", n)).await.unwrap();
            bus.publish(draft("b", n)).await.unwrap();
        }
        let (tx, mut wire) = mpsc::channel::<Message>(1024);
        let (ptx, _prx) = mpsc::channel::<Message>(1);
        let out = Out::new(tx, ptx, CancellationToken::new());
        let task = tokio::spawn(run(bus.clone(), rx, out, Some("a".into()), 0));
        for n in 50..60 {
            bus.publish(draft("a", n)).await.unwrap();
        }
        let mut got = vec![];
        while got.len() < 60 {
            let Message::Text(t) = wire.recv().await.unwrap() else {
                panic!("non-text")
            };
            let v: Value = serde_json::from_str(t.as_str()).unwrap();
            assert_eq!(v["params"]["agentId"], "a");
            got.push(v["params"]["payload"]["n"].as_u64().unwrap());
        }
        assert_eq!(got, (0..60).collect::<Vec<_>>());
        task.abort();
    }
}
