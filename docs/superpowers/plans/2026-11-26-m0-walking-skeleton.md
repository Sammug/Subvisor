# M0 Walking Skeleton Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Dispatch a Claude Code agent from the `helm` CLI, watch its normalized events stream over the daemon's WebSocket, kill it, and find every event persisted in SQLite.

**Architecture:** `helmd` (axum) exposes JSON-RPC 2.0 over `ws://127.0.0.1:<port>/rpc`, authenticated by a bearer token published in `~/.helm/daemon.json`. A `Supervisor` runs one tokio task per agent through an `Adapter` trait; adapters emit events into an `EventBus` that appends to SQLite (assigning `seq`) and then broadcasts to subscribers. The first real adapter wraps the developer's own installed Claude Code CLI in headless stream-JSON mode, so it runs on their existing company Claude login — Helm never handles an API key.

**Tech Stack:** Rust 1.96 / edition 2024, tokio (process, signals), axum 0.8 (ws), sqlx 0.9 (sqlite), tokio-tungstenite 0.30, schemars 1.x, clap 4, nix (Unix process groups), quicktype 26 (Kotlin/TS codegen).

**Spec:** [PLAN.md](../../../PLAN.md) — §3.5 (CLI agents, managed path), §4 Protocol, §5 Phase 0, §6 Security, §7 Testing. Change vs PLAN.md §5: M0's adapter is Claude Code instead of the Anthropic Messages API, because users run on company Claude seats without API keys; the API adapter moves to Phase 2.

## Global Constraints

- Bind `127.0.0.1` only; reject any non-loopback bind (PLAN §6).
- Bearer token on every connection; strict `Origin` and `Host` checks (PLAN §6).
- Discovery file `~/.helm/daemon.json` with fields `port`, `token`, `pid`, `version`, mode `0600`; `~/.helm/` mode `0700` (PLAN §4, §6). `HELM_HOME` env var overrides `~/.helm` (needed for tests).
- Helm stores no provider credentials. Claude Code authenticates itself with the user's own login. Never log the token; redaction filter on the event pipeline (PLAN §6).
- Transcripts/prompts stay on the machine; no telemetry (PLAN §3.5, §6).
- Rust types in `helm-protocol` are the only source of truth; generated JSON Schema / Kotlin / TS are never hand-edited; CI fails on drift (PLAN §2, §4).
- Claude Code invocation (verified against `claude` 2.1.332; record in ADR-002): `claude -p --output-format stream-json --verbose --include-partial-messages --permission-prompts none --session-id <uuid> [--model <m>]`, prompt written to **stdin** (not argv), `current_dir = cwd`. **Never pass `--bare`** (it disables OAuth/keychain login and would require an API key). **Never pass `--dangerously-skip-permissions`, `--allow-dangerously-skip-permissions` or `--permission-mode bypassPermissions`.** With `--permission-prompts none` anything that would need approval is denied — this is M0's least-privilege default until Helm approvals exist (M4).
- Agents run in their own process group; kill = SIGINT to the group, 3 s grace, then SIGKILL to the group (Unix). Windows in M0: `Child::kill` only (Job Objects in Phase 2).
- USD in `usage` is `0.0` in M0. Claude Code's reported `total_cost_usd` is kept in the usage event payload as `reportedCostUsd` (it is notional on subscription seats).
- Workspace lints: `unsafe_code = "deny"`, clippy `-D warnings`, `cargo fmt` clean.

## Review Focus

1. **Kill racing completion / kill mid-run** — a kill while `claude` is streaming stops it within 4 s (grace + SIGKILL) and exactly one terminal `state` event is persisted per agent, whichever wins. Test: Task 7 `kill_vs_complete_race_has_one_terminal_state`, Task 6 `cancel_kills_process_group`.
2. **Orphaned grandchildren** — `claude` spawns its own subprocesses (shells, MCP servers); a kill must take the whole group, not just the direct child. Test: Task 6 `cancel_kills_process_group` (fake spawns a background `sleep`; its pid must be gone).
3. **Late or slow `tail` subscriber** — subscribing mid-run or lagging behind the broadcast buffer yields every event exactly once, in `seq` order, no gaps. Test: Task 8 `subscribe_replays_then_streams_without_gaps_or_dupes`, `lagged_subscriber_recovers_from_store`.
4. **`claude` missing, logged out, or dying** — binary not found, non-zero exit, exit without a `result` line, `result.is_error`, or garbage lines on stdout → agent ends `failed` with an `error` event that names the cause and includes the last 2 KiB of stderr; never hangs. Test: Task 6 `missing_binary_*`, `nonzero_exit_*`, `no_result_line_*`, `result_error_*`, `ignores_unknown_and_garbage_lines`.
5. **Stale `daemon.json` after a crash** — a dead port in the file makes the CLI report "not running" and a new `helmd` overwrite it; a live daemon makes a second `helmd` refuse to start. Test: Task 9 `stale_discovery_is_replaced`, `second_daemon_refuses`.

---

## File Structure

```
daemon/
├── Cargo.toml                                   # + new workspace deps; helm-client joins via crates/*
├── crates/
│   ├── helm-protocol/src/{lib.rs, rpc.rs, payloads.rs}
│   ├── helm-store/{migrations/0001_events.sql, src/lib.rs, tests/store.rs}
│   ├── helm-core/src/{lib.rs, redact.rs, fsm.rs, bus.rs, supervisor.rs}, tests/supervisor.rs
│   ├── helm-adapters/src/{lib.rs, fake.rs, claude_code/{mod.rs, locate.rs, mapper.rs, process.rs}}
│   │                 tests/{claude_code.rs, fixtures/claude_code/{fake-claude.sh, *.jsonl}}
│   ├── helm-server/src/{lib.rs, auth.rs, conn.rs, subscribe.rs}, tests/server.rs
│   └── helm-client/src/{lib.rs, discovery.rs}            # NEW crate
└── bins/
    ├── helmd/src/main.rs, tests/e2e.rs
    └── helm/src/{main.rs, format.rs}
protocol/
├── package.json, pnpm-lock.yaml, scripts/gen.sh # quicktype pinned
├── generated/kotlin/HelmProtocol.kt             # generated
└── generated/ts/helm-protocol.ts                # generated
docs/adr/{0001-protocol-and-transport.md, 0002-adapter-trait-and-claude-code.md}
.github/workflows/ci.yml
```

