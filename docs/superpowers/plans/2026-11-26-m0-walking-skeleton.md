# M0 Walking Skeleton Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Dispatch an Anthropic-backed agent from the `helm` CLI, watch its normalized events stream over the daemon's WebSocket, kill it, and find every event persisted in SQLite.

**Architecture:** `helmd` (axum) exposes JSON-RPC 2.0 over `ws://127.0.0.1:<port>/rpc`, authenticated by a bearer token published in `~/.helm/daemon.json`. A `Supervisor` runs one tokio task per agent through an `Adapter` trait; adapters emit events into an `EventBus` that appends to SQLite (assigning `seq`) and then broadcasts to subscribers. The Anthropic adapter runs its own streaming tool loop with a single `fs.read` tool.

**Tech Stack:** Rust 1.96 / edition 2024, tokio, axum 0.8 (ws), sqlx 0.9 (sqlite), reqwest 0.13, tokio-tungstenite 0.30, schemars 1.x, clap 4, wiremock (tests), quicktype 26 (Kotlin/TS codegen).

**Spec:** [PLAN.md](../../../PLAN.md) — §4 Protocol, §5 Phase 0, §6 Security, §7 Testing.

## Global Constraints

- Bind `127.0.0.1` only; reject any non-loopback bind (PLAN §6).
- Bearer token on every connection; strict `Origin` and `Host` checks (PLAN §6).
- Discovery file `~/.helm/daemon.json` with fields `port`, `token`, `pid`, `version`, mode `0600`; `~/.helm/` mode `0700` (PLAN §4, §6). `HELM_HOME` env var overrides `~/.helm` (needed for tests).
- Provider API keys come from the OS keychain (fallback: `ANTHROPIC_API_KEY` env). Never written to config, logs or events. Redaction filter on the event pipeline (PLAN §6).
- No telemetry; only api.anthropic.com receives prompts (PLAN §6).
- Rust types in `helm-protocol` are the only source of truth; generated JSON Schema / Kotlin / TS are never hand-edited; CI fails on drift (PLAN §2, §4).
- Anthropic: model default `claude-opus-5-5`; header `anthropic-version: 2026-10-21`; no SDK exists for Rust, so raw HTTP. Thinking cannot be disabled on this model — send `thinking: {type: "adaptive", display: "summarized"}` and `output_config: {effort: "high"}`; never send `temperature`/`top_p`/`top_k`/`budget_tokens`/forced `tool_choice`. Enable server-side refusal fallback: header `anthropic-beta: server-side-fallback-2026-07-01` + body `fallbacks: "default"`. Assistant content (incl. `thinking` blocks with `signature`, and any unknown block types such as `fallback`) must be sent back **byte-for-byte unchanged**.
- API tool names must match `^[a-zA-Z0-9_-]{1,64}$`: the wire name is `fs_read`, the Helm tool id in events is `fs.read`.
- USD in `usage` is `0.0` in M0 (pricing table is Phase 2; never hard-code prices).
- Workspace lints: `unsafe_code = "deny"`, clippy `-D warnings`, `cargo fmt` clean.

## Review Focus

1. **Kill racing completion / kill mid-stream** — a kill while the HTTP stream or a tool call is in flight stops the agent within 1 s, and exactly one terminal `state` event is persisted per agent, whichever wins. Test: Task 7 `kill_vs_complete_race_has_one_terminal_state`, Task 6 `cancel_during_stream_returns_promptly`.
2. **Late or slow `tail` subscriber** — subscribing mid-run or lagging behind the broadcast buffer yields every event exactly once, in `seq` order, no gaps. Test: Task 8 `subscribe_replays_then_streams_without_gaps_or_dupes` and `lagged_subscriber_recovers_from_store`.
3. **`fs.read` escaping the working directory** — `../`, absolute paths, and symlinks pointing outside `cwd` are refused; huge and binary files return a tool error, not a crash. Test: Task 5 `fs_read_*` cases.
4. **Stale `daemon.json` after a crash** — a dead pid/port in the file makes the CLI report "not running" and a new `helmd` overwrite it; a live daemon makes a second `helmd` refuse to start. Test: Task 9 `stale_discovery_is_replaced`, `second_daemon_refuses`.
5. **API failure modes** — missing key, 401, 429-then-success, mid-stream `error` event, `refusal`, `max_tokens` with a pending `tool_use` → agent ends `failed` with an `error` event naming the cause; no hang, tools never run on a refused/truncated turn. Test: Task 6 `anthropic_*` cases.

---

## File Structure

```
daemon/
├── Cargo.toml                                   # + new workspace deps, + helm-client member (via crates/*)
├── crates/
│   ├── helm-protocol/src/{lib.rs, rpc.rs, payloads.rs}
│   ├── helm-store/{migrations/0001_events.sql, src/lib.rs, tests/store.rs}
│   ├── helm-core/src/{lib.rs, redact.rs, fsm.rs, bus.rs, supervisor.rs}, tests/supervisor.rs
│   ├── helm-adapters/src/{lib.rs, fake.rs, tools/fs_read.rs, sse.rs, anthropic/{mod.rs, request.rs, turn.rs}}
│   │                 tests/{anthropic.rs, fixtures/anthropic/*.sse}
│   ├── helm-server/src/{lib.rs, auth.rs, conn.rs, subscribe.rs}, tests/server.rs
│   └── helm-client/src/{lib.rs, discovery.rs, secrets.rs} # NEW crate
└── bins/
    ├── helmd/src/main.rs, tests/e2e.rs
    └── helm/src/{main.rs, format.rs}
protocol/
├── package.json, pnpm-lock.yaml                 # quicktype pinned
├── generated/kotlin/HelmProtocol.kt             # generated
└── generated/ts/helm-protocol.ts                # generated
docs/adr/{0001-protocol-and-transport.md, 0002-adapter-trait.md}
.github/workflows/ci.yml
```

Dependency direction: `protocol ← store ← core → adapters`; `server → core`; `client → protocol`; `helmd → server, core, adapters, store, client(discovery)`; `helm → client`. Adapters never depend on core.

---

