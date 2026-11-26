//! Deterministic adapter used in tests.

use std::time::Duration;

use async_trait::async_trait;
use helm_protocol::EventKind;
use serde_json::json;

use crate::{Adapter, AdapterError, RunContext};

/// Emits `message.delta {"text":"tick N\n"}` every `interval`.
pub struct FakeAdapter {
    pub interval: Duration,
    /// Number of ticks before returning `Ok(())`; runs until cancelled if `None`.
    pub ticks: Option<usize>,
}

#[async_trait]
impl Adapter for FakeAdapter {
    fn provider(&self) -> &'static str {
        "fake"
    }

    async fn run(&self, ctx: RunContext) -> Result<(), AdapterError> {
        let mut n = 0usize;
        loop {
            if self.ticks.is_some_and(|t| n >= t) {
                return Ok(());
            }
            tokio::select! {
                () = ctx.cancel.cancelled() => return Err(AdapterError::Cancelled),
                () = tokio::time::sleep(self.interval) => {}
            }
            n += 1;
            ctx.sink
                .emit(
                    EventKind::MessageDelta,
                    json!({ "text": format!("tick {n}\n") }),
                    None,
                )
                .await?;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};
    use std::time::Instant;

    use async_trait::async_trait;
    use helm_protocol::Usage;
    use serde_json::Value;
    use tokio_util::sync::CancellationToken;

    use super::*;
    use crate::EventSink;

    #[derive(Default, Clone)]
    struct Recorder(Arc<Mutex<Vec<(EventKind, Value)>>>);

    #[async_trait]
    impl EventSink for Recorder {
        async fn emit(
            &self,
            kind: EventKind,
            payload: Value,
            _usage: Option<Usage>,
        ) -> anyhow::Result<()> {
            self.0.lock().unwrap().push((kind, payload));
            Ok(())
        }
    }

    fn ctx(rec: &Recorder, cancel: CancellationToken) -> RunContext {
        RunContext {
            agent_id: "agent_001".into(),
            prompt: "hi".into(),
            model: None,
            cwd: PathBuf::from("."),
            sink: Arc::new(rec.clone()),
            cancel,
        }
    }

    #[tokio::test]
    async fn fake_emits_ticks_then_completes() {
        let rec = Recorder::default();
        let a = FakeAdapter {
            interval: Duration::from_millis(10),
            ticks: Some(3),
        };
        a.run(ctx(&rec, CancellationToken::new())).await.unwrap();
        let ev = rec.0.lock().unwrap();
        assert_eq!(ev.len(), 3);
        assert_eq!(ev[0].0, EventKind::MessageDelta);
        assert_eq!(ev[0].1, json!({"text": "tick 1\n"}));
        assert_eq!(ev[2].1, json!({"text": "tick 3\n"}));
    }

    #[tokio::test]
    async fn fake_cancel_returns_cancelled_quickly() {
        let rec = Recorder::default();
        let cancel = CancellationToken::new();
        let a = FakeAdapter {
            interval: Duration::from_millis(10),
            ticks: None,
        };
        let c = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(30)).await;
            c.cancel();
        });
        let start = Instant::now();
        let res = a.run(ctx(&rec, cancel)).await;
        assert!(matches!(res, Err(AdapterError::Cancelled)));
        assert!(start.elapsed() < Duration::from_secs(1));
    }
}
