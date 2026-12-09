//! SQLite persistence (sqlx): append-only event log and daemon settings.
//!
//! See PLAN.md §3.3.

use std::path::Path;
use std::str::FromStr;

use chrono::{DateTime, SubsecRound, Utc};
use serde_json::Value;
use sqlx::Row;
use sqlx::sqlite::{
    SqliteConnectOptions, SqliteJournalMode, SqlitePool, SqlitePoolOptions, SqliteRow,
};
use subvisor_protocol::{Event, EventKind, PROTOCOL_VERSION, Usage};

/// Errors produced by the store.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("database error: {0}")]
    Sqlx(#[from] sqlx::Error),
    #[error("migration error: {0}")]
    Migrate(#[from] sqlx::migrate::MigrateError),
    #[error("serialization error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("invalid timestamp: {0}")]
    Timestamp(#[from] chrono::ParseError),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("corrupt row: {0}")]
    Corrupt(String),
}

/// An event before the store assigns `v`, `seq` and `ts`.
#[derive(Debug, Clone)]
pub struct EventDraft {
    pub agent_id: String,
    pub task_id: Option<String>,
    pub provider: String,
    pub model: Option<String>,
    pub kind: EventKind,
    pub payload: Value,
    pub usage: Option<Usage>,
}

/// An agent whose most recent `state` event is not terminal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnfinishedAgent {
    pub agent_id: String,
    pub task_id: Option<String>,
    pub provider: String,
    pub model: Option<String>,
}

/// Append-only SQLite event log.
#[derive(Clone)]
pub struct Store {
    pool: SqlitePool,
}

fn kind_to_str(kind: EventKind) -> Result<String, StoreError> {
    match serde_json::to_value(kind)? {
        Value::String(s) => Ok(s),
        other => Err(StoreError::Corrupt(format!("kind serialized to {other}"))),
    }
}

fn kind_from_str(s: &str) -> Result<EventKind, StoreError> {
    Ok(serde_json::from_value(Value::String(s.to_owned()))?)
}

fn row_to_event(row: &SqliteRow) -> Result<Event, StoreError> {
    let seq: i64 = row.try_get("seq")?;
    let ts: String = row.try_get("ts")?;
    let kind: String = row.try_get("kind")?;
    let payload: String = row.try_get("payload")?;
    let usage: Option<String> = row.try_get("usage")?;
    Ok(Event {
        v: PROTOCOL_VERSION,
        seq: u64::try_from(seq).map_err(|_| StoreError::Corrupt(format!("negative seq {seq}")))?,
        ts: DateTime::parse_from_rfc3339(&ts)?.with_timezone(&Utc),
        agent_id: row.try_get("agent_id")?,
        task_id: row.try_get("task_id")?,
        provider: row.try_get("provider")?,
        model: row.try_get("model")?,
        kind: kind_from_str(&kind)?,
        payload: serde_json::from_str(&payload)?,
        usage: usage.as_deref().map(serde_json::from_str).transpose()?,
    })
}

impl Store {
    /// Open (creating if needed) a database file, run migrations, enable WAL.
    /// On Unix the file is restricted to mode 0600.
    pub async fn open(path: &Path) -> Result<Store, StoreError> {
        // Pre-create at 0600 so SQLite's -wal/-shm sidecars inherit the mode.
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            std::fs::OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(false)
                .mode(0o600)
                .open(path)?;
        }
        let opts = SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal);
        let pool = SqlitePoolOptions::new().connect_with(opts).await?;
        sqlx::migrate!().run(&pool).await?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        }
        Ok(Store { pool })
    }

    /// Open an in-memory database (single connection: memory DBs are per-connection).
    pub async fn open_memory() -> Result<Store, StoreError> {
        let opts = SqliteConnectOptions::from_str("sqlite::memory:")?;
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(opts)
            .await?;
        sqlx::migrate!().run(&pool).await?;
        Ok(Store { pool })
    }

    /// Append an event, assigning `seq` and `ts` (UTC, millisecond precision).
    pub async fn append(&self, draft: EventDraft) -> Result<Event, StoreError> {
        let ts = Utc::now().trunc_subsecs(3);
        let kind = kind_to_str(draft.kind)?;
        let payload = serde_json::to_string(&draft.payload)?;
        let usage = draft
            .usage
            .as_ref()
            .map(serde_json::to_string)
            .transpose()?;
        let ts_str = ts.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        let result = sqlx::query(
            "INSERT INTO events (ts, agent_id, task_id, provider, model, kind, payload, usage) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&ts_str)
        .bind(&draft.agent_id)
        .bind(&draft.task_id)
        .bind(&draft.provider)
        .bind(&draft.model)
        .bind(&kind)
        .bind(&payload)
        .bind(&usage)
        .execute(&self.pool)
        .await?;
        let seq = u64::try_from(result.last_insert_rowid())
            .map_err(|_| StoreError::Corrupt("negative rowid".into()))?;
        Ok(Event {
            v: PROTOCOL_VERSION,
            seq,
            ts,
            agent_id: draft.agent_id,
            task_id: draft.task_id,
            provider: draft.provider,
            model: draft.model,
            kind: draft.kind,
            payload: draft.payload,
            usage: draft.usage,
        })
    }

    /// Events with `seq > after_seq`, ascending, at most `limit`.
    /// `agent_id = None` returns all agents' events.
    pub async fn events_after(
        &self,
        agent_id: Option<&str>,
        after_seq: u64,
        limit: u32,
    ) -> Result<Vec<Event>, StoreError> {
        let after = i64::try_from(after_seq).unwrap_or(i64::MAX);
        let rows = sqlx::query(
            "SELECT seq, ts, agent_id, task_id, provider, model, kind, payload, usage \
             FROM events WHERE seq > ?1 AND (?2 IS NULL OR agent_id = ?2) \
             ORDER BY seq ASC LIMIT ?3",
        )
        .bind(after)
        .bind(agent_id)
        .bind(i64::from(limit))
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(row_to_event).collect()
    }

    /// The highest `seq` stored, or 0 for an empty log.
    pub async fn last_seq(&self) -> Result<u64, StoreError> {
        let seq: i64 = sqlx::query_scalar("SELECT COALESCE(MAX(seq), 0) FROM events")
            .fetch_one(&self.pool)
            .await?;
        u64::try_from(seq).map_err(|_| StoreError::Corrupt(format!("negative seq {seq}")))
    }

    /// The value stored under `key`, if any.
    pub async fn get_setting(&self, key: &str) -> Result<Option<String>, StoreError> {
        Ok(
            sqlx::query_scalar("SELECT value FROM settings WHERE key = ?")
                .bind(key)
                .fetch_optional(&self.pool)
                .await?,
        )
    }

    /// Store `value` under `key`, replacing any previous value.
    pub async fn set_setting(&self, key: &str, value: &str) -> Result<(), StoreError> {
        sqlx::query(
            "INSERT INTO settings (key, value) VALUES (?, ?) \
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        )
        .bind(key)
        .bind(value)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Agents whose LAST `state` event is not `completed`, `failed`, `killed` or `ended`
    /// (ordered by first appearance). Used to reconcile after an unclean exit.
    pub async fn agents_without_terminal_state(&self) -> Result<Vec<UnfinishedAgent>, StoreError> {
        let rows = sqlx::query(
            "SELECT agent_id, task_id, provider, model, payload FROM events e \
             WHERE kind = 'state' \
               AND seq = (SELECT MAX(seq) FROM events WHERE agent_id = e.agent_id AND kind = 'state') \
             ORDER BY seq ASC",
        )
        .fetch_all(&self.pool)
        .await?;
        let mut out = Vec::new();
        for row in &rows {
            let payload: String = row.try_get("payload")?;
            let v: Value = serde_json::from_str(&payload)?;
            let terminal = matches!(
                v.get("state").and_then(Value::as_str),
                Some("completed" | "failed" | "killed" | "ended")
            );
            if !terminal {
                out.push(UnfinishedAgent {
                    agent_id: row.try_get("agent_id")?,
                    task_id: row.try_get("task_id")?,
                    provider: row.try_get("provider")?,
                    model: row.try_get("model")?,
                });
            }
        }
        Ok(out)
    }

    /// The `claude` pid and the time of the latest `session.started` of each
    /// terminal session (`term_` agent) that has one with a pid. After a
    /// restart, those processes are known sessions until their next hook
    /// registers them again.
    pub async fn terminal_session_pids(&self) -> Result<Vec<(u32, DateTime<Utc>)>, StoreError> {
        let rows = sqlx::query(
            "SELECT ts, payload FROM events e \
             WHERE kind = 'session.started' AND substr(agent_id, 1, 5) = 'term_' \
               AND seq = (SELECT MAX(seq) FROM events \
                          WHERE agent_id = e.agent_id AND kind = 'session.started') \
             ORDER BY seq ASC",
        )
        .fetch_all(&self.pool)
        .await?;
        let mut out = Vec::new();
        for row in &rows {
            let payload: String = row.try_get("payload")?;
            let v: Value = serde_json::from_str(&payload)?;
            let Some(pid) = v
                .get("pid")
                .and_then(Value::as_u64)
                .and_then(|p| u32::try_from(p).ok())
            else {
                continue;
            };
            let ts: String = row.try_get("ts")?;
            out.push((pid, DateTime::parse_from_rfc3339(&ts)?.with_timezone(&Utc)));
        }
        Ok(out)
    }

    /// Pauses a restart must keep: agent id and deadline (as stored) of each
    /// agent whose latest `pause.*` event is `pause.requested` with a
    /// deadline still in the future (ordered by that event).
    pub async fn unreleased_pauses(&self) -> Result<Vec<(String, String)>, StoreError> {
        let rows = sqlx::query(
            "SELECT agent_id, kind, payload FROM events e \
             WHERE kind IN ('pause.requested', 'pause.released') \
               AND seq = (SELECT MAX(seq) FROM events \
                          WHERE agent_id = e.agent_id \
                            AND kind IN ('pause.requested', 'pause.released')) \
             ORDER BY seq ASC",
        )
        .fetch_all(&self.pool)
        .await?;
        let now = Utc::now();
        let mut out = Vec::new();
        for row in &rows {
            let kind: String = row.try_get("kind")?;
            if kind_from_str(&kind)? != EventKind::PauseRequested {
                continue;
            }
            let payload: String = row.try_get("payload")?;
            let v: Value = serde_json::from_str(&payload)?;
            let Some(deadline) = v.get("deadline").and_then(Value::as_str) else {
                continue;
            };
            let in_time = DateTime::parse_from_rfc3339(deadline).is_ok_and(|d| d > now);
            if in_time {
                out.push((row.try_get("agent_id")?, deadline.to_string()));
            }
        }
        Ok(out)
    }
}