### Task 1: Protocol — JSON-RPC envelope, method params, event payloads

**Files:**
- Create: `daemon/crates/helm-protocol/src/rpc.rs`, `daemon/crates/helm-protocol/src/payloads.rs`
- Modify: `daemon/crates/helm-protocol/src/lib.rs` (re-export modules; extend `schemas()`)
- Create: `protocol/fixtures/event.state.killed.json`, `protocol/fixtures/event.message.delta.json`
- Test: `daemon/crates/helm-protocol/tests/protocol.rs`

**Interfaces:**
- Produces (all `Serialize + Deserialize + JsonSchema + Debug + Clone + PartialEq`, `#[serde(rename_all = "camelCase")]`):
  - `rpc::RequestId` — `#[serde(untagged)] enum { Num(i64), Str(String) }`
  - `rpc::RpcRequest { jsonrpc: String, id: RequestId, method: String, #[serde(default)] params: Value }`
  - `rpc::RpcResponse { jsonrpc: String, id: Option<RequestId>, result: Option<Value>, error: Option<RpcError> }` (skip `None` fields) + `RpcResponse::ok(id, Value)`, `RpcResponse::err(Option<RequestId>, RpcError)`
  - `rpc::RpcError { code: i32, message: String, data: Option<Value> }`
  - `rpc::RpcNotification { jsonrpc: String, method: String, params: Value }`
  - `rpc::codes`: `PARSE_ERROR=-32700, INVALID_REQUEST=-32600, METHOD_NOT_FOUND=-32601, INVALID_PARAMS=-32602, INTERNAL_ERROR=-32603, AGENT_NOT_FOUND=-32001, AGENT_NOT_RUNNING=-32002, UNKNOWN_PROVIDER=-32003, PROTOCOL_MISMATCH=-32004, HELLO_REQUIRED=-32005, INVALID_CWD=-32006`
  - `rpc::methods`: `SESSION_HELLO="session.hello", TASK_DISPATCH="task.dispatch", AGENT_KILL="agent.kill", EVENTS_SUBSCRIBE="events.subscribe", EVENT="event"`
  - `HelloParams { client: String, protocol: u32 }` → `HelloResult { daemon_version: String, protocol: u32 }`
  - `DispatchParams { prompt: String, #[serde(default = "anthropic")] provider: String, model: Option<String>, cwd: String }` → `DispatchResult { task_id: String, agent_id: String }`
  - `KillParams { agent_id: String }` → `KillResult { state: AgentState }`
  - `SubscribeParams { agent_id: Option<String>, #[serde(default)] after_seq: u64 }` → `SubscribeResult {}` (empty object)
  - `payloads::StatePayload { state: AgentState, reason: Option<String> }`
  - `payloads::TextDeltaPayload { text: String }` (for `message.delta` and `reasoning.delta`)
  - `payloads::ToolCallPayload { call_id: String, tool: String, args: Value, risk: Risk }`, `Risk` = `low|medium|high` (lowercase)
  - `payloads::ToolResultPayload { call_id: String, tool: String, ok: bool, output: String }` (output truncated to 2048 chars + `"…"`)
  - `payloads::ErrorPayload { message: String, code: Option<String> }`
  - `AgentState` gains `is_terminal(self) -> bool` (`Completed|Failed|Killed`).
- `schemas()` adds keys `rpc-request`, `rpc-response`, `rpc-notification`, `hello-params`, `hello-result`, `dispatch-params`, `dispatch-result`, `kill-params`, `kill-result`, `subscribe-params`, `state-payload`, `text-delta-payload`, `tool-call-payload`, `tool-result-payload`, `error-payload`.

- [ ] **Step 1: Write failing tests** in `tests/protocol.rs`:
  - `dispatch_params_defaults_provider_to_anthropic`: `from_str(r#"{"prompt":"p","cwd":"/r"}"#)` → `provider == "anthropic"`, `model == None`.
  - `rpc_response_ok_omits_error`: `to_value(RpcResponse::ok(RequestId::Num(1), json!({})))` == `json!({"jsonrpc":"2.0","id":1,"result":{}})`.
  - `rpc_request_accepts_string_id`: parses `{"jsonrpc":"2.0","id":"a","method":"m"}` with `params == Value::Null`.
  - `terminal_states`: `Completed/Failed/Killed` terminal; `Created/Running/AwaitingApproval/Paused` not.
  - Add the two fixtures (state payload `{"state":"killed","reason":"user"}`, delta `{"text":"Hel"}`); the existing round-trip test must pass on them.
- [ ] **Step 2:** `cd daemon && cargo test -p helm-protocol` → FAIL (unresolved items).
- [ ] **Step 3:** Implement the types above; `cargo run -p helm-protocol --bin export-schema`.
- [ ] **Step 4:** `cargo test -p helm-protocol` → PASS (incl. drift + fixture tests).
- [ ] **Step 5:** Commit `feat(protocol): JSON-RPC envelope, M0 method params, event payloads`.

### Task 2: Kotlin + TS codegen pipeline with drift check

**Files:**
- Create: `protocol/package.json`, `protocol/pnpm-lock.yaml`, `protocol/scripts/gen.sh`
- Create (generated): `protocol/generated/kotlin/HelmProtocol.kt`, `protocol/generated/ts/helm-protocol.ts`
- Modify: `protocol/README.md`, `.github/workflows/ci.yml`, `.vscode/tasks.json`

**Interfaces:**
- Produces: `pnpm --dir protocol gen` regenerates both files from `protocol/schemas/*.schema.json`. Kotlin package `dev.helm.protocol`, kotlinx.serialization framework; TS just-types.

