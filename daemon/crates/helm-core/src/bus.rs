//! Event bus: redact, persist, then broadcast, strictly in `seq` order.

use helm_protocol::Event;
use helm_store::{EventDraft, Store, StoreError};
use tokio::sync::{Mutex, broadcast};

use crate::redact::redact;

pub struct EventBus {
    store: Store,
    tx: broadcast::Sender<Event>,
    /// Serialises append + broadcast so broadcast order equals `seq` order.
    publish_lock: Mutex<()>,
}

impl EventBus {
    pub fn new(store: Store, capacity: usize) -> EventBus {
        let (tx, _) = broadcast::channel(capacity);
        EventBus {
            store,
            tx,
            publish_lock: Mutex::new(()),
        }
    }

    /// Redact the payload, persist the event, then broadcast it.
    pub async fn publish(&self, mut draft: EventDraft) -> Result<Event, StoreError> {
        redact(&mut draft.payload);
        let _guard = self.publish_lock.lock().await;
        let event = self.store.append(draft).await?;
        // No receivers is not an error.
        let _ = self.tx.send(event.clone());
        Ok(event)
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Event> {
        self.tx.subscribe()
    }

    pub fn store(&self) -> &Store {
        &self.store
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use helm_protocol::EventKind;
    use serde_json::json;

    use super::*;

    fn draft(i: usize, payload: serde_json::Value) -> EventDraft {
        EventDraft {
            agent_id: format!("agent_{i}"),
            task_id: None,
            provider: "test".into(),
            model: None,
            kind: EventKind::SessionStarted,
            payload,
            usage: None,
        }
    }

    #[tokio::test]
    async fn publish_persists_then_broadcasts_in_seq_order() {
        let store = Store::open_memory().await.unwrap();
        let bus = Arc::new(EventBus::new(store, 64));
        let mut rx = bus.subscribe();
        let mut handles = Vec::new();
        for i in 0..10 {
            let bus = bus.clone();
            handles.push(tokio::spawn(async move {
                bus.publish(draft(i, json!({}))).await.unwrap()
            }));
        }
        for h in handles {
            h.await.unwrap();
        }
        let mut seqs = Vec::new();
        for _ in 0..10 {
            seqs.push(rx.recv().await.unwrap().seq);
        }
        assert!(seqs.windows(2).all(|w| w[0] < w[1]), "{seqs:?}");
        let stored: Vec<u64> = bus
            .store()
            .events_after(None, 0, 100)
            .await
            .unwrap()
            .iter()
            .map(|e| e.seq)
            .collect();
        assert_eq!(seqs, stored);
    }

    #[tokio::test]
    async fn publish_redacts_before_persist() {
        let store = Store::open_memory().await.unwrap();
        let bus = EventBus::new(store, 8);
        bus.publish(draft(0, json!({"k": "sk-ant-api03-abcdefghijk"})))
            .await
            .unwrap();
        let stored = bus.store().events_after(None, 0, 10).await.unwrap();
        assert_eq!(stored[0].payload, json!({"k": "[REDACTED]"}));
    }
}