Dependency direction: `protocol ← store ← core → adapters`; `server → core`; `client → protocol`; `helmd → server, core, adapters, store, client`; `helm → client`. Adapters never depend on core.

---

### Task 1: Protocol — JSON-RPC envelope, method params, event payloads

**Files:**
- Create: `daemon/crates/helm-protocol/src/rpc.rs`, `daemon/crates/helm-protocol/src/payloads.rs`
- Modify: `daemon/crates/helm-protocol/src/lib.rs` (re-export modules; extend `EventKind`, `AgentState`, `schemas()`)
- Create: `protocol/fixtures/event.state.killed.json`, `protocol/fixtures/event.message.delta.json`, `protocol/fixtures/event.session.started.json`
- Test: `daemon/crates/helm-protocol/tests/protocol.rs`

**Interfaces:**
- Produces (all `Serialize + Deserialize + JsonSchema + Debug + Clone + PartialEq`, `#[serde(rename_all = "camelCase")]`):
  - `EventKind` gains `SessionStarted` serialized as `"session.started"`.
  - `AgentState::is_terminal(self) -> bool` (`Completed|Failed|Killed`).
  - `rpc::RequestId` — `#[serde(untagged)] enum { Num(i64), Str(String) }`
  - `rpc::RpcRequest { jsonrpc: String, id: RequestId, method: String, #[serde(default)] params: Value }`
  - `rpc::RpcResponse { jsonrpc: String, id: Option<RequestId>, result: Option<Value>, error: Option<RpcError> }` (skip `None` `result`/`error`; always emit `id`, `null` when unknown) + `RpcResponse::ok(id, Value)`, `RpcResponse::err(Option<RequestId>, RpcError)`
  - `rpc::RpcError { code: i32, message: String, data: Option<Value> }`
  - `rpc::RpcNotification { jsonrpc: String, method: String, params: Value }`
  - `rpc::codes`: `PARSE_ERROR=-32700, INVALID_REQUEST=-32600, METHOD_NOT_FOUND=-32601, INVALID_PARAMS=-32602, INTERNAL_ERROR=-32603, AGENT_NOT_FOUND=-32001, AGENT_NOT_RUNNING=-32002, UNKNOWN_PROVIDER=-32003, PROTOCOL_MISMATCH=-32004, HELLO_REQUIRED=-32005, INVALID_CWD=-32006`
  - `rpc::methods`: `SESSION_HELLO="session.hello", TASK_DISPATCH="task.dispatch", AGENT_KILL="agent.kill", EVENTS_SUBSCRIBE="events.subscribe", EVENT="event"`
  - `HelloParams { client: String, protocol: u32 }` → `HelloResult { daemon_version: String, protocol: u32 }`
  - `DispatchParams { prompt: String, #[serde(default = …)] provider: String /* default "claude-code" */, model: Option<String>, cwd: String }` → `DispatchResult { task_id: String, agent_id: String }`
  - `KillParams { agent_id: String }` → `KillResult { state: AgentState }`
  - `SubscribeParams { agent_id: Option<String>, #[serde(default)] after_seq: u64 }` → result is the empty object `{}`
  - `payloads::StatePayload { state: AgentState, reason: Option<String> }`
  - `payloads::TextDeltaPayload { text: String }` (for `message.delta` and `reasoning.delta`)
  - `payloads::SessionStartedPayload { session_id: String, model: Option<String>, cwd: String, tools: Vec<String>, cli_version: Option<String> }`
  - `payloads::ToolCallPayload { call_id: String, tool: String, args: Value, risk: Risk }`, `Risk` = `low|medium|high` (lowercase)
  - `payloads::ToolResultPayload { call_id: String, tool: String, ok: bool, output: String }` (output truncated to 2048 chars + `"…"`)
  - `payloads::ErrorPayload { message: String, code: Option<String> }`
- `schemas()` adds keys `rpc-request`, `rpc-response`, `rpc-notification`, `hello-params`, `hello-result`, `dispatch-params`, `dispatch-result`, `kill-params`, `kill-result`, `subscribe-params`, `state-payload`, `text-delta-payload`, `session-started-payload`, `tool-call-payload`, `tool-result-payload`, `error-payload`.

- [ ] **Step 1: Write failing tests** in `tests/protocol.rs`:
  - `dispatch_params_defaults_provider_to_claude_code`: `from_str(r#"{"prompt":"p","cwd":"/r"}"#)` → `provider == "claude-code"`, `model == None`.
  - `rpc_response_ok_omits_error`: `to_value(RpcResponse::ok(RequestId::Num(1), json!({})))` == `json!({"jsonrpc":"2.0","id":1,"result":{}})`.
  - `rpc_response_err_with_unknown_id_is_null`: `RpcResponse::err(None, …)` serializes `"id": null`.
  - `rpc_request_accepts_string_id`: parses `{"jsonrpc":"2.0","id":"a","method":"m"}` with `params == Value::Null`.
  - `terminal_states`: `Completed/Failed/Killed` terminal; `Created/Running/AwaitingApproval/Paused` not.
  - Fixtures: state payload `{"state":"killed","reason":"user"}`; delta `{"text":"Hel"}`; session.started `{"sessionId":"…uuid…","model":"claude-opus-5-5","cwd":"/repo","tools":["Read","Grep"],"cliVersion":"2.1.332"}`. The existing round-trip test must pass on them.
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
- Produces: `corepack pnpm --dir protocol gen` regenerates both files from `protocol/schemas/*.schema.json`. Kotlin package `dev.helm.protocol`, kotlinx.serialization framework; TS just-types.