- [ ] **Step 1:** `package.json` with `"private": true`, devDependency `quicktype` pinned to `26.0.0` exact, `"packageManager": "pnpm@<current>"`, script `"gen": "bash scripts/gen.sh"`. Use `corepack pnpm` (pnpm is not installed globally).
- [ ] **Step 2:** `gen.sh`: `quicktype --src-lang schema --lang kotlin --framework kotlinx --package dev.helm.protocol -o generated/kotlin/HelmProtocol.kt schemas/*.schema.json` and `quicktype --src-lang schema --lang typescript --just-types -o generated/ts/helm-protocol.ts schemas/*.schema.json`; prepend a `// GENERATED — do not edit. Source: daemon/crates/helm-protocol` header. Verify flag names with `quicktype --help` for the pinned version.
- [ ] **Step 3:** Run `corepack pnpm --dir protocol install && corepack pnpm --dir protocol gen`. Expected: both files exist; `grep -q "class Event" generated/kotlin/HelmProtocol.kt` and `grep -q "interface Event" generated/ts/helm-protocol.ts` succeed. Run gen twice; `git diff --exit-code protocol/generated` is clean (deterministic output).
- [ ] **Step 4:** CI job `protocol-codegen`: checkout, setup-node (Node 22 LTS or newer), `corepack enable`, `pnpm --dir protocol install --frozen-lockfile`, `pnpm --dir protocol gen`, `git diff --exit-code protocol/generated`. Add VS Code task `protocol: gen`. Document in `protocol/README.md`: change Rust → `export-schema` → `gen`.
- [ ] **Step 5:** Commit `build(protocol): Kotlin and TS codegen via quicktype with CI drift check`.

### Task 3: helm-store — SQLite event log

**Files:**
- Create: `daemon/crates/helm-store/migrations/0001_events.sql`, `daemon/crates/helm-store/tests/store.rs`
- Modify: `daemon/crates/helm-store/src/lib.rs`, `daemon/crates/helm-store/Cargo.toml`

**Interfaces:**
- Consumes: `helm_protocol::{Event, EventKind, Usage, PROTOCOL_VERSION}`
- Produces:
  - `pub struct EventDraft { agent_id: String, task_id: Option<String>, provider: String, model: Option<String>, kind: EventKind, payload: Value, usage: Option<Usage> }`
  - `#[derive(Clone)] pub struct Store` with `async fn open(path: &Path) -> Result<Store, StoreError>`, `async fn open_memory() -> Result<Store, StoreError>`, `async fn append(&self, draft: EventDraft) -> Result<Event, StoreError>`, `async fn events_after(&self, agent_id: Option<&str>, after_seq: u64, limit: u32) -> Result<Vec<Event>, StoreError>`
  - `pub enum StoreError` (thiserror; wraps sqlx / serde_json / migrate errors)

Schema (`0001_events.sql`): table `events(seq INTEGER PRIMARY KEY AUTOINCREMENT, ts TEXT NOT NULL, agent_id TEXT NOT NULL, task_id TEXT, provider TEXT NOT NULL, model TEXT, kind TEXT NOT NULL, payload TEXT NOT NULL, usage TEXT)` + index `events_agent_seq(agent_id, seq)`. `kind` stored as its serde string (`"tool_call.requested"`). `ts` = `Utc::now()` truncated to milliseconds, RFC 3339. Use runtime `sqlx::query` (no compile-time macros → no `DATABASE_URL`); migrations via `sqlx::migrate!()`. `open()` creates the file, sets WAL + `foreign_keys=ON`, and on Unix chmods the db file to `0600`. `open_memory` must use a single-connection pool (in-memory DBs are per-connection).

- [ ] **Step 1: Failing tests** (`tests/store.rs`, `#[tokio::test]`):
  - `append_assigns_increasing_seq`: three appends → seqs `1,2,3`, `v == 1`.
  - `events_after_filters_by_agent_and_seq`: agents A,B interleaved; `events_after(Some("A"), 1, 100)` returns only A events with seq > 1, ascending.
  - `events_after_respects_limit`.
  - `round_trips_payload_and_usage`: appended event equals the one read back (incl. `usage`, `model: None`).
  - `persists_across_reopen`: `open(tempdir/helm.db)`, append, drop, reopen → event present.
  - `db_file_is_0600` (`#[cfg(unix)]`).
- [ ] **Step 2:** `cargo test -p helm-store` → FAIL.
- [ ] **Step 3:** Implement. Deps: `sqlx`, `serde_json`, `chrono`, `thiserror`, `helm-protocol`, `tokio`; dev: `tempfile`.
- [ ] **Step 4:** `cargo test -p helm-store` → PASS.
- [ ] **Step 5:** Commit `feat(store): SQLite append-only event log`.

### Task 4: helm-core — redaction, lifecycle FSM, event bus

**Files:**
- Create: `daemon/crates/helm-core/src/{redact.rs, fsm.rs, bus.rs}`
- Modify: `daemon/crates/helm-core/src/lib.rs`, `Cargo.toml`

**Interfaces:**
- Consumes: `helm_store::{Store, EventDraft}`
- Produces:
  - `redact::redact(value: &mut Value)` — recursively replaces, inside every JSON string, matches of `sk-ant-[A-Za-z0-9_\-]{8,}` and `(?i)bearer\s+[A-Za-z0-9._\-]{16,}` with `[REDACTED]`.
  - `fsm::can_transition(from: AgentState, to: AgentState) -> bool` — allowed: `Created→{Running,Failed,Killed}`, `Running→{AwaitingApproval,Paused,Completed,Failed,Killed}`, `AwaitingApproval→{Running,Failed,Killed}`, `Paused→{Running,Failed,Killed}`; terminal states → nothing.
  - `bus::EventBus` with `fn new(store: Store, capacity: usize) -> EventBus`, `async fn publish(&self, draft: EventDraft) -> Result<Event, StoreError>`, `fn subscribe(&self) -> broadcast::Receiver<Event>`, `fn store(&self) -> &Store`. `publish` redacts `payload`, then appends and broadcasts **while holding one `tokio::sync::Mutex`**, so broadcast order equals `seq` order. Send errors (no receivers) are ignored. Default capacity used by helmd: `1024`.

- [ ] **Step 1: Failing tests** (unit tests in each module):
  - `redacts_anthropic_keys_nested`: `json!({"a":["x sk-ant-api03-abcdefghijk y"]})` → `{"a":["x [REDACTED] y"]}`; non-matching strings unchanged.
  - `fsm_table`: assert every allowed pair true and e.g. `Completed→Running`, `Killed→Killed`, `Created→Paused` false.
  - `publish_persists_then_broadcasts_in_seq_order`: subscribe, spawn 10 concurrent publishes, received seqs strictly increasing and equal to stored seqs.
  - `publish_redacts_before_persist`: stored payload has no `sk-ant-`.
