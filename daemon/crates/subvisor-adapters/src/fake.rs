//! Deterministic adapter used in tests (and by `subvisor serve --enable-fake`).

use std::collections::VecDeque;
use std::time::Duration;

use async_trait::async_trait;
use serde_json::json;
use subvisor_protocol::EventKind;

use crate::{Adapter, AdapterError, AdapterInput, RunContext};

/// A conversation without a real CLI. The first turn emits
/// `message.delta {"text":"tick N\n"}` every `interval`; every later message is
/// answered with one `message.delta {"text":"echo: <text>\n"}`. Each turn ends with
/// `turn.completed {ok: true, subtype: "success"}`. `Finish` (or a closed inbox)
/// ends the run with `Ok(())`, also during the first turn.
///
/// A message arriving during the first turn is answered after it; with
/// `ticks: None` (`subvisor serve --enable-fake`) it ends the otherwise endless first turn.
pub struct FakeAdapter {
    pub interval: Duration,
    /// Ticks in the first turn; the first turn runs until a message, `Finish`
    /// or cancel if `None`.
    pub ticks: Option<usize>,
}

#[async_trait]
impl Adapter for FakeAdapter {
    fn provider(&self) -> &'static str {
        "fake"
    }

    async fn run(&self, mut ctx: RunContext) -> Result<(), AdapterError> {
        let mut queued: VecDeque<String> = VecDeque::new();
        let mut inbox_open = true;
        let mut n = 0usize;
        while self.ticks.is_none_or(|t| n < t) {
            tokio::select! {
                () = ctx.cancel.cancelled() => return Err(AdapterError::Cancelled),
                input = ctx.inbox.recv(), if inbox_open => match input {
                    Some(AdapterInput::Message(text)) => {
                        queued.push_back(text);
                        if self.ticks.is_none() {
                            break;
                        }
                        continue;
                    }
                    Some(AdapterInput::Finish) | None => {
                        if ctx.finish_after_first_result || self.ticks.is_none() {
                            return Ok(());
                        }
                        // Finish the bounded first turn, answer what was queued, end.
                        inbox_open = false;
                        continue;
                    }
                },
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
        turn_completed(&ctx).await?;
        if ctx.finish_after_first_result {
            return Ok(());
        }
        loop {
            let input = match queued.pop_front() {
                Some(text) => Some(AdapterInput::Message(text)),
                None if !inbox_open => None,
                None => tokio::select! {
                    () = ctx.cancel.cancelled() => return Err(AdapterError::Cancelled),
                    i = ctx.inbox.recv() => i,
                },
            };
            match input {
                Some(AdapterInput::Message(text)) => {
                    ctx.sink
                        .emit(
                            EventKind::MessageDelta,
                            json!({ "text": format!("echo: {text}\n") }),
                            None,
                        )
                        .await?;
                    turn_completed(&ctx).await?;
                }
                Some(AdapterInput::Finish) | None => return Ok(()),
            }
        }
    }
}

async fn turn_completed(ctx: &RunContext) -> Result<(), AdapterError> {
    ctx.sink
        .emit(
            EventKind::TurnCompleted,
            json!({ "ok": true, "subtype": "success" }),
            None,
        )
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};
    use std::time::Instant;

    use async_trait::async_trait;
    use serde_json::Value;
    use subvisor_protocol::Usage;
    use tokio::sync::mpsc;
    use tokio_util::sync::CancellationToken;

    use super::*;
    use crate::{AdapterInput, EventSink};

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

    fn ctx(rec: &Recorder, cancel: CancellationToken) -> (RunContext, mpsc::Sender<AdapterInput>) {
        let (tx, inbox) = mpsc::channel(8);
        let ctx = RunContext {
            agent_id: "agent_001".into(),
            prompt: "hi".into(),
            model: None,
            cwd: PathBuf::from("."),
            sink: Arc::new(rec.clone()),
            cancel,
            inbox,
            resume_session_id: None,
            plugin_dir: None,
            finish_after_first_result: false,
        };
        (ctx, tx)
    }

    fn turn_done() -> (EventKind, Value) {
        (
            EventKind::TurnCompleted,
            json!({"ok": true, "subtype": "success"}),
        )
    }

    #[tokio::test]
    async fn fake_emits_ticks_then_completes() {
        let rec = Recorder::default();
        let a = FakeAdapter {
            interval: Duration::from_millis(10),
            ticks: Some(3),
        };
        let (mut c, _tx) = ctx(&rec, CancellationToken::new());
        c.finish_after_first_result = true;
        a.run(c).await.unwrap();
        let ev = rec.0.lock().unwrap();
        assert_eq!(ev.len(), 4);
        assert_eq!(ev[0].0, EventKind::MessageDelta);
        assert_eq!(ev[0].1, json!({"text": "tick 1\n"}));
        assert_eq!(ev[2].1, json!({"text": "tick 3\n"}));
        assert_eq!(ev[3], turn_done());
    }

    #[tokio::test]
    async fn fake_answers_messages_until_finish() {
        let rec = Recorder::default();
        let a = FakeAdapter {
            interval: Duration::from_millis(1),
            ticks: Some(1),
        };
        let (c, tx) = ctx(&rec, CancellationToken::new());
        tx.send(AdapterInput::Message("again".into()))
            .await
            .unwrap();
        tx.send(AdapterInput::Finish).await.unwrap();
        a.run(c).await.unwrap();
        let ev = rec.0.lock().unwrap();
        assert_eq!(
            *ev,
            vec![
                (EventKind::MessageDelta, json!({"text": "tick 1\n"})),
                turn_done(),
                (EventKind::MessageDelta, json!({"text": "echo: again\n"})),
                turn_done(),
            ]
        );
    }

    /// `ticks: None` (`subvisor serve --enable-fake`): a message ends the endless first
    /// turn and is answered; `Finish` ends the run.
    #[tokio::test]
    async fn endless_fake_answers_message_and_finishes() {
        let rec = Recorder::default();
        let a = FakeAdapter {
            interval: Duration::from_millis(5),
            ticks: None,
        };
        let (c, tx) = ctx(&rec, CancellationToken::new());
        tx.send(AdapterInput::Message("m".into())).await.unwrap();
        tx.send(AdapterInput::Finish).await.unwrap();
        tokio::time::timeout(Duration::from_secs(1), a.run(c))
            .await
            .expect("endless fake ignored its inbox")
            .unwrap();
        let ev = rec.0.lock().unwrap();
        let n = ev.len();
        assert!(n >= 3, "{ev:?}");
        assert_eq!(
            ev[n - 3..],
            [
                turn_done(),
                (EventKind::MessageDelta, json!({"text": "echo: m\n"})),
                turn_done(),
            ]
        );
    }

    #[tokio::test]
    async fn endless_fake_ends_on_finish() {
        let rec = Recorder::default();
        let a = FakeAdapter {
            interval: Duration::from_millis(5),
            ticks: None,
        };
        let (c, tx) = ctx(&rec, CancellationToken::new());
        tx.send(AdapterInput::Finish).await.unwrap();
        tokio::time::timeout(Duration::from_secs(1), a.run(c))
            .await
            .expect("endless fake ignored Finish")
            .unwrap();
    }

    #[tokio::test]
    async fn fake_ends_when_inbox_closes() {
        let rec = Recorder::default();
        let a = FakeAdapter {
            interval: Duration::from_millis(1),
            ticks: Some(1),
        };
        let (c, tx) = ctx(&rec, CancellationToken::new());
        drop(tx);
        tokio::time::timeout(Duration::from_secs(1), a.run(c))
            .await
            .unwrap()
            .unwrap();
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
        let (c, _tx) = ctx(&rec, cancel);
        let res = a.run(c).await;
        assert!(matches!(res, Err(AdapterError::Cancelled)));
        assert!(start.elapsed() < Duration::from_secs(1));
    }
}