- [ ] **Step 1:** `package.json` with `"private": true`, devDependency `quicktype` pinned to exactly `26.0.0`, `"packageManager": "pnpm@<current stable>"`, script `"gen": "bash scripts/gen.sh"`. pnpm is not installed globally — use `corepack pnpm`.
- [ ] **Step 2:** `gen.sh` runs quicktype twice: `--src-lang schema --lang kotlin --framework kotlinx --package dev.helm.protocol -o generated/kotlin/HelmProtocol.kt schemas/*.schema.json` and `--src-lang schema --lang typescript --just-types -o generated/ts/helm-protocol.ts schemas/*.schema.json`; prepends `// GENERATED — do not edit. Source: daemon/crates/helm-protocol`. Confirm flag names with `quicktype --help` for the pinned version.
- [ ] **Step 3:** `corepack pnpm --dir protocol install && corepack pnpm --dir protocol gen`. Expected: `grep -q "class Event" protocol/generated/kotlin/HelmProtocol.kt` and `grep -q "interface Event" protocol/generated/ts/helm-protocol.ts` succeed; running gen a second time leaves `git diff --exit-code protocol/generated` clean.
- [ ] **Step 4:** CI job `protocol-codegen`: checkout, `actions/setup-node` (Node 22+), `corepack enable`, `pnpm --dir protocol install --frozen-lockfile`, `pnpm --dir protocol gen`, `git diff --exit-code protocol/generated`. VS Code task `protocol: gen`. Document the flow in `protocol/README.md`: change Rust → `export-schema` → `gen`.
- [ ] **Step 5:** Commit `build(protocol): Kotlin and TS codegen via quicktype with CI drift check`.

### Task 3: helm-store — SQLite event log

**Files:**
- Create: `daemon/crates/helm-store/migrations/0001_events.sql`, `daemon/crates/helm-store/tests/store.rs`
- Modify: `daemon/crates/helm-store/src/lib.rs`, `daemon/crates/helm-store/Cargo.toml`

**Interfaces:**
- Consumes: `helm_protocol::{Event, EventKind, Usage, PROTOCOL_VERSION}`
- Produces:
  - `pub struct EventDraft { agent_id: String, task_id: Option<String>, provider: String, model: Option<String>, kind: EventKind, payload: Value, usage: Option<Usage> }` (all `pub`)
  - `#[derive(Clone)] pub struct Store` with `async fn open(path: &Path) -> Result<Store, StoreError>`, `async fn open_memory() -> Result<Store, StoreError>`, `async fn append(&self, draft: EventDraft) -> Result<Event, StoreError>`, `async fn events_after(&self, agent_id: Option<&str>, after_seq: u64, limit: u32) -> Result<Vec<Event>, StoreError>`
  - `pub enum StoreError` (thiserror; wraps sqlx / serde_json / migrate errors)

Schema: table `events(seq INTEGER PRIMARY KEY AUTOINCREMENT, ts TEXT NOT NULL, agent_id TEXT NOT NULL, task_id TEXT, provider TEXT NOT NULL, model TEXT, kind TEXT NOT NULL, payload TEXT NOT NULL, usage TEXT)` + index `events_agent_seq(agent_id, seq)`. `kind` stored as its serde string. `ts` = `Utc::now()` truncated to milliseconds. Use runtime `sqlx::query` (no compile-time macros → no `DATABASE_URL`); migrations via `sqlx::migrate!()`. `open()` creates the file, sets WAL, chmods the db file `0600` on Unix. `open_memory` uses a single-connection pool (in-memory DBs are per-connection).

- [ ] **Step 1: Failing tests** (`#[tokio::test]`): `append_assigns_increasing_seq` (seqs 1,2,3; `v == 1`); `events_after_filters_by_agent_and_seq` (agents A,B interleaved; `events_after(Some("A"), 1, 100)` → only A, seq > 1, ascending); `events_after_respects_limit`; `round_trips_payload_and_usage` (read-back equals returned event, incl. `usage` and `model: None`); `persists_across_reopen` (tempdir file); `db_file_is_0600` (`#[cfg(unix)]`).
- [ ] **Step 2:** `cargo test -p helm-store` → FAIL.
- [ ] **Step 3:** Implement. Deps: `sqlx`, `serde_json`, `chrono`, `thiserror`, `helm-protocol`, `tokio`; dev: `tempfile`.
- [ ] **Step 4:** `cargo test -p helm-store` → PASS.
- [ ] **Step 5:** Commit `feat(store): SQLite append-only event log`.

### Task 4: helm-core — redaction, lifecycle FSM, event bus

**Files:**
- Create: `daemon/crates/helm-core/src/{redact.rs, fsm.rs, bus.rs}`
- Modify: `daemon/crates/helm-core/src/lib.rs`, `Cargo.toml`

**Interfaces:**
- Consumes: `helm_store::{Store, EventDraft, StoreError}`
- Produces:
  - `redact::redact(value: &mut Value)` — recursively replaces, inside every JSON string, matches of `sk-ant-[A-Za-z0-9_\-]{8,}` and `(?i)bearer\s+[A-Za-z0-9._\-]{16,}` with `[REDACTED]`.
  - `fsm::can_transition(from: AgentState, to: AgentState) -> bool` — allowed: `Created→{Running,Failed,Killed}`, `Running→{AwaitingApproval,Paused,Completed,Failed,Killed}`, `AwaitingApproval→{Running,Failed,Killed}`, `Paused→{Running,Failed,Killed}`; terminal → nothing.
  - `bus::EventBus` with `fn new(store: Store, capacity: usize) -> EventBus`, `async fn publish(&self, draft: EventDraft) -> Result<Event, StoreError>`, `fn subscribe(&self) -> broadcast::Receiver<Event>`, `fn store(&self) -> &Store`. `publish` redacts `payload`, then appends and broadcasts **while holding one `tokio::sync::Mutex`**, so broadcast order equals `seq` order; send errors (no receivers) ignored. helmd uses capacity `1024`.