- [ ] **Step 2:** `cargo test -p helm-core` → FAIL.
- [ ] **Step 3:** Implement (deps: `regex`, `tokio`, `helm-store`, `helm-protocol`, `serde_json`).
- [ ] **Step 4:** `cargo test -p helm-core` → PASS.
- [ ] **Step 5:** Commit `feat(core): event bus with redaction and lifecycle FSM`.

### Task 5: helm-adapters — Adapter trait, fake adapter, `fs.read` tool, ADR-002

**Files:**
- Modify: `daemon/crates/helm-adapters/src/lib.rs`, `Cargo.toml`
- Create: `daemon/crates/helm-adapters/src/{fake.rs, tools/mod.rs, tools/fs_read.rs}`, `docs/adr/0002-adapter-trait.md`
- Modify: `docs/adr/README.md`

**Interfaces:**
- Produces:
  ```rust
  #[async_trait] pub trait EventSink: Send + Sync {
      async fn emit(&self, kind: EventKind, payload: Value, usage: Option<Usage>) -> anyhow::Result<()>;
  }
  pub struct RunContext { pub agent_id: String, pub prompt: String, pub model: Option<String>,
                          pub cwd: PathBuf, pub sink: Arc<dyn EventSink>, pub cancel: CancellationToken }
  #[async_trait] pub trait Adapter: Send + Sync {
      fn provider(&self) -> &'static str;
      fn default_model(&self) -> Option<&str>;
      async fn run(&self, ctx: RunContext) -> Result<(), AdapterError>;
  }
  #[derive(Debug, thiserror::Error)] pub enum AdapterError {
      Cancelled, Auth(String), Api { status: Option<u16>, message: String },
      Refusal { category: Option<String> }, Truncated, Protocol(String), Internal(anyhow::Error) }
  impl AdapterError { pub fn code(&self) -> &'static str }  // "cancelled","auth","api","refusal","truncated","protocol","internal"
  ```
  Contract: adapters emit `message.delta`, `reasoning.delta`, `tool_call.*`, `usage`, never `state` (the supervisor owns state). On `cancel` they return `Err(Cancelled)` within 1 s.
  - `fake::FakeAdapter { pub interval: Duration, pub ticks: Option<usize> }`, provider `"fake"`: emits `message.delta {"text":"tick N\n"}` every `interval`; returns `Ok(())` after `ticks` (or runs until cancelled if `None`).
  - `tools::fs_read::fs_read(root: &Path, input: &Value) -> Result<String, ToolError>`; input `{ "path": string }` with `deny_unknown_fields`; `pub const FS_READ_MAX_BYTES: u64 = 262_144`; `ToolError(String)` displays the message returned to the model. Canonicalize both root and target; reject if target doesn't `starts_with` canonical root; must be a regular file; size ≤ max; must be UTF-8.
  - `tools::FS_READ_API_NAME = "fs_read"`, `tools::FS_READ_TOOL_ID = "fs.read"`, `tools::fs_read_definition() -> Value` (the Anthropic tool JSON incl. `"eager_input_streaming": true` and a description saying when to call it: "Read a UTF-8 text file in the working directory. Call this whenever you need a file's contents; paths are relative to the working directory.").

- [ ] **Step 1: Failing tests:**
  - `fs_read_reads_relative_file`; `fs_read_rejects_parent_traversal` (`"../outside.txt"` → Err containing `outside the working directory`); `fs_read_rejects_absolute_outside`; `fs_read_rejects_symlink_escape` (`#[cfg(unix)]`, symlink inside root → file outside); `fs_read_rejects_large_file` (262_145 bytes → Err containing `too large`); `fs_read_rejects_binary` (invalid UTF-8 → Err containing `not UTF-8`); `fs_read_rejects_unknown_fields` (`{"path":"a","x":1}`).
  - `fake_emits_ticks_then_completes` (ticks=3, interval 10 ms, recording sink → 3 deltas, `Ok`); `fake_cancel_returns_cancelled_quickly` (ticks None; cancel after 30 ms; returns `Err(Cancelled)` in < 1 s).
- [ ] **Step 2:** `cargo test -p helm-adapters` → FAIL.
- [ ] **Step 3:** Implement (deps: `async-trait`, `tokio-util`, `thiserror`, `anyhow`, `serde`, `serde_json`, `tokio`, `helm-protocol`; dev: `tempfile`). Write ADR-002 (trait above, capability levels own-loop vs wrapped from PLAN §3.1.3, "adapters never emit `state`", tool id vs API name mapping); add row to ADR index.
- [ ] **Step 4:** `cargo test -p helm-adapters` → PASS.
- [ ] **Step 5:** Commit `feat(adapters): adapter trait, fake adapter, sandboxed fs.read tool`.

### Task 6: Anthropic own-loop adapter (streaming SSE + tool loop)

**Files:**
- Create: `daemon/crates/helm-adapters/src/{sse.rs, anthropic/mod.rs, anthropic/request.rs, anthropic/turn.rs}`
- Create: `daemon/crates/helm-adapters/tests/anthropic.rs`, `daemon/crates/helm-adapters/tests/fixtures/anthropic/{text_only.sse, tool_use.sse, after_tool.sse, refusal.sse, max_tokens_tool.sse, stream_error.sse}` (hand-written, synthetic — no real transcripts)

