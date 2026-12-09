CREATE TABLE events (
    seq      INTEGER PRIMARY KEY AUTOINCREMENT,
    ts       TEXT NOT NULL,
    agent_id TEXT NOT NULL,
    task_id  TEXT,
    provider TEXT NOT NULL,
    model    TEXT,
    kind     TEXT NOT NULL,
    payload  TEXT NOT NULL,
    usage    TEXT
);

CREATE INDEX events_agent_seq ON events (agent_id, seq);