- [ ] **Step 1: Failing tests:** `redacts_anthropic_keys_nested` (`json!({"a":["x sk-ant-api03-abcdefghijk y"]})` → `{"a":["x [REDACTED] y"]}`, others unchanged); `fsm_table` (every allowed pair true; e.g. `Completed→Running`, `Killed→Killed`, `Created→Paused` false); `publish_persists_then_broadcasts_in_seq_order` (10 concurrent publishes → received seqs strictly increasing and equal to stored); `publish_redacts_before_persist`.
- [ ] **Step 2:** `cargo test -p helm-core` → FAIL.
- [ ] **Step 3:** Implement (deps: `regex`, `tokio`, `helm-store`, `helm-protocol`, `serde_json`).
- [ ] **Step 4:** `cargo test -p helm-core` → PASS.
- [ ] **Step 5:** Commit `feat(core): event bus with redaction and lifecycle FSM`.

### Task 5: helm-adapters — Adapter trait and fake adapter

**Files:**
- Modify: `daemon/crates/helm-adapters/src/lib.rs`, `Cargo.toml`
- Create: `daemon/crates/helm-adapters/src/fake.rs`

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
      async fn run(&self, ctx: RunContext) -> Result<(), AdapterError>;
  }
  #[derive(Debug, thiserror::Error)] pub enum AdapterError {
      Cancelled, Unavailable(String), Process { exit_code: Option<i32>, stderr_tail: String },
      Agent(String), Protocol(String), Internal(anyhow::Error) }
  impl AdapterError { pub fn code(&self) -> &'static str }
  // "cancelled","unavailable","process","agent","protocol","internal"
  ```
  Contract: adapters emit `session.started`, `message.delta`, `reasoning.delta`, `tool_call.*`, `usage`; never `state` (the supervisor owns state). On `cancel` they return `Err(Cancelled)` once the agent has stopped.
  - `fake::FakeAdapter { pub interval: Duration, pub ticks: Option<usize> }`, provider `"fake"`: emits `message.delta {"text":"tick N\n"}` every `interval`; returns `Ok(())` after `ticks` (runs until cancelled if `None`).

- [ ] **Step 1: Failing tests:** `fake_emits_ticks_then_completes` (ticks=3, 10 ms, recording sink → 3 deltas, `Ok`); `fake_cancel_returns_cancelled_quickly` (ticks None; cancel after 30 ms → `Err(Cancelled)` in < 1 s).
- [ ] **Step 2:** `cargo test -p helm-adapters` → FAIL.
- [ ] **Step 3:** Implement (deps: `async-trait`, `tokio-util`, `thiserror`, `anyhow`, `serde_json`, `tokio`, `helm-protocol`).
- [ ] **Step 4:** `cargo test -p helm-adapters` → PASS.
- [ ] **Step 5:** Commit `feat(adapters): adapter trait and fake adapter`.

### Task 6: Claude Code adapter (managed headless subprocess) + ADR-002

**Files:**
- Create: `daemon/crates/helm-adapters/src/claude_code/{mod.rs, locate.rs, mapper.rs, process.rs}`
- Create: `daemon/crates/helm-adapters/tests/claude_code.rs`, `daemon/crates/helm-adapters/tests/fixtures/claude_code/{fake-claude.sh, text_only.jsonl, tool_use.jsonl, result_error.jsonl, no_result.jsonl, garbage.jsonl}`
- Create: `docs/adr/0002-adapter-trait-and-claude-code.md`; modify `docs/adr/README.md`

**Interfaces:**
- Consumes: Task 5 `Adapter`, `RunContext`, `EventSink`, `AdapterError`; Task 1 payload types.
- Produces:
  - `locate::find_claude(override_path: Option<&Path>) -> Option<PathBuf>` — order: override; env `HELM_CLAUDE_BIN`; each `PATH` entry; then `/opt/homebrew/bin/claude`, `/usr/local/bin/claude`, `~/.local/bin/claude`, `~/.claude/local/claude`. Must be an executable file.
  - `locate::claude_version(bin: &Path) -> Option<String>` — runs `<bin> --version` (5 s timeout), returns the first whitespace token (e.g. `"2.1.332"`).
  - `ClaudeCodeConfig { pub binary: Option<PathBuf>, pub kill_grace: Duration /* 3 s */ }`; `ClaudeCodeAdapter::new(cfg) -> Self`, provider `"claude-code"`.
  - `mapper::Mapper::new(cwd: String, cli_version: Option<String>)`, `fn map_line(&mut self, line: &str) -> Vec<Mapped>`, `fn outcome(&self) -> Option<Result<(), String>>` (set once a `result` line is seen); `Mapped = (EventKind, Value, Option<Usage>)`.
  - `mapper::risk_for(tool: &str) -> Risk` — `Read|Glob|Grep|LS|TodoWrite` → `low`; `Edit|MultiEdit|Write|NotebookEdit|Bash|PowerShell` → `high`; anything else (incl. `mcp__*`, `WebFetch`, `Task`) → `medium`.

Stream mapping (one JSON object per stdout line; verify field names against a real run in Step 1):
| Input line | Output |
|---|---|
| `{"type":"system","subtype":"init",…}` | `session.started` (`session_id`, `model`, `cwd`, `tools` names, `cli_version`) |
| `{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":…}}}` | `message.delta {text}` |
| same with `"thinking_delta"` → `thinking` | `reasoning.delta {text}` |
| `{"type":"assistant","message":{"content":[…]}}` | for each `tool_use` block: `tool_call.requested {callId: id, tool: name, args: input, risk}`; text blocks are **ignored** (already streamed as deltas) |
| `{"type":"user","message":{"content":[{"type":"tool_result",…}]}}` | `tool_call.completed {callId: tool_use_id, tool: <looked up from the requested map>, ok: !is_error, output}` — `content` may be a string or an array of `{type:"text",text}`; join texts |
| `{"type":"result",…}` | `usage` event: `inTok=input_tokens`, `outTok=output_tokens`, `cacheTok=cache_read_input_tokens+cache_creation_input_tokens`, `usd: 0.0`, payload `{"reportedCostUsd": total_cost_usd, "numTurns": num_turns, "durationMs": duration_ms}`; outcome `Ok` if `is_error == false` and `subtype == "success"`, else `Err(result text or subtype)` |
| anything else, unknown `type`, or non-JSON | `tracing::debug!`, ignored |

Process behavior (`process.rs`):
- Binary not found → `Err(Unavailable("Claude Code (claude) not found on PATH — install it and sign in, or set HELM_CLAUDE_BIN"))`.
- Spawn with `tokio::process::Command`: args from Global Constraints (`--session-id` = new UUID v4 string; `--model` only if `ctx.model` is set), `current_dir(cwd)`, stdin/stdout/stderr piped, `kill_on_drop(true)`, Unix: `process_group(0)`. Write the prompt to stdin, then close it.
- Read stdout with `BufReader::lines()`; keep the last 2 KiB of stderr in a ring buffer (separate task).
- Every await sits in `tokio::select!` with `ctx.cancel.cancelled()`. On cancel: Unix `nix::sys::signal::killpg(pgid, SIGINT)`, wait up to `kill_grace`, then `killpg(pgid, SIGKILL)`; Windows `child.kill()`. Then return `Err(Cancelled)`.
- On EOF: wait for exit. If the mapper has an outcome → `Ok(())` or `Err(Agent(msg))`. If no `result` line → `Err(Process { exit_code, stderr_tail })` (covers logged-out / crashed `claude`).

Fake binary (`fake-claude.sh`, `#!/bin/sh`): appends its argv (one per line) to `$FAKE_CLAUDE_ARGS_OUT` if set, copies stdin to `$FAKE_CLAUDE_STDIN_OUT` if set; if `$FAKE_CLAUDE_SPAWN_CHILD` is set, starts `sleep 300 &` and writes that pid to `$FAKE_CLAUDE_CHILD_PID_OUT`; then prints each line of `$FAKE_CLAUDE_FIXTURE` with `sleep ${FAKE_CLAUDE_DELAY:-0}` between lines; if `$FAKE_CLAUDE_HANG` is set, `sleep 300` at the end; prints `$FAKE_CLAUDE_STDERR` to stderr; exits `${FAKE_CLAUDE_EXIT:-0}`. All fixtures are hand-written and synthetic.

- [ ] **Step 1: Confirm the real interface (needs the user's OK — it uses a small amount of their Claude usage).** In a temp dir run `echo "Reply with the word hi" | claude -p --output-format stream-json --verbose --include-partial-messages --permission-prompts none > /tmp/…/sample.jsonl`. Check the line types and field names used in the mapping table above; fix the table/fixtures if they differ. Do **not** commit the sample (it contains local paths and the session id); write synthetic fixtures with the same shape.
- [ ] **Step 2: Failing unit tests** (`mapper.rs`): `maps_init_to_session_started`; `maps_text_and_thinking_deltas`; `maps_tool_use_and_result_with_lookup` (tool name on `completed` comes from the matching `requested`; array-form `content` joined); `ignores_assistant_text_blocks`; `maps_result_success_to_usage_and_ok`; `maps_result_error_to_err`; `ignores_unknown_and_garbage_lines`; `risk_table` (`Read`→low, `Bash`→high, `mcp__x__y`→medium).
- [ ] **Step 3: Failing integration tests** (`tests/claude_code.rs`, `#![cfg(unix)]`, recording sink, `binary: Some(fake-claude.sh)`):
  - `runs_text_only_to_completion`: events `session.started`, ≥1 `message.delta`, `usage`; `Ok`.
  - `passes_expected_flags_and_prompt_on_stdin`: args contain `-p`, `--output-format`, `stream-json`, `--verbose`, `--include-partial-messages`, `--permission-prompts`, `none`, `--session-id`; args do **not** contain `--bare`, `--dangerously-skip-permissions`, `bypassPermissions`, or the prompt text; captured stdin == prompt.
  - `model_flag_only_when_set`.
  - `tool_use_round_trip`: `tool_call.requested` (risk `low` for `Read`) then `tool_call.completed(ok=true)`.
  - `missing_binary_is_unavailable`: `binary: Some("/nonexistent")` → `Err(Unavailable)`.
  - `nonzero_exit_without_result_is_process_error`: fixture `no_result.jsonl`, `FAKE_CLAUDE_EXIT=1`, `FAKE_CLAUDE_STDERR="Not logged in"` → `Err(Process{exit_code: Some(1), stderr_tail contains "Not logged in"})`.
  - `result_error_is_agent_error`.
  - `cancel_kills_process_group`: `FAKE_CLAUDE_HANG=1`, `FAKE_CLAUDE_SPAWN_CHILD=1`; cancel after 200 ms → `Err(Cancelled)` within `kill_grace + 1 s`; afterwards `kill -0 <child pid>` fails (grandchild gone).
- [ ] **Step 4:** `cargo test -p helm-adapters` → FAIL.
- [ ] **Step 5:** Implement (deps: `tokio` with `process`, `uuid` v4, `nix` with `signal` feature (Unix-only target dep), `dirs`, `tracing`; dev: `tempfile`). Write ADR-002: the trait, own-loop vs wrapped capability levels (PLAN §3.1.3), "adapters never emit `state`", the exact Claude Code flags and why (`--bare` breaks company login; no bypass flags; `--permission-prompts none` until approvals), the tested CLI version `2.1.332`, the mapping table, and that hook-based approvals arrive in M4.
- [ ] **Step 6:** `cargo test -p helm-adapters` → PASS; `cargo clippy -p helm-adapters --all-targets -- -D warnings` clean.
- [ ] **Step 7:** Commit `feat(adapters): Claude Code headless adapter with process-group kill`.

### Task 7: Supervisor — dispatch, kill, terminal-state ownership

**Files:**
- Create: `daemon/crates/helm-core/src/supervisor.rs`, `daemon/crates/helm-core/tests/supervisor.rs`
- Modify: `daemon/crates/helm-core/src/lib.rs`, `Cargo.toml` (+ `helm-adapters`, `tokio-util`, `uuid`)

**Interfaces:**
- Consumes: `EventBus` (Task 4), `Adapter`/`RunContext`/`EventSink`/`AdapterError` (Task 5), Task 1 params/payloads.
- Produces:
  - `Supervisor::new(bus: Arc<EventBus>, adapters: Vec<Arc<dyn Adapter>>) -> Arc<Supervisor>`
  - `async fn dispatch(self: &Arc<Self>, p: DispatchParams) -> Result<DispatchResult, SupervisorError>`
  - `async fn kill(&self, agent_id: &str) -> Result<AgentState, SupervisorError>`
  - `async fn shutdown(&self)` — kills all non-terminal agents concurrently.
  - `fn state(&self, agent_id: &str) -> Option<AgentState>`
  - `SupervisorError::{UnknownProvider(String), AgentNotFound(String), AgentNotRunning(AgentState), InvalidCwd(String), Store(StoreError)}` with `fn rpc_code(&self) -> i32` mapping to Task 1 codes.

Behavior: ids are `ag_` / `tk_` + `Uuid::now_v7().simple()`. `cwd` must be an existing absolute directory, else `InvalidCwd`. `dispatch` emits `state: created` then `state: running`, then spawns the adapter task with a per-agent `BusSink` (fills agent/task/provider/model). A `std::sync::Mutex<HashMap<String, AgentEntry>>` holds `state`, `CancellationToken`, `JoinHandle`. **Terminal state is decided in exactly one function** `finish(agent_id, AgentState, reason, Option<&AdapterError>)`: under the lock, if already terminal → return; else set state, drop the lock, publish (for `Failed`, first an `error` event `ErrorPayload { message: err.to_string() (+ "\n" + stderr_tail for Process), code: Some(err.code()) }`) and then the `state` event. Mapping: `Ok`→`Completed`; `Err(Cancelled)`→`Killed` (reason `"user"`); other → `Failed`. `kill`: unknown → `AgentNotFound`; terminal → `AgentNotRunning(state)`; else cancel, await join up to 10 s (then `abort()`), `finish(Killed, "user")`, return `Killed`. Never hold the std mutex across `.await`.

- [ ] **Step 1: Failing tests** (`FakeAdapter`, in-memory store): `dispatch_runs_to_completion` (ticks=2 → kinds `[state(created), state(running), message.delta, message.delta, state(completed)]`); `kill_running_agent_persists_killed_once` (second kill → `AgentNotRunning(Killed)`); `kill_vs_complete_race_has_one_terminal_state` (50×: ticks=1, 1 ms, kill immediately → exactly one terminal state per agent); `unknown_provider_rejected`; `relative_or_missing_cwd_rejected`; `kill_unknown_agent_is_not_found`; `adapter_error_marks_failed_with_error_event` (test adapter returns `Err(Unavailable("x"))` → `error` event `code == "unavailable"`, then `state(failed)`).
- [ ] **Step 2:** `cargo test -p helm-core` → FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** `cargo test -p helm-core` → PASS.
- [ ] **Step 5:** Commit `feat(core): supervisor with dispatch, kill and single terminal-state owner`.

### Task 8: helm-server — WS JSON-RPC with auth, Origin/Host checks, subscriptions, ADR-001

**Files:**
- Create: `daemon/crates/helm-server/src/{auth.rs, conn.rs, subscribe.rs}`, `daemon/crates/helm-server/tests/server.rs`, `docs/adr/0001-protocol-and-transport.md`
- Modify: `daemon/crates/helm-server/src/lib.rs`, `Cargo.toml`, `docs/adr/README.md`

**Interfaces:**
- Consumes: `Supervisor`, `EventBus`, Task 1 rpc types.
- Produces:
  - `pub struct AppState { pub supervisor: Arc<Supervisor>, pub bus: Arc<EventBus>, pub token: Arc<str>, pub port: u16, pub version: &'static str }` (`Clone`)
  - `pub async fn bind(port: u16) -> io::Result<(tokio::net::TcpListener, SocketAddr)>` — always `127.0.0.1`; `0` = ephemeral.
  - `pub fn router(state: AppState) -> axum::Router` — single route `GET /rpc`.
  - `auth::check(headers: &HeaderMap, port: u16, token: &str) -> Result<(), StatusCode>` — `Host` must equal `127.0.0.1:<port>` or `localhost:<port>` (else 403); `Origin` absent or `http://127.0.0.1:<port>` / `http://localhost:<port>` (else 403); `Authorization: Bearer <token>` compared with `subtle::ConstantTimeEq` (else 401). Runs **before** the WebSocket upgrade.

Behavior: per connection a bounded `mpsc` (1024) feeds one writer task; max message 1 MiB. Non-JSON → `PARSE_ERROR` (`id: null`); JSON that isn't a request → `INVALID_REQUEST`. First method must be `session.hello` (else `HELLO_REQUIRED`); `protocol != 1` → `PROTOCOL_MISMATCH`. Bad params → `INVALID_PARAMS`. `SupervisorError` → `rpc_code()`. `events.subscribe` (one per connection; a new one replaces the old): `bus.subscribe()` **first**, then replay `store.events_after(agent, last_seq, 500)` page by page, then forward live events skipping `seq <= last_seq` and filtering by agent; on `RecvError::Lagged` re-replay from the store from `last_seq`. Events go out as `RpcNotification { method: "event", params: Event }`; the subscribe response is sent before the first notification.

ADR-001 records: transport, auth/Origin/Host rules, token in a header (not query string), `session.hello` first, `events.subscribe` (added beyond PLAN §4 for replay + live tail), error-code table.

- [ ] **Step 1: Failing tests** (real server on an ephemeral port; client via `tokio-tungstenite`; `FakeAdapter`): `rejects_missing_or_wrong_token` (401); `rejects_foreign_origin` (`Origin: https://evil.example` → 403); `rejects_foreign_host` (`Host: evil.example:<port>` → 403); `accepts_localhost_origin`; `requires_hello_first` (−32005); `rejects_protocol_mismatch` (−32004); `parse_error_on_garbage` (−32700, `id: null`); `unknown_method` (−32601); `dispatch_subscribe_kill_flow` (hello → dispatch fake ticks None → subscribe(agent) → ≥2 `message.delta` → `agent.kill` result `{"state":"killed"}` → `state(killed)` notification); `subscribe_replays_then_streams_without_gaps_or_dupes` (ticks=20, 5 ms, subscribe mid-run with `after_seq: 0` → seqs match the store's, no dupes, through `state(completed)`); `lagged_subscriber_recovers_from_store` (`EventBus::new(store, 4)`, 200 ticks at 0 ms, slow reader → all events exactly once).
- [ ] **Step 2:** `cargo test -p helm-server` → FAIL.
- [ ] **Step 3:** Implement (deps: `axum` ws, `subtle`, `tokio`, `futures-util`, `serde_json`, `tracing`; dev: `tokio-tungstenite`, `helm-adapters`). Write ADR-001; add index row.
- [ ] **Step 4:** `cargo test -p helm-server` → PASS.
- [ ] **Step 5:** Commit `feat(server): token-authenticated JSON-RPC over WebSocket with replayable subscriptions`.

### Task 9: helm-client + helmd wiring (discovery, shutdown)

**Files:**
- Create: `daemon/crates/helm-client/{Cargo.toml, src/lib.rs, src/discovery.rs}`
- Modify: `daemon/bins/helmd/{Cargo.toml, src/main.rs}`; create `daemon/bins/helmd/tests/e2e.rs`

**Interfaces:**
- Produces (`helm-client`):
  - `discovery::helm_home() -> PathBuf` (`$HELM_HOME` or `~/.helm`); `discovery::ensure_home(&Path) -> io::Result<()>` (create, `0700` on Unix); `discovery::write(&Path, &DaemonInfo) -> io::Result<()>` (`daemon.json.tmp` created `0600`, then rename); `discovery::read(&Path) -> io::Result<Option<DaemonInfo>>`; `discovery::remove_if_owned(&Path, pid: u32) -> io::Result<()>`; `discovery::is_alive(&DaemonInfo) -> bool` (TCP connect to `127.0.0.1:port` within 500 ms).
  - `Client::connect(port: u16, token: &str) -> Result<Client, ClientError>` (sends `session.hello` with `client: "helm-cli"`, `protocol: 1`); `Client::connect_discovered(home: &Path) -> Result<Client, ClientError>`; `ClientError::{NotRunning, Rpc(RpcError), Transport(String), Protocol(String)}`.
  - `async fn request<P: Serialize, R: DeserializeOwned>(&self, method: &str, params: P) -> Result<R, ClientError>`; `async fn next_event(&mut self) -> Option<Event>`; helpers `dispatch(DispatchParams) -> DispatchResult`, `kill(&str) -> KillResult`, `subscribe(SubscribeParams) -> ()`.
- Produces (`helmd`): CLI `helmd [--port <u16, default 0>] [--enable-fake] [--claude-bin <path>]`.

helmd startup: `ensure_home` → if `discovery::read` is `Some` and `is_alive` → stderr `helmd already running on port {port} (pid {pid})`, exit 1 → `Store::open(home/helm.db)` → `EventBus::new(store, 1024)` → log Claude Code status (`claude-code: <version> at <path>` or `claude-code: not installed`) → adapters `[ClaudeCodeAdapter]` + `FakeAdapter{interval: 200 ms, ticks: None}` only with `--enable-fake` → `bind(port)` → token = 32 bytes from `getrandom`, hex → `discovery::write` → serve with graceful shutdown on Ctrl-C / SIGTERM → `supervisor.shutdown()` → `remove_if_owned(home, pid)` → exit 0. Logs to stderr via `tracing` (`RUST_LOG`, default `info`); never log the token.

- [ ] **Step 1: Failing tests:** `helm-client` unit: `write_then_read_round_trips`; `discovery_file_is_0600_and_home_0700` (`#[cfg(unix)]`); `remove_if_owned_ignores_other_pid`; `is_alive_false_for_closed_port`. `helmd/tests/e2e.rs` (spawn `env!("CARGO_BIN_EXE_helmd")`, `HELM_HOME=tempdir`): `writes_discovery_and_accepts_client` (file appears ≤ 10 s; `connect_discovered` ok); `second_daemon_refuses` (exit 1, stderr contains `already running`); `stale_discovery_is_replaced` (pre-written file with a closed port and pid 999999 → helmd starts and rewrites it with its own pid); `sigterm_removes_discovery` (`#[cfg(unix)]`, file gone, exit 0).
- [ ] **Step 2:** `cargo test -p helm-client -p helmd` → FAIL.
- [ ] **Step 3:** Implement (deps: `tokio-tungstenite`, `dirs`, `getrandom`, `hex`).
- [ ] **Step 4:** `cargo test -p helm-client -p helmd` → PASS.
- [ ] **Step 5:** Commit `feat(helmd): discovery file, adapter wiring, graceful shutdown`.

### Task 10: `helm` CLI — run, tail, kill

**Files:**
- Modify: `daemon/bins/helm/{Cargo.toml, src/main.rs}`; create `daemon/bins/helm/src/format.rs`; extend `daemon/bins/helmd/tests/e2e.rs`

**Interfaces:**
- Consumes: `helm_client::{Client, ClientError, discovery}`.
- Produces (keep `start`, `stop`, `hook` as "not implemented yet"):
  - `helm run <prompt> [--provider <p, default claude-code>] [--model <id>] [--cwd <dir, default .>] [--detach]` — canonicalizes `cwd`, dispatches, prints `agent <agent_id>` to stderr; `--detach` exits 0. Otherwise subscribes to that agent: `message.delta` text raw to stdout; other events via `format_event` to stderr; exits on the terminal state — `0` completed, `1` failed, `130` killed. Ctrl-C detaches and prints `detached — agent still running; stop it with: helm kill <id>` (does not kill).
  - `helm tail [agent] [--after-seq <n, default 0>] [--json]` — prints every event (`--json`: one `Event` per line; else `format_event`). With `agent`, exits when it reaches a terminal state; without, runs until Ctrl-C.
  - `helm kill <agent>` — prints the resulting state name; RPC errors print the message, exit 1.
  - Daemon not running → stderr `helmd is not running — start it with: helmd`, exit 2.
  - `format::format_event(e: &Event) -> String` = `#{seq} {HH:MM:SS} {agent_id} {kind} {summary}`; summary: delta text (newlines as `\n`, ≤ 80 chars), `{tool} {args.file_path|args.path|args.command, ≤ 60 chars}` for requested, `ok` / `error: {output ≤ 60}` for completed, state name (+ ` ({reason})`), error message, `in={} out={}` for usage, `{model} {session_id}` for session.started.

- [ ] **Step 1: Failing tests:** `format.rs` unit test per kind (exact strings). E2E: `cli_run_detach_then_kill` (helmd `--enable-fake`; `helm run --provider fake --detach "hi"` exit 0, stderr has `agent ag_`; `helm kill <id>` exit 0, stdout `killed`; `helm tail <id> --json` exits 0 and its last line parses as an `Event` with `kind == "state"`, `payload.state == "killed"`); `cli_reports_not_running` (exit 2).
- [ ] **Step 2:** `cargo test -p helm -p helmd` → FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** `cargo test -p helm -p helmd` → PASS.
- [ ] **Step 5:** Commit `feat(cli): helm run, tail and kill`.

### Task 11: M0 exit check + cross-compiled release binaries in CI

**Files:**
- Modify: `daemon/bins/helmd/tests/e2e.rs`, `.github/workflows/ci.yml`, `README.md`

- [ ] **Step 1: Exit test** `m0_exit_dispatch_watch_kill_persisted` (`#[cfg(unix)]`): start helmd with `--claude-bin <fake-claude.sh>` and env `FAKE_CLAUDE_FIXTURE=text_only.jsonl`, `FAKE_CLAUDE_DELAY=0.2`, `FAKE_CLAUDE_HANG=1` → `Client::connect_discovered` → dispatch `claude-code` → subscribe → receive `session.started` and ≥1 `message.delta` → `kill` → receive `state(killed)` → SIGTERM helmd, wait for exit → `Store::open(home/helm.db)` → `events_after(Some(agent), 0, 1000)` contains, in order, `created`, `running`, `session.started`, ≥1 delta, `killed` (exactly one terminal). Run `cargo test -p helmd m0_exit` → PASS.
- [ ] **Step 2: Release CI job** `helm-binaries` (on push to `main` and tags `v*`), matrix: `x86_64-unknown-linux-musl`, `aarch64-unknown-linux-musl` (`ubuntu-latest`, `cargo-zigbuild`, static); `aarch64-apple-darwin`, `x86_64-apple-darwin` (`macos-latest`, `rustup target add`); `x86_64-pc-windows-msvc` (`windows-latest`, `RUSTFLAGS=-C target-feature=+crt-static`). Each: `cargo build --release --locked -p helmd -p helm --target <t>` in `daemon/`, upload artifact `helm-<target>`. Codesigning/notarization is out of M0 scope — note in README.
- [ ] **Step 3:** Verify locally: `cargo build --release -p helmd -p helm --target aarch64-apple-darwin` and `--target x86_64-apple-darwin` succeed. Linux/Windows legs are verified by the first CI run.
- [ ] **Step 4: Manual smoke (uses the user's Claude Code login — ask first):** `helmd &`; in the repo root `helm run "Summarize README.md in one sentence"` → streams text, shows a `Read` tool call, exits 0; `helm tail <id> --json | tail -1` shows `state completed`. Then `helm run "Count to 1000 slowly"` and `helm kill <id>` from another terminal → `killed`, and `pgrep -f "claude -p"` finds nothing.
- [ ] **Step 5:** README: status, colleague setup (install binaries, be signed in to `claude`, run `helmd`, then `helm run/tail/kill`), note that no API key is needed. Commit `ci: cross-compiled helmd/helm binaries; docs: M0 quick start`.

---

## Out of scope for M0 (explicitly deferred)

Anthropic Messages API adapter and keychain-stored keys (Phase 2), hook-based approvals and adopting externally started Claude Code sessions (M4), pause/resume/inject/fork, policy engine, MCP gateway, pricing → USD, worktrees, `helm start/stop/hook`, log file + rotation, Windows Job Objects, codesigning, Kotlin/TS fixture round-trip tests (arrive with the plugin/web projects in M1/M6).