**Interfaces:**
- Consumes: Task 5 `Adapter`, `RunContext`, `EventSink`, `AdapterError`, `fs_read`, `fs_read_definition`.
- Produces:
  - `sse::SseParser::default()`, `fn push(&mut self, chunk: &[u8]) -> Vec<SseEvent>`, `SseEvent { event: Option<String>, data: String }` — handles chunk boundaries anywhere, `\r\n`, multi-line `data:` (joined with `\n`), `:` comment lines.
  - `anthropic::KeySource = Arc<dyn Fn() -> Option<String> + Send + Sync>` (read per run so `helm auth` takes effect without restart).
  - `anthropic::AnthropicConfig { base_url: String /* "https://api.anthropic.com" */, api_key: KeySource, model: String /* "claude-opus-5-5" */, max_tokens: u32 /* 64000 */, effort: String /* "high" */, max_turns: u32 /* 25 */, max_retries: u32 /* 2 */ }`; manual `Debug` that never prints the key.
  - `anthropic::AnthropicAdapter::new(cfg) -> Self`, provider `"anthropic"`.
  - `turn::TurnAccumulator::default()`, `fn apply(&mut self, ev: &SseEvent) -> Result<Vec<Emit>, AdapterError>`, `fn finish(self) -> Result<Turn, AdapterError>`; `Emit::{Message(String), Reasoning(String)}`; `Turn { content: Vec<Value>, stop_reason: String, stop_details: Option<Value>, in_tok: u64, out_tok: u64, cache_tok: u64 }`.

Behavior (decisions the implementer cannot infer):
- Request body (`request.rs`): `model`, `max_tokens`, `stream: true`, `system` (one short string: agent runs under Helm in a working directory; use `fs_read` for files), `thinking: {"type":"adaptive","display":"summarized"}`, `output_config: {"effort": cfg.effort}`, `fallbacks: "default"`, `tools: [fs_read_definition()]`, `messages`. Headers: `x-api-key`, `anthropic-version: 2026-10-21`, `anthropic-beta: server-side-fallback-2026-07-01`, `content-type: application/json`.
- Accumulation: `content_block_start` stores `content_block` verbatim at `index`. Deltas: `text_delta`→append `text` + `Emit::Message`; `thinking_delta`→append `thinking` + `Emit::Reasoning`; `signature_delta`→set `signature`; `input_json_delta`→buffer `partial_json`. At `content_block_stop` for a `tool_use`, strictly parse the buffer into `input` (empty buffer → `{}`); on parse failure keep the raw string for an `INVALID_JSON` error result. Unknown delta types: `tracing::warn!` and ignore. `message_start.message.usage` → input / cache tokens (`cache_tok = cache_read_input_tokens + cache_creation_input_tokens`); `message_delta` → `stop_reason`, `stop_details`, `usage.output_tokens`. SSE `error` event → `AdapterError::Api { status: None, message: error.message }`. `ping` ignored.
- HTTP: before the stream starts, 401/403 → `Auth`; 429, 500–599 (incl. 529) and connection errors → retry up to `max_retries` with backoff `500ms * 2^n` or `retry-after` seconds (cap 30 s); other non-2xx → `Api`. Missing key → `Auth("no Anthropic API key — run `helm auth anthropic` or set ANTHROPIC_API_KEY")` without any HTTP call.
- Every await on the network or a tool (including backoff sleeps) is in `tokio::select!` with `ctx.cancel.cancelled()` → `Err(Cancelled)`.
- After each turn emit one `usage` event (payload `{}`, `usage` set, `usd: 0.0`). Then by `stop_reason`: `end_turn`/`stop_sequence` → `Ok(())`; `tool_use` → run tools; `pause_turn` → resend with the assistant content appended, no new user message; `max_tokens` → `Err(Truncated)` (tools NOT run); `refusal` → `Err(Refusal { category: stop_details.category })` (tools NOT run); anything else → `Err(Protocol)`. More than `max_turns` turns → `Err(Protocol("max turns exceeded"))`.
- Tool round: append the assistant message with the **unmodified** `content` array. For each `tool_use` block in order: emit `tool_call.requested` (`ToolCallPayload`, tool `fs.read`, risk `low`); run `fs_read` in `spawn_blocking`; emit `tool_call.completed` (`ToolResultPayload`); build `tool_result` (`is_error: true` on failure, unknown tool name → error `"unknown tool: <name>"`). All results go in **one** user message.

- [ ] **Step 1: Failing unit tests** (in `sse.rs` / `turn.rs`):
  - `sse_handles_split_chunks_and_crlf`: feed `"event: a\r\nda"`, `"ta: {\"x\":1}\r\n\r\n"` → one event `{event:"a", data:"{\"x\":1}"}`.
  - `sse_joins_multiline_data_and_skips_comments`.
  - `turn_accumulates_text_thinking_signature_and_tool_input` over `tool_use.sse` → content has a `thinking` block with its `signature`, a `tool_use` block with `input == {"path":"README.md"}`, `stop_reason == "tool_use"`, emits include both Reasoning and Message deltas.
- [ ] **Step 2: Failing integration tests** (`tests/anthropic.rs`, wiremock serving fixture files with `content-type: text/event-stream`, recording sink, `tempdir` cwd containing `README.md`):
  - `anthropic_text_only_completes`: `Ok`, deltas concatenate to the fixture text, one `usage` event; request had headers `anthropic-version: 2026-10-21` and `x-api-key: test-key` and body `model == "claude-opus-5-5"`, `thinking.type == "adaptive"`, no `temperature`.
  - `anthropic_tool_round_trip`: first call `tool_use.sse`, second `after_tool.sse`; events in order `tool_call.requested` → `tool_call.completed(ok=true)` → … → `Ok`; second request body's last message is a single user message whose `tool_result.tool_use_id` matches, and the assistant message equals the first turn's content exactly (thinking `signature` preserved).
  - `anthropic_refusal_fails_without_running_tools`: `Err(Refusal{category: Some("cyber")})`, no `tool_call.*` events.
  - `anthropic_max_tokens_with_tool_use_fails`: `Err(Truncated)`, no `tool_call.*`.
  - `anthropic_stream_error_event_fails`: `Err(Api{..})`.
  - `anthropic_401_is_auth_error`; `anthropic_missing_key_makes_no_request` (wiremock `expect(0)`).
  - `anthropic_retries_429_then_succeeds`: 429 with `retry-after: 0`, then `text_only.sse` → `Ok`, exactly 2 requests.
  - `cancel_during_stream_returns_promptly`: response delayed 10 s; cancel after 100 ms → `Err(Cancelled)` in < 1 s.
- [ ] **Step 3:** `cargo test -p helm-adapters` → FAIL.
- [ ] **Step 4:** Implement (deps: `reqwest` 0.13 with `json` + rustls default TLS, and its byte-stream API (enable `stream` if the resolved version gates it); `futures-util`; dev: `wiremock`).
- [ ] **Step 5:** `cargo test -p helm-adapters` → PASS; `cargo clippy -p helm-adapters --all-targets -- -D warnings` clean.
- [ ] **Step 6:** Commit `feat(adapters): Anthropic streaming own-loop adapter with fs.read`.

### Task 7: Supervisor — dispatch, kill, terminal-state ownership

**Files:**
- Create: `daemon/crates/helm-core/src/supervisor.rs`, `daemon/crates/helm-core/tests/supervisor.rs`
- Modify: `daemon/crates/helm-core/src/lib.rs`, `Cargo.toml` (+ `helm-adapters`, `tokio-util`, `uuid`)

**Interfaces:**
- Consumes: `EventBus` (Task 4), `Adapter`/`RunContext`/`EventSink`/`AdapterError` (Task 5), `DispatchParams`/`DispatchResult`/`StatePayload`/`ErrorPayload` (Task 1).
- Produces:
  - `Supervisor::new(bus: Arc<EventBus>, adapters: Vec<Arc<dyn Adapter>>) -> Arc<Supervisor>`
  - `async fn dispatch(self: &Arc<Self>, p: DispatchParams) -> Result<DispatchResult, SupervisorError>`
  - `async fn kill(&self, agent_id: &str) -> Result<AgentState, SupervisorError>`
  - `async fn shutdown(&self)` — kills all non-terminal agents.
  - `fn state(&self, agent_id: &str) -> Option<AgentState>`
  - `SupervisorError::{UnknownProvider(String), AgentNotFound(String), AgentNotRunning(AgentState), InvalidCwd(String), Store(StoreError)}` with `fn rpc_code(&self) -> i32` mapping to Task 1 codes.

Behavior: ids are `ag_` / `tk_` + `uuid::Uuid::now_v7().simple()`. `cwd` must be an existing absolute directory, else `InvalidCwd`. `dispatch` emits `state: created` then `state: running`, then spawns the adapter task with a per-agent `BusSink` (fills agent/task/provider/model). One `std::sync::Mutex<HashMap<String, AgentEntry>>` holds `state`, `CancellationToken`, `JoinHandle`. **Terminal state is decided in exactly one function**, `finish(agent_id, AgentState, reason)`: under the lock, if the entry is already terminal, do nothing; otherwise set state, release the lock, publish the `state` event (and, for `Failed`, an `error` event with `ErrorPayload { message, code: Some(err.code()) }` first). Adapter result mapping: `Ok`→`Completed`; `Err(Cancelled)`→`Killed` (reason `"user"`); other `Err`→`Failed`. `kill`: unknown id → `AgentNotFound`; already terminal → `AgentNotRunning(state)`; else cancel, await join up to 5 s (then `abort()`), call `finish(Killed, "user")`, return `Killed`. Never hold the std mutex across an `.await`.

- [ ] **Step 1: Failing tests** (`FakeAdapter`, in-memory store):
  - `dispatch_runs_to_completion`: ticks=2 → persisted kinds `[state(created), state(running), message.delta, message.delta, state(completed)]`.
  - `kill_running_agent_persists_killed_once`: ticks None; kill → returns `Killed`; exactly one `state(killed)` in the store; second kill → `AgentNotRunning(Killed)`.
  - `kill_vs_complete_race_has_one_terminal_state`: loop 50×: ticks=1, interval 1 ms; kill immediately; store has exactly one terminal state event per agent.
  - `unknown_provider_rejected`; `relative_or_missing_cwd_rejected`; `kill_unknown_agent_is_not_found`.
  - `adapter_error_marks_failed_with_error_event`: a test adapter returning `Err(Auth("x"))` → `error` event with `code == "auth"`, then `state(failed)`.
- [ ] **Step 2:** `cargo test -p helm-core` → FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** `cargo test -p helm-core` → PASS (run the race test with `-- --test-threads=1` and default; both pass).
- [ ] **Step 5:** Commit `feat(core): supervisor with dispatch, kill and single terminal-state owner`.

### Task 8: helm-server — WS JSON-RPC with auth, Origin/Host checks, subscriptions, ADR-001

**Files:**
- Create: `daemon/crates/helm-server/src/{auth.rs, conn.rs, subscribe.rs}`, `daemon/crates/helm-server/tests/server.rs`, `docs/adr/0001-protocol-and-transport.md`
- Modify: `daemon/crates/helm-server/src/lib.rs`, `Cargo.toml`, `docs/adr/README.md`

**Interfaces:**
- Consumes: `Supervisor`, `EventBus`, Task 1 rpc types.
- Produces:
  - `pub struct AppState { pub supervisor: Arc<Supervisor>, pub bus: Arc<EventBus>, pub token: Arc<str>, pub port: u16, pub version: &'static str }`
  - `pub async fn bind(port: u16) -> io::Result<(tokio::net::TcpListener, SocketAddr)>` — always `127.0.0.1`, `0` = ephemeral.
  - `pub fn router(state: AppState) -> axum::Router` — single route `GET /rpc`.
  - `auth::check(headers: &HeaderMap, port: u16, token: &str) -> Result<(), StatusCode>` — `Host` must equal `127.0.0.1:<port>` or `localhost:<port>` else 403; `Origin` absent, or `http://127.0.0.1:<port>` / `http://localhost:<port>`, else 403; `Authorization: Bearer <token>` compared with `subtle::ConstantTimeEq`, else 401. Runs **before** the WebSocket upgrade.

Behavior: per connection, a bounded `mpsc` (1024) feeds a single writer task. Max message size 1 MiB. Non-JSON → `PARSE_ERROR` with `id: null`; valid JSON but not a request → `INVALID_REQUEST`. First method must be `session.hello` (else `HELLO_REQUIRED`); `protocol != 1` → `PROTOCOL_MISMATCH`. Bad params → `INVALID_PARAMS`. `SupervisorError` → its `rpc_code()`. `events.subscribe` (one per connection; a new one replaces the old): call `bus.subscribe()` **first**, then replay `store.events_after(agent, last_seq, 500)` page by page, then forward live events skipping `seq <= last_seq` and filtering by agent; on `RecvError::Lagged` re-replay from the store from `last_seq`. Events go out as `RpcNotification { method: "event", params: Event }`. The subscribe response is sent before the first notification.

ADR-001 records: transport/auth/Origin/Host rules above; why the token is a header (not query string); `events.subscribe` (not in PLAN §4 — added for replay + live tail); `session.hello` required first; error code table.

- [ ] **Step 1: Failing tests** (`tests/server.rs`; real server on ephemeral port; client via `tokio-tungstenite`; fake adapter):
  - `rejects_missing_or_wrong_token` (401), `rejects_foreign_origin` (`Origin: https://evil.example` → 403), `rejects_foreign_host` (`Host: evil.example:<port>` → 403), `accepts_localhost_origin`.
  - `requires_hello_first` (`task.dispatch` first → `-32005`); `rejects_protocol_mismatch` (`protocol: 2` → `-32004`); `parse_error_on_garbage` (`-32700`, `id: null`); `unknown_method` (`-32601`).
  - `dispatch_subscribe_kill_flow`: hello → dispatch fake (ticks None) → subscribe(agent) → ≥2 `message.delta` notifications → `agent.kill` result `{"state":"killed"}` → a `state(killed)` notification arrives.
  - `subscribe_replays_then_streams_without_gaps_or_dupes`: fake ticks=20 interval 5 ms; subscribe with `after_seq: 0` mid-run; received seqs for that agent are contiguous with the store's seqs, no duplicates, through `state(completed)`.
  - `lagged_subscriber_recovers_from_store`: bus capacity 4 (construct `EventBus::new(store, 4)` in the test), fast fake (200 ticks, 0 ms), slow reader; still receives all events exactly once.
- [ ] **Step 2:** `cargo test -p helm-server` → FAIL.
- [ ] **Step 3:** Implement (deps: `axum` ws, `subtle`, `tokio`, `futures-util`, `serde_json`, `tracing`; dev: `tokio-tungstenite`, `helm-adapters`). Write ADR-001; add index row.
- [ ] **Step 4:** `cargo test -p helm-server` → PASS.
- [ ] **Step 5:** Commit `feat(server): token-authenticated JSON-RPC over WebSocket with replayable subscriptions`.

### Task 9: helm-client + helmd wiring (discovery, keychain, shutdown)

**Files:**
- Create: `daemon/crates/helm-client/{Cargo.toml, src/lib.rs, src/discovery.rs, src/secrets.rs}`
- Modify: `daemon/bins/helmd/{Cargo.toml, src/main.rs}`

**Interfaces:**
- Produces (`helm-client`):
  - `discovery::helm_home() -> PathBuf` — `$HELM_HOME` or `~/.helm` (via `dirs::home_dir`).
  - `discovery::ensure_home(home: &Path) -> io::Result<()>` — create, chmod `0700` on Unix.
  - `discovery::write(home: &Path, info: &DaemonInfo) -> io::Result<()>` — write `daemon.json.tmp` with `0600` then rename.
  - `discovery::read(home: &Path) -> io::Result<Option<DaemonInfo>>`
  - `discovery::remove_if_owned(home: &Path, pid: u32) -> io::Result<()>`
  - `discovery::is_alive(info: &DaemonInfo) -> bool` — TCP connect to `127.0.0.1:port` within 500 ms.
  - `Client::connect(port: u16, token: &str) -> Result<Client>` (sends `session.hello`, `client: "helm-cli"`, `protocol: 1`); `Client::connect_discovered(home: &Path) -> Result<Client, ClientError>` where `ClientError::NotRunning` covers missing file or `!is_alive`.
  - `async fn request<P: Serialize, R: DeserializeOwned>(&self, method: &str, params: P) -> Result<R, ClientError>`; `ClientError::Rpc(RpcError)` for error responses.
  - `async fn next_event(&mut self) -> Option<Event>` (from `event` notifications).
  - Helpers: `dispatch(DispatchParams) -> DispatchResult`, `kill(&str) -> KillResult`, `subscribe(SubscribeParams)`.
  - `secrets::anthropic_key() -> Option<String>` — keyring entry service `"helm"`, user `"anthropic"`, else env `ANTHROPIC_API_KEY`; `secrets::set_anthropic_key(key: &str) -> Result<(), ClientError>` (used by Task 10).
- Produces (`helmd`): CLI `helmd [--port <u16, default 0>] [--enable-fake]`.

helmd startup order: `ensure_home` → if `discovery::read` is `Some` and `is_alive` → print `helmd already running on port {port} (pid {pid})` to stderr, exit code 1 → open `Store` at `home/helm.db` → `EventBus::new(store, 1024)` → adapters `[AnthropicAdapter(cfg with KeySource = secrets::anthropic_key)]` + `FakeAdapter{interval: 200ms, ticks: None}` only with `--enable-fake` → `bind(port)` → token = 32 bytes from `getrandom`, hex-encoded → `discovery::write` → serve with graceful shutdown on Ctrl-C / SIGTERM → `supervisor.shutdown()` → `remove_if_owned(home, pid)`. Log to stderr via `tracing` (`RUST_LOG`, default `info`); never log the token or key.

keyring 4.x: confirm the `Entry` API and platform-store feature names on docs.rs for the resolved version; required stores: macOS Keychain, Windows Credential Manager, Linux Secret Service. If the Linux store does not link for the static musl target in Task 11, switch Linux to the kernel keyutils store and record that in ADR-001's consequences.

- [ ] **Step 1: Failing tests:**
  - `helm-client` unit: `write_then_read_round_trips`; `discovery_file_is_0600_and_home_0700` (`#[cfg(unix)]`); `remove_if_owned_ignores_other_pid`; `is_alive_false_for_closed_port`.
  - `helmd/tests/e2e.rs` (spawn `env!("CARGO_BIN_EXE_helmd")` with `HELM_HOME=tempdir`): `writes_discovery_and_accepts_client` (wait ≤10 s for file; `connect_discovered` succeeds); `second_daemon_refuses` (exit code 1, stderr contains `already running`); `stale_discovery_is_replaced` (pre-write `daemon.json` with a closed port and pid 999999 → helmd starts and rewrites it with its own pid); `sigterm_removes_discovery` (`#[cfg(unix)]`, send SIGTERM via `kill` command, file gone, exit 0).
- [ ] **Step 2:** `cargo test -p helm-client -p helmd` → FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** `cargo test -p helm-client -p helmd` → PASS.
- [ ] **Step 5:** Commit `feat(helmd): discovery file, keychain-backed key, graceful shutdown`.

### Task 10: `helm` CLI — run, tail, kill, auth

**Files:**
- Modify: `daemon/bins/helm/{Cargo.toml, src/main.rs}`; create `daemon/bins/helm/src/format.rs`

**Interfaces:**
- Consumes: `helm_client::{Client, discovery, secrets}`.
- Produces commands (keep `start`, `stop`, `hook` as "not implemented yet"):
  - `helm run <prompt> [--provider anthropic] [--model <id>] [--cwd <dir, default .>] [--detach]` — canonicalizes `cwd`, dispatches, prints `agent <agent_id>` to stderr; `--detach` exits 0 there. Otherwise subscribes to that agent: `message.delta` text written raw to stdout; other events printed via `format_event` to stderr; exits on the agent's terminal state — `0` completed, `1` failed, `130` killed. Ctrl-C detaches with `detached — agent still running; stop it with: helm kill <id>` (does not kill).
  - `helm tail [agent] [--after-seq <n, default 0>] [--json]` — prints every event (`--json`: one `Event` JSON per line; else `format_event`). With `agent`, exits when that agent reaches a terminal state; without, runs until Ctrl-C.
  - `helm kill <agent>` — prints the resulting state; RPC errors print the message, exit 1.
  - `helm auth anthropic` — reads key from stdin without echo (`rpassword`), stores via `secrets::set_anthropic_key`, prints `stored in OS keychain`.
  - Daemon not running → stderr `helmd is not running — start it with: helmd`, exit 2.
  - `format::format_event(e: &Event) -> String` = `#{seq} {HH:MM:SS} {agent_id} {kind} {summary}` where summary is: delta text (newlines escaped, ≤80 chars), `tool(args.path)` for tool calls, `ok`/`error: <output>` for results, the state name, the error message, or `in=… out=…` for usage.

- [ ] **Step 1: Failing tests:** `format.rs` unit tests for one event of each kind (exact strings). Extend `helmd/tests/e2e.rs` with `cli_run_detach_then_kill`: start helmd `--enable-fake`; `helm run --provider fake --detach "hi"` exit 0 and stderr has `agent ag_`; `helm kill <id>` exit 0, stdout `killed`; `helm tail <id> --json` exits 0 and its last line parses as an `Event` with `kind == "state"` and `payload.state == "killed"`. `cli_reports_not_running` (no daemon → exit 2).
- [ ] **Step 2:** `cargo test -p helm -p helmd` → FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** `cargo test -p helm -p helmd` → PASS.
- [ ] **Step 5:** Commit `feat(cli): helm run, tail, kill and auth`.

### Task 11: M0 exit check + cross-compiled release binaries in CI

**Files:**
- Modify: `daemon/bins/helmd/tests/e2e.rs`, `.github/workflows/ci.yml`, `README.md`

- [ ] **Step 1: Exit test** `m0_exit_dispatch_watch_kill_persisted` in `e2e.rs`: start helmd `--enable-fake` → `Client::connect_discovered` → dispatch fake → subscribe → receive ≥2 `message.delta` → `kill` → receive `state(killed)` → SIGTERM helmd, wait for exit → open `home/helm.db` with `helm_store::Store::open` → `events_after(Some(agent), 0, 1000)` contains, in order, `created`, `running`, ≥2 deltas, `killed` (exactly one terminal). Run: `cargo test -p helmd m0_exit` → PASS.
- [ ] **Step 2: Release CI job** `helmd-binaries` (on push to `main` and tags `v*`), matrix:
  - `x86_64-unknown-linux-musl`, `aarch64-unknown-linux-musl` — `ubuntu-latest`, `cargo-zigbuild` (static).
  - `aarch64-apple-darwin`, `x86_64-apple-darwin` — `macos-latest`, `rustup target add`.
  - `x86_64-pc-windows-msvc` — `windows-latest`, `RUSTFLAGS=-C target-feature=+crt-static`.
  Each builds `cargo build --release --locked -p helmd -p helm --target <t>` in `daemon/` and uploads `helmd`/`helm` as artifact `helm-<target>`. Codesigning/notarization is out of M0 scope (needs certificates) — note in README.
- [ ] **Step 3:** Verify locally what can be: `cargo build --release -p helmd -p helm --target aarch64-apple-darwin` and `--target x86_64-apple-darwin` succeed. Linux/Windows legs are verified by the first CI run.
- [ ] **Step 4: Manual smoke (needs a real key; costs a few cents — ask the user first):** `helm auth anthropic`; `helmd &`; `helm run "Summarize README.md in one sentence"` in the repo root → streams text, shows a `fs.read` tool call, exits 0; `helm tail <id> --json | tail -1` shows `state completed`.
- [ ] **Step 5:** Update README status/quick start (`helmd`, `helm auth anthropic`, `helm run`, `helm tail`, `helm kill`). Commit `ci: cross-compiled helmd/helm binaries; docs: M0 quick start`.

---

## Out of scope for M0 (explicitly deferred)

Pause/resume/inject/fork, approvals, policy engine, MCP gateway, other providers, pricing → USD, worktrees, `helm start/stop/hook`, log file + rotation, codesigning, Kotlin/TS fixture round-trip tests (arrive with the plugin/web projects in M1/M6).
