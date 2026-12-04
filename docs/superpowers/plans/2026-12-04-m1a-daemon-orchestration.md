# M1a — Daemon: conversations, approvals, terminal sessions, worktrees — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Make `helmd` able to:
- run Helm-run Claude Code agents as conversations;
- route every permission request (from Helm-run agents and from the developer's own terminal sessions) through one approval broker;
- observe and steer terminal sessions via a Claude Code hooks plugin;
- isolate agents in git worktrees.

Everything is exposed over JSON-RPC for the Android Studio plugin (plan M1b).

**Architecture:**
- **One hook path.** A Claude Code plugin (`hooks.json`) calls `helm hook <Event>`. That command forwards the payload over the existing authenticated WebSocket as `hook.report`, and fails open on any error.
- **Hooks reach Helm-run agents too.** They get the same plugin per launch via `--plugin-dir`, with `HELM_AGENT_ID` set. Terminal sessions get it from a one-time `helm hooks install`.
- **The supervisor owns everything.** It holds the agent registry for both origins, the approval broker, the message queues and the stop flags.
- **One stream for clients.** Events remain the single source for clients, and `agents.list` plus `approvals.list` give snapshots.

**Tech Stack:** Rust 1.96 (edition 2024), tokio, axum 0.8, sqlx 0.9 (SQLite), schemars 1.x, quicktype 26 via npm (`protocol/`), the `git` CLI, `nix` for signals.

**Spec:**
- `docs/superpowers/specs/2026-12-02-android-studio-claude-orchestration-design.md` (the design, approved 2026-12-04)
- `docs/adr/0003-claude-code-hooks-and-control.md` (verified Claude Code behavior; it wins over the design wherever they differ)
- PLAN.md is background only.

## Global Constraints

- Rust 1.96, edition 2024. Before each commit: `cargo fmt --all`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace` all pass.
- Protocol types are written only in `helm-protocol`. After any change, run `cargo run -p helm-protocol --bin export-schema` and `npm --prefix protocol run gen`, and commit the regenerated `protocol/schemas`, `protocol/generated/kotlin/HelmProtocol.kt` and `protocol/generated/ts/helm-protocol.ts`. Never hand-edit generated files.
- Wire names are camelCase. Method names and error codes are exactly as written in this plan.
- Never pass `--bare`, `--dangerously-skip-permissions` or `bypassPermissions`. Helm never returns `allow` unless a human answered `allow`.
- Every agent Helm spawns gets an environment with the nested-session marker variables removed (the exact denylist in ADR-0003 decision 5; user config such as `CLAUDE_CODE_USE_BEDROCK` passes through) and with `HELM_AGENT_ID=<agentId>`. (Amended 2026-12-04 by controller ruling during Task 3.)
- `helm hook` fails open: on any error it exits 0 with empty stdout. The connect timeout is 300 ms. A missing or invalid discovery file returns immediately.
- **Defaults:**
  - IDE-first timeout for terminal sessions: **30 s** (`0` disables waiting).
  - Idle timeout for Helm-run agents: **2 h**.
  - SIGINT→SIGTERM grace for ending a terminal session: **5 s**.
  - Handler timeouts in `hooks.json`: `PermissionRequest` **3600 s**, `Stop` **10 s**, all others **10 s**.
- The real `claude` binary is never run by implementers or tests. Use `daemon/crates/helm-adapters/tests/fixtures/claude_code/fake-claude.sh` and synthetic hook payloads. Payload shapes come from ADR-0003 finding 8.
- Hook payload data is stored only after M0's redaction (`helm_core::redact`).
- macOS and Linux. Signal code is `#[cfg(unix)]`. On Windows, terminal-session control returns `NOT_SUPPORTED_FOR_ORIGIN`.
- No new crates beyond: `nix` (already used), `tokio-tungstenite` (already used by `helm-client`), and `which`, if needed for `helm` path resolution.

## Review Focus

1. **The daemon is unreachable or hangs while a terminal session asks for permission.** `helm hook` must return empty output within 500 ms of failure (no daemon, dead port, wrong token, daemon that never answers a non-blocking event). Tests: `hook_fails_open_*` in Task 5.
2. **Two clients answer the same approval at once.** Exactly one wins. The other gets `APPROVAL_RESOLVED`, and exactly one `approval.resolved` event is recorded. Test: `approval_first_response_wins` in Task 4.
3. **The developer answers in the terminal while the IDE card is open.** The approval resolves as `answeredInTerminal` when a matching `PostToolUse`/`PermissionDenied` arrives or the hook connection drops, and a late IDE answer gets `APPROVAL_RESOLVED`. Tests: `terminal_answer_resolves_card`, `hook_disconnect_resolves_card` in Task 6.
4. **A recorded pid has been reused by an unrelated process before End session.** Helm must not signal it. Test: `end_session_refuses_non_claude_pid` in Task 7.
5. **The Stop hook loops forever when a message is queued while `stop_hook_active` is true.** At most one block per non-empty queue. A `Stop` with `stop_hook_active: true` and an empty queue returns no decision. Test: `stop_hook_blocks_once_per_queue` in Task 7.

---

## File structure

| Path | Responsibility |
|---|---|
| `daemon/crates/helm-protocol/src/{lib,rpc,payloads}.rs` | New states, event kinds, params/results, error codes (Task 1) |
| `daemon/crates/helm-core/src/fsm.rs` | Transition table incl. `Idle`, `Ended` (Task 1) |
| `daemon/crates/helm-server/src/conn.rs` | Concurrent request handling, per-connection close token (Task 2) |
| `daemon/crates/helm-adapters/src/{lib.rs,claude_code/*}` | Conversation adapter, env scrub, `--plugin-dir`, resume (Task 3) |
| `daemon/crates/helm-core/src/supervisor.rs` | Registry, conversations, inject/finish, idle timeout, `agents.list` (Task 3) |
| `daemon/crates/helm-core/src/approvals.rs` (new) | Approval broker (Task 4) |
| `daemon/crates/helm-core/src/hooks.rs` (new) | `hook.report` handling for both origins (Tasks 4, 6, 7) |
| `daemon/crates/helm-core/src/terminal.rs` (new) | Terminal-session control: pid check, end session, take over (Task 7) |
| `daemon/crates/helm-worktree/src/lib.rs` | `git worktree` add/remove (Task 8) |
| `daemon/bins/helm/src/hook.rs` (new) | `helm hook <Event>` (Task 5) |
| `daemon/bins/helm/src/hooks_cmd.rs` (new) | `helm hooks install/uninstall/status` (Task 9) |
| `daemon/claude-plugin/` (new) | Plugin template: `.claude-plugin/plugin.json`, `hooks/hooks.json.tmpl`, `marketplace.json` (Task 5) |
| `daemon/crates/helm-store/migrations/0002_settings.sql` (new) | `settings` key/value table (Task 6) |

---

### Task 1: Protocol and FSM additions

**Files:**
- Modify: `daemon/crates/helm-protocol/src/{lib.rs,rpc.rs,payloads.rs}`, `daemon/crates/helm-core/src/fsm.rs`, `daemon/crates/helm-protocol/src/bin/export-schema.rs`
- Regenerate: `protocol/schemas/*`, `protocol/generated/*`
- Test: in-file `#[cfg(test)]` modules, plus `protocol/fixtures/*.json` round-trip tests (existing pattern)

**Interfaces — Produces (exact wire names):**
- `AgentState` gains `Idle` (`"idle"`) and `Ended` (`"ended"`). `is_terminal()` is true for `Completed | Failed | Killed | Ended`.
- `EventKind` gains:
  - `approval.requested`
  - `approval.resolved`
  - `message.user`
  - `message.injected`
  - `turn.completed`
  - `session.ended`
- `enum AgentOrigin { Helm, Terminal }`, serialized as `"helm"` / `"terminal"`.
- **Payloads** (`payloads.rs`, all camelCase):
  - `ApprovalRequestedPayload { approvalId: String, toolName: String, toolInput: Value, filePath: Option<String>, origin: AgentOrigin }`
  - `ApprovalResolvedPayload { approvalId, decision: ApprovalDecision, by: ApprovalResolver, message: Option<String> }`
    - `enum ApprovalDecision { Allow, Deny, None }`. `None` means no decision was returned to Claude Code.
    - `enum ApprovalResolver { Client, AnsweredInTerminal, TimedOut, AgentStopped, HookDisconnected }`
  - `MessagePayload { text: String }` (for `message.user` and `message.injected`)
  - `TurnCompletedPayload { ok: bool, subtype: String }`
  - `SessionEndedPayload { reason: String, takenOverBy: Option<String> }`
  - `SessionStartedPayload` gains `origin: AgentOrigin` (default `helm`), `pid: Option<u32>` and `transcriptPath: Option<String>`.
- **`rpc.rs` methods** (constants in `methods`):
  - `AGENTS_LIST = "agents.list"`
  - `AGENT_INJECT = "agent.inject"`
  - `AGENT_STOP = "agent.stop"`
  - `AGENT_END_SESSION = "agent.endSession"`
  - `AGENT_FINISH = "agent.finish"`
  - `AGENT_TAKE_OVER = "agent.takeOver"`
  - `APPROVAL_RESPOND = "approval.respond"`
  - `APPROVALS_LIST = "approvals.list"`
  - `WORKTREE_REMOVE = "worktree.remove"`
  - `HOOK_REPORT = "hook.report"`
  - `SETTINGS_GET = "settings.get"`
  - `SETTINGS_SET = "settings.set"`
- **`HelloParams`** gains `#[serde(default)] approvals: bool`.
- **`DispatchParams`** gains:
  - `#[serde(default)] context: Option<DispatchContext>`
  - `#[serde(default)] worktree: bool`
  - `#[serde(default)] finish_after_first_result: bool`
  - `#[serde(default)] resume_session_id: Option<String>`
- `DispatchContext { file: Option<String>, selection: Option<Selection>, diagnostics: Vec<Diagnostic>, branch: Option<String> }`
- `Selection { startLine: u32, endLine: u32, text: String }`
- `Diagnostic { severity: String, line: u32, message: String }`
- `AgentSummary`:
  - `agentId`, `origin`, `state`, `title`, `cwd`
  - `repoRoot: Option<String>`, `branch: Option<String>`, `worktreePath: Option<String>`
  - `sessionId: Option<String>`, `hasPid: bool`
  - `pendingApprovals: u32`, `queuedMessages: u32`
  - `lastActivity: String` (RFC 3339)
  - `usage: Option<Usage>`
- `AgentsListResult { agents: Vec<AgentSummary>, lastSeq: u64 }`
- `Approval { approvalId, agentId, toolName, toolInput: Value, filePath: Option<String>, origin, requestedAt: String }`
- `ApprovalsListResult { approvals: Vec<Approval> }`
- `InjectParams { agentId, text }` → `InjectResult { delivered: InjectDelivery }`, where `enum InjectDelivery { Now, Queued }`
- `AgentIdParams { agentId }`, used by `agent.stop`, `agent.endSession`, `agent.finish`. Each returns `AgentStateResult { state }`.
- `TakeOverParams { agentId, message: Option<String> }` → `TakeOverResult { newAgentId }`
- `ApprovalRespondParams { approvalId, decision: ApprovalDecision /* Allow|Deny only; None → INVALID_PARAMS */, message: Option<String> }` → `{}`
- `WorktreeRemoveParams { agentId, force: bool }` → `{}`
- `HookReportParams { event: String, payload: Value, helmAgentId: Option<String>, claudePid: Option<u32> }` → `HookReportResult { output: Option<Value> }`
- `Settings { terminalApprovalTimeoutSecs: u32 }`. `settings.get` takes `{}` and returns `Settings`. `settings.set` takes `Settings` and returns `Settings`.
- **`codes`:**
  - `APPROVAL_NOT_FOUND = -32007`
  - `APPROVAL_RESOLVED = -32008`
  - `NOT_SUPPORTED_FOR_ORIGIN = -32009`
  - `NO_PROCESS = -32010`
  - `TAKEOVER_FAILED = -32011`
  - `WORKTREE_ERROR = -32012`
  - `NOT_A_REPO = -32013`
- **FSM `can_transition`** additionally allows:
  - `Running→Idle`
  - `Idle→Running`
  - `Idle→Completed|Failed|Killed|Ended`
  - `AwaitingApproval→Idle`
  - `Running|AwaitingApproval→Ended`
  - `Created→Idle`, because a terminal session's first event may be `Stop`

**Ruling, recorded here:**
- The design's separate `approval.requested` / `agent.stateChanged` / `agent.upserted` *notifications* are replaced by **events** of kinds `approval.requested` / `approval.resolved` / `state` / `session.started` on the existing `event` notification.
- Clients take snapshots with `agents.list` and then call `events.subscribe { afterSeq: lastSeq }`.
- **Why:** one stream and one replay path.
- **Cost if wrong:** a client wanting only approvals filters the event stream.

- [ ] **Step 1: Write failing tests**
  - `fsm_table` (extend the existing test): every new allowed pair above is `true`; `Ended→*` is `false`; `Idle→AwaitingApproval` is `false`.
  - `agent_state_wire_names`: `serde_json::to_string(&AgentState::Idle) == "\"idle\""`, and the same for `Ended`.
  - `dispatch_params_defaults`: `{"prompt":"p","cwd":"/x"}` deserializes with `worktree == false`, `finish_after_first_result == false`, `context == None`, `resume_session_id == None`.
  - `hello_params_approvals_default_false`.
  - A golden fixture round-trip for `AgentsListResult` and `ApprovalRequestedPayload` in `protocol/fixtures/` (add both fixture files).
- [ ] **Step 2: Run `cargo test -p helm-protocol -p helm-core`.** Expect: FAIL (missing types).
- [ ] **Step 3: Add the types and variants and extend `export-schema.rs`** so every new top-level type above gets a schema file. Then regenerate (Global Constraints).
- [ ] **Step 4: Run the full workspace tests.** Also run `git diff --stat protocol/generated` and confirm the Kotlin file contains `class AgentSummary` and `enum class ApprovalDecision`. Expect: PASS. The schema drift test passes.
- [ ] **Step 5: Commit** `feat(protocol): conversation, approval, terminal-session and worktree types`.

---

### Task 2: Server handles requests concurrently and knows when a connection closes

`hook.report` for `PermissionRequest` may wait up to an hour. Today `conn.rs` awaits each request inside the reader loop, so a waiting request would block that connection's other requests and its Close frame (m0-follow-ups "Server").

**Files:**
- Modify: `daemon/crates/helm-server/src/{conn.rs,lib.rs}`
- Test: `daemon/crates/helm-server/tests/` (existing integration-test file pattern)

**Interfaces:**
- **Consumes:** the existing `AppState`, `Supervisor`.
- **Produces:**
  - Every request except `session.hello` and `events.subscribe` runs in its own spawned task. Its response goes out on the existing priority response channel.
  - Each connection owns a `CancellationToken conn_closed`, cancelled when the reader loop ends for any reason. Handlers receive a `RequestCtx { conn_closed: CancellationToken, approvals_capable: bool }`, where `approvals_capable` is copied from `session.hello`.
  - At most 64 in-flight requests per connection. The 65th gets `INTERNAL_ERROR` "too many concurrent requests".

- [ ] **Step 1: Write failing tests**
  - `slow_request_does_not_block_others`: register a test-only slow method behind `#[cfg(test)]`, or use `agent.kill` on a fake agent with a 2 s hang. While it is in flight, `session.hello`-gated `agents.list` on the same connection answers within 200 ms.
  - `conn_closed_token_fires_on_disconnect`: a handler awaiting `ctx.conn_closed.cancelled()` completes within 500 ms after the client drops the socket.
- [ ] **Step 2: Run** `cargo test -p helm-server`. Expect: FAIL.
- [ ] **Step 3: Implement.** Use a `JoinSet` per connection, aborted on close, and `tokio::sync::Semaphore(64)` for the in-flight limit.
- [ ] **Step 4: Run the workspace tests.** Expect: PASS, with the existing auth and subscribe tests still green.
- [ ] **Step 5: Commit** `feat(server): concurrent request handling and per-connection close signal`.

---

### Task 3: Helm-run agents become conversations

**Files:**
- Modify:
  - `daemon/crates/helm-adapters/src/lib.rs`
  - `daemon/crates/helm-adapters/src/claude_code/{mod,process,mapper}.rs`
  - `daemon/crates/helm-adapters/src/fake.rs`
  - `daemon/crates/helm-adapters/tests/fixtures/claude_code/fake-claude.sh`
  - `daemon/crates/helm-core/src/supervisor.rs`
  - `daemon/crates/helm-server/src/conn.rs`
  - `daemon/bins/helm/src/main.rs`
  - `docs/adr/0002-adapter-trait-and-claude-code.md` (amend the invocation section)
- Test: `daemon/crates/helm-adapters/tests/claude_code.rs`, `daemon/crates/helm-core/tests/supervisor.rs` (existing files)

**Interfaces:**
- **Produces, adapter (`helm-adapters/src/lib.rs`):**
  - `pub enum AdapterInput { Message(String), Finish }`
  - `RunContext` gains:
    - `inbox: tokio::sync::mpsc::Receiver<AdapterInput>`
    - `resume_session_id: Option<String>`
    - `plugin_dir: Option<PathBuf>`
    - `finish_after_first_result: bool`
  - `prompt` stays: the first user message.
  - The adapter emits `EventKind::TurnCompleted` with `TurnCompletedPayload` after every `result` line, in addition to today's `usage`.
- **Claude Code launch** (`process.rs`):
  ```
  claude -p --input-format stream-json --output-format stream-json --verbose
         --include-partial-messages --permission-prompts none
         --session-id <uuid>            # omitted when resuming
         [--resume <id>] [--model m] [--plugin-dir <dir>]
  ```
  - Each user message is one stdin line: `{"type":"user","message":{"role":"user","content":<text>}}` (ADR-0003 #4).
  - stdin stays open until `Finish` or cancel. EOF is the normal end.
  - The environment is scrubbed and `HELM_AGENT_ID` is set (Global Constraints).
  - With `finish_after_first_result`, the adapter closes stdin after the first `result`.
  - **"Bounded wait after result" (ADR-0002):** the bounded wait starts only after stdin is closed. This replaces the M0 rule.
- **Produces, supervisor:**
  - `Supervisor::inject(&self, agent_id, text) -> Result<InjectDelivery, SupervisorError>`. For Helm-run agents it sends `AdapterInput::Message`, emits `message.user`, sets `Idle→Running`, and returns `Now`. Terminal-origin agents are handled in Task 7.
  - `Supervisor::finish(&self, agent_id) -> Result<AgentState, SupervisorError>`. It sends `Finish` and waits up to 10 s for the terminal state.
  - `Supervisor::list(&self) -> Vec<AgentSummary>`
  - `Supervisor::last_seq(&self) -> u64`, from the bus.
  - **State derivation:**
    - `turn.completed` sets `Running→Idle`.
    - `Message` sets `Idle→Running`.
    - Adapter exit after `Finish` sets `Completed` if the last turn was `ok`, else `Failed`.
  - **Idle timeout:** 2 h. On expiry, `finish()` is called with reason `"idle timeout"` in the state payload.
  - **`shutting_down: AtomicBool`:** set at the start of `shutdown()`. `dispatch` then returns `INTERNAL_ERROR` "daemon is shutting down" (m0-follow-ups "Shutdown racing dispatch").
  - The `Supervisor::new` signature gains `config: SupervisorConfig { plugin_dir: Option<PathBuf>, idle_timeout: Duration }`, with `Default`.
- **Produces, server:** handlers for `agents.list`, `agent.inject`, `agent.finish`. `agent.stop` on a Helm-run agent is an alias of `agent.kill`.
- **Produces, CLI:** `helm run` sends `finish_after_first_result: true`, so M0 behavior is unchanged.

- [ ] **Step 1: Write failing tests**
  - **Fake CLI:** extend `fake-claude.sh` with `FAKE_CLAUDE_CONVERSATION=1`. In that mode it reads stdin line by line. For each line it appends the line to `$FAKE_CLAUDE_STDIN_OUT` and prints the fixture `$FAKE_CLAUDE_FIXTURE` (one turn, ending in a `result` line). It exits 0 on EOF.
  - `conversation_two_turns`: dispatch, wait for `turn.completed`, `inject("second")`, wait for the second `turn.completed`, `finish()`. Final state is `Completed`. The stdin capture has 2 JSON lines, the second with `"content":"second"`. Event kinds in order include `message.user` before the second turn.
  - `finish_after_first_result_closes_stdin`: with the flag set, the agent ends `Completed` with no `finish()` call.
  - `spawn_env_is_scrubbed`: set `CLAUDECODE=1`, `CLAUDE_CODE_X=1` and `CLAUDE_PID=1` in the test process env. The fake dumps `env` to a file. The dump has none of them and has `HELM_AGENT_ID=<agentId>`.
  - `plugin_dir_and_resume_args`: `FAKE_CLAUDE_ARGS_OUT` contains `--plugin-dir <dir>` and `--resume abc`, and no `--session-id` when `resume_session_id = Some("abc")`.
  - `idle_timeout_finishes_agent`: with `idle_timeout = 200ms`, an idle agent reaches `Completed` within 1 s.
  - `dispatch_rejected_while_shutting_down`.
  - **Fix the flaky test:** switch `cancel_kills_process_group` to `no_result.jsonl` (m0-follow-ups "Do first").
- [ ] **Step 2: Run** `cargo test -p helm-adapters -p helm-core`. Expect: FAIL.
- [ ] **Step 3: Implement adapter, supervisor and server handlers. Amend ADR-0002's invocation block.**
- [ ] **Step 4: Run the workspace tests and the existing helmd e2e (`daemon/bins/helmd/tests/e2e.rs`).** Expect: PASS.
- [ ] **Step 5: Commit** `feat: Helm-run agents as conversations (inject, finish, idle timeout)`.

---

### Task 4: Approval broker and `hook.report` for Helm-run agents

**Files:**
- Create: `daemon/crates/helm-core/src/approvals.rs`, `daemon/crates/helm-core/src/hooks.rs`
- Modify: `daemon/crates/helm-core/src/{lib.rs,supervisor.rs}`, `daemon/crates/helm-server/src/conn.rs`
- Test: `daemon/crates/helm-core/tests/approvals.rs` (new)

**Interfaces:**
- **Produces, `approvals.rs`:**
  - `pub struct ApprovalBroker`, holding `Arc` to the bus.
  - `pub async fn request(&self, req: NewApproval, wait: WaitPolicy, cancel: CancellationToken) -> ApprovalOutcome`
    - `NewApproval { agent_id, tool_name, tool_input: Value, file_path: Option<String>, origin }`
    - `enum WaitPolicy { UntilAnswered, AtMost(Duration), NoWait }`
    - `ApprovalOutcome { decision: ApprovalDecision, by: ApprovalResolver, message: Option<String> }`
  - `pub fn respond(&self, approval_id: &str, decision: ApprovalDecision, message: Option<String>) -> Result<(), ApprovalError>`
    - `ApprovalError::{NotFound, AlreadyResolved}`, mapped to `APPROVAL_NOT_FOUND` / `APPROVAL_RESOLVED`.
  - `pub fn resolve_external(&self, approval_id: &str, by: ApprovalResolver)`, used by Task 6.
  - `pub fn pending(&self) -> Vec<Approval>`
  - `pub fn pending_for(&self, agent_id: &str) -> u32`
  - `pub fn cancel_agent(&self, agent_id: &str)`: resolves all of that agent's pending approvals with `Deny` / `AgentStopped`.
  - **Behavior:**
    - The `approval.requested` event is published before waiting.
    - Exactly one `approval.resolved` event per approval.
    - Resolved approvals are kept for 10 min, so late responders get `AlreadyResolved` rather than `NotFound`.
    - `file_path` is `tool_input.file_path` for `Edit|MultiEdit|Write|NotebookEdit`, else `None`.
- **Produces, `hooks.rs`:**
  - `pub async fn handle_hook(sup: &Supervisor, p: HookReportParams, ctx: RequestCtx) -> HookReportResult`
  - **For a Helm-run agent (`helmAgentId` is `Some`, known agent):**
    - `PermissionRequest`:
      - sets the agent to `AwaitingApproval`;
      - calls `request(.., WaitPolicy::UntilAnswered, ctx.conn_closed ∪ agent cancel)`;
      - returns `{"hookSpecificOutput":{"hookEventName":"PermissionRequest","decision":{"behavior":"allow"}}}` for `Allow`, or with `"behavior":"deny","message":<msg or "Rejected in Helm">` for `Deny`;
      - sets `AwaitingApproval→Running` after resolution.
    - All other events: `output: None` (the stream already carries them).
  - **Unknown `helmAgentId`:** `output: None`.
  - **`helmAgentId: None`:** Task 6.
  - `Supervisor::kill`/`finish` call `broker.cancel_agent`.
- **Produces, server:**
  - `hook.report` handler.
  - `approval.respond` handler.
  - `approvals.list` handler.
  - `agents.list` `pendingApprovals` filled from the broker.

- [ ] **Step 1: Write failing tests** (broker unit tests plus `handle_hook` with a fake supervisor agent):
  - `approval_allow_returns_allow_output`: respond `Allow`. The hook output JSON equals the allow shape above exactly.
  - `approval_deny_carries_message`: respond `Deny` with `"use bye.txt"`. The output has `"behavior":"deny","message":"use bye.txt"`.
  - `approval_first_response_wins`: two concurrent `respond` calls. One returns `Ok`, one `AlreadyResolved`. Exactly one `approval.resolved` event exists.
  - `approval_cancelled_when_agent_killed`: kill the agent mid-wait. The hook returns deny, and the resolver is `AgentStopped`.
  - `approval_state_transitions`: the agent's states go `Running→AwaitingApproval→Running`.
  - `unknown_helm_agent_hook_is_noop`.
- [ ] **Step 2: Run** `cargo test -p helm-core`. Expect: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run the workspace tests.** Expect: PASS.
- [ ] **Step 5: Commit** `feat(core): approval broker and hook.report for Helm-run agents`.

---

### Task 5: `helm hook` command and the Claude Code plugin template

**Files:**
- Create:
  - `daemon/bins/helm/src/hook.rs`
  - `daemon/claude-plugin/.claude-plugin/plugin.json`
  - `daemon/claude-plugin/.claude-plugin/marketplace.json`
  - `daemon/claude-plugin/hooks/hooks.json.tmpl`
- Modify:
  - `daemon/bins/helm/src/main.rs`
  - `daemon/bins/helmd/src/main.rs` (materialize the plugin dir at startup)
  - `daemon/crates/helm-client/src/lib.rs` (add `connect_timeout`)
- Test: `daemon/bins/helm/tests/hook.rs` (new), `daemon/bins/helmd/tests/e2e.rs` (extend)

**Interfaces:**
- **Plugin template:**
  - Plugin name: `helm`. Marketplace name: `helm-local`. The version comes from `env!("CARGO_PKG_VERSION")`.
  - `hooks.json.tmpl` registers these events: `SessionStart`, `UserPromptSubmit`, `PreToolUse`, `PostToolUse`, `PermissionRequest`, `PermissionDenied`, `Stop`, `SessionEnd`.
  - Each is a `command` hook running `"{{HELM_BIN}}" hook <Event>`.
  - Timeouts follow Global Constraints.
  - The template is embedded with `include_str!`.
- `pub fn materialize_plugin(dir: &Path, helm_bin: &Path) -> io::Result<()>` lives in `helm-client` (shared by `helmd` and `helm hooks install`).
  - It writes the plugin and the marketplace manifest into `dir`, substituting the absolute, canonicalized `helm_bin`.
  - Directories are 0700 and files 0600.
  - It is idempotent.
- **At startup, `helmd`** resolves `helm` as a sibling of its own executable, else from `PATH`. If found, it materializes the plugin into `~/.helm/claude-plugin`, and `SupervisorConfig.plugin_dir` is set to that path. If not found, it logs a warning, sets `plugin_dir = None`, and Helm-run approvals are unavailable. `agents.list` doesn't change. The plugin (M1b) reads `settings.get`.
  - `Settings` gains the read-only `approvalsAvailable: bool`. Add it in this task, and regenerate.
- **`helm hook <Event>`:**
  - reads all of stdin (cap 4 MiB; above that, fail open);
  - reads the discovery file;
  - connects with a 300 ms timeout;
  - sends `session.hello` (`approvals: false`), then `hook.report { event, payload, helmAgentId: env HELM_AGENT_ID, claudePid: parent pid if its process name is "claude" }`;
  - prints `output` (compact JSON) if `Some`;
  - exits 0.
  - **Response timeout:**
    - `PermissionRequest`: none. The daemon or Claude Code decides.
    - All other events: 2 s.
  - Any error: exit 0, empty stdout, one line to stderr only when `HELM_HOOK_DEBUG=1`.
  - Parent-name check: `nix` / `sysinfo`-free. Use `ps -o comm= -p <ppid>` via `std::process::Command`, on Unix only.

- [ ] **Step 1: Write failing tests**
  - `hook_fails_open_no_daemon`: `HELM_HOME` points at an empty temp dir. Exit 0, empty stdout, under 500 ms.
  - `hook_fails_open_dead_port`: a discovery file with an unused port.
  - `hook_fails_open_bad_token`.
  - `hook_fails_open_hung_daemon_non_blocking_event`: a TCP listener that accepts and never responds. `PostToolUse` returns within 2.5 s with empty output.
  - `hook_forwards_permission_request` (e2e with `helmd --enable-fake`):
    1. Dispatch a fake conversation agent. Take its id.
    2. Run `helm hook PermissionRequest` with `HELM_AGENT_ID=<id>` and a synthetic payload (`tool_name: "Write"`, `tool_input: {file_path, content}`).
    3. A second client sees `approval.requested` and responds `Allow`.
    4. `helm hook` prints exactly the allow JSON.
  - `materialize_plugin_substitutes_path`: the written `hooks.json` parses as JSON, every command starts with the absolute helm path, and there are 8 events with the right timeouts.
- [ ] **Step 2: Run** `cargo test -p helm -p helmd`. Expect: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run the workspace tests.** Expect: PASS.
- [ ] **Step 5: Commit** `feat(cli): helm hook (fail-open) and Claude Code plugin template`.

---

### Task 6: Terminal sessions: registration, events and IDE-first approvals

**Files:**
- Modify: `daemon/crates/helm-core/src/{hooks.rs,supervisor.rs,approvals.rs}`, `daemon/crates/helm-store/src/lib.rs`, `daemon/bins/helmd/src/main.rs` (reconciliation)
- Create: `daemon/crates/helm-store/migrations/0002_settings.sql`
- Test: `daemon/crates/helm-core/tests/terminal.rs` (new)

**Interfaces:**
- **Agent id** for a terminal session: `"term_" + session_id`. Provider `"claude-code"`. Origin `Terminal`. A terminal session is registered by the first hook event of any kind with an unknown `session_id`, which emits `session.started { origin: terminal, pid, transcriptPath, cwd }`.
- **Event mapping** (payload fields from ADR-0003 #8, through redaction):

  | Hook event | What Helm records |
  |---|---|
  | `UserPromptSubmit` | `message.user {text: prompt}`, then `Idle/Created→Running` |
  | `PreToolUse` | `tool_call.requested {id: tool_use_id, tool, args}` |
  | `PostToolUse` | `tool_call.completed {id, tool, output: tool_response truncated to 2048 chars}` |
  | `PermissionDenied` | `tool_call.denied` |
  | `Stop` | `turn.completed {ok: true, subtype: "stop"}`, then `→Idle` |
  | `SessionEnd` | `session.ended {reason}`, then `→Ended` |

  - Reuse the M0 payload structs for tool calls.
  - `title` = the first `UserPromptSubmit` prompt, truncated to 80 chars.
- **Store:** `settings(key TEXT PRIMARY KEY, value TEXT NOT NULL)`, with `Store::get_setting(&str) -> Option<String>` and `Store::set_setting(&str, &str)`.
- `settings.get` / `settings.set` handlers. `terminalApprovalTimeoutSecs` defaults to 30 and is capped at 3600.
- **`PermissionRequest` for a terminal session:**
  - `WaitPolicy` is `NoWait` if no connected client has `approvals_capable`. Otherwise `AtMost(terminalApprovalTimeoutSecs)`, or `NoWait` when that setting is 0.
  - Cancellation is `ctx.conn_closed`.
  - On timeout, `NoWait` or disconnect, the result is `output: None` (the terminal prompt stays), and the resolver is `TimedOut` / `HookDisconnected`.
  - `Supervisor` tracks `approvals_capable_clients: AtomicUsize`, incremented and decremented by the server on hello and close.
- **Correlation** (ADR-0003 decision 3):
  - Each terminal agent keeps the latest `PreToolUse` `{tool_use_id, tool_name, tool_input}`.
  - A `PermissionRequest` with equal `tool_name` and `tool_input` records that `tool_use_id` on the approval.
  - A `PostToolUse` or `PermissionDenied` with the same `tool_use_id` (or the same name and input when no id is available), or a later `PreToolUse` or `Stop` of that session while the approval is pending, calls `resolve_external(.., AnsweredInTerminal)`. The waiting hook then returns `output: None`.
- **Reconciliation** at helmd start: non-terminal `term_*` agents become `ended` with reason `"daemon restarted"`. A later hook for the same `session_id` re-registers with the same agent id and continues its seq history.

- [ ] **Step 1: Write failing tests**
  - `terminal_session_registers_on_first_hook`.
  - `terminal_events_mapped` (the mapping table, one assertion per row).
  - `terminal_approval_no_ide_returns_immediately`: no approvals-capable client. Output `None` within 100 ms.
  - `terminal_approval_ide_allow`: a capable client responds `Allow`. Output is the allow JSON.
  - `terminal_approval_times_out`: timeout 1 s, no answer. Output `None` after about 1 s, resolver `TimedOut`.
  - `terminal_answer_resolves_card`: while waiting, a `PostToolUse` with matching name and input arrives. The approval resolves `AnsweredInTerminal`, the hook returns `None`, and a later `respond` gets `AlreadyResolved`.
  - `hook_disconnect_resolves_card`: cancel `conn_closed`. Resolver `HookDisconnected`.
  - `settings_roundtrip_and_cap`: setting 5000 stores 3600.
  - `reconcile_marks_terminal_ended`.
- [ ] **Step 2: Run** `cargo test -p helm-core -p helm-store`. Expect: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run the workspace tests.** Expect: PASS.
- [ ] **Step 5: Commit** `feat(core): terminal sessions via hooks with IDE-first approvals`.

---

### Task 7: Terminal-session control: queued messages, soft stop, End session, Take over

**Files:**
- Create: `daemon/crates/helm-core/src/terminal.rs`
- Modify: `daemon/crates/helm-core/src/{hooks.rs,supervisor.rs}`, `daemon/crates/helm-server/src/conn.rs`
- Test: `daemon/crates/helm-core/tests/terminal.rs` (extend)

**Interfaces:**
- **`Supervisor::inject` on a terminal agent** appends to its queue, emits nothing yet, and returns `Queued`.
- **On `Stop`:**
  - Non-empty queue and the session has not already been blocked for this queue: output `{"decision":"block","reason": "Message from the developer via Helm:\n" + messages joined by "\n\n"}`. Emit `message.injected {text}` per message, and clear the queue.
  - Otherwise: `None`.
  - **Loop guard:** a `Stop` with `stop_hook_active: true` and an empty queue gets `None`.
- **`Supervisor::stop` on a terminal agent** sets `stop_requested`. The next `PreToolUse` gets:
  ```json
  {"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"deny","permissionDecisionReason":"The developer stopped this task from Helm. Do not call any more tools; end your turn now with a one-line summary."}}
  ```
  - The flag clears on the next `Stop`.
  - It returns the current state.
  - An `Idle` agent returns `AGENT_NOT_RUNNING`.
- **`terminal::verify_claude_pid(pid: u32) -> bool`:** true iff the process exists, is owned by the current uid, and `ps -o comm=` basename is `claude`.
- **`Supervisor::end_session(agent_id) -> Result<AgentState, _>`:**
  - Terminal only, else `NOT_SUPPORTED_FOR_ORIGIN`.
  - No pid, or a pid that fails verification: `NO_PROCESS`.
  - Otherwise send SIGINT, wait up to 5 s for `SessionEnd` or process exit, then SIGTERM and wait 5 s more.
  - Return `Ended` (set from `SessionEnd` if it arrived, else `ended {reason:"signalled"}`).
- **`Supervisor::take_over(agent_id, message) -> Result<String /*newAgentId*/, _>`:**
  - `end_session`;
  - then `dispatch` with `resume_session_id = session_id`, the same cwd, prompt = `message.unwrap_or("Continue where you left off.")`, and `finish_after_first_result = false`;
  - emit `session.ended {reason:"taken over", takenOverBy: newAgentId}` on the terminal agent.
  - Any failure: `TAKEOVER_FAILED` with the cause. The terminal agent is untouched if `end_session` failed.
- **Server:** handlers for `agent.stop` (terminal semantics above), `agent.endSession`, `agent.takeOver`. `agent.finish` on a terminal agent: `NOT_SUPPORTED_FOR_ORIGIN`.
- `queuedMessages` in `agents.list`.

- [ ] **Step 1: Write failing tests**
  - `inject_terminal_is_queued_and_delivered_on_stop`: inject 2 messages, send a `Stop` hook. The output reason contains both, in order, after the preamble. Two `message.injected` events are emitted, and the queue is empty.
  - `stop_hook_blocks_once_per_queue`: a second `Stop` (`stop_hook_active: true`) with an empty queue gives `None`.
  - `soft_stop_denies_next_pre_tool_use`: the output equals the JSON above. The flag clears after `Stop`.
  - `end_session_refuses_non_claude_pid`: spawn `sleep 30`, record its pid as the session pid. `end_session` gives `NO_PROCESS`, and the `sleep` is still alive.
  - `end_session_signals_claude_named_process`: copy `/bin/sleep` to a temp file named `claude`, run it, record its pid. `end_session` → process gone, state `Ended`.
  - `take_over_resumes_session`: using the fake CLI. The new agent's argv has `--resume <session_id>`, and the terminal agent's last event is `session.ended` with `takenOverBy`.
- [ ] **Step 2: Run** `cargo test -p helm-core`. Expect: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run the workspace tests.** Expect: PASS.
- [ ] **Step 5: Commit** `feat(core): terminal-session messages, soft stop, end session, take over`.

---

### Task 8: Git worktrees for Helm-run agents

**Files:**
- Modify: `daemon/crates/helm-worktree/src/lib.rs` (currently a stub), its `Cargo.toml`, `daemon/crates/helm-core/src/supervisor.rs`, `daemon/crates/helm-server/src/conn.rs`
- Test: `daemon/crates/helm-worktree/tests/worktree.rs` (new)

**Interfaces — Produces (`helm-worktree`):**
- `pub fn repo_root(dir: &Path) -> Result<PathBuf, WorktreeError>`: `git -C dir rev-parse --show-toplevel`. Not a repo → `WorktreeError::NotARepo`.
- `pub fn current_branch(dir: &Path) -> Option<String>`
- `pub fn add(repo: &Path, agent_id: &str) -> Result<PathBuf, WorktreeError>`:
  - runs `git -C repo worktree add <repo>/.helm/worktrees/<agent_id> -b helm/<agent_id>`;
  - first ensures the line `.helm/` exists in `<git-common-dir>/info/exclude` (append once, never duplicate);
  - returns the worktree path.
- `pub fn changed_files(wt: &Path) -> Result<Vec<String>, WorktreeError>`: `git status --porcelain`.
- `pub fn remove(repo: &Path, wt: &Path, force: bool) -> Result<(), WorktreeError>`:
  - refuses with `WorktreeError::Dirty(Vec<String>)` when there are changed files and `!force`;
  - keeps the branch.
- **Supervisor:**
  - `dispatch` with `worktree: true` → `repo_root(cwd)?`, then `add`, then the agent's cwd is the worktree path. `NotARepo` → `NOT_A_REPO`. Other failures → `WORKTREE_ERROR`.
  - `AgentSummary.repoRoot` / `branch` / `worktreePath` are filled for every Helm-run agent.
  - For terminal agents, `repoRoot` comes from `repo_root(cwd)` at registration, ignoring errors.
  - `worktree.remove`: only for agents in a terminal state. Otherwise `INVALID_PARAMS` with message "agent still active". Dirty → `WORKTREE_ERROR` with `data: {changedFiles: [...]}`.

- [ ] **Step 1: Write failing tests** (temp repo via `git init`, one commit):
  - `add_creates_worktree_and_branch`
  - `exclude_line_added_once` (call `add` twice for two agents → one `.helm/` line)
  - `not_a_repo_errors`
  - `remove_refuses_dirty_unless_forced`
  - `remove_keeps_branch`
  - Supervisor: `dispatch_with_worktree_runs_in_worktree` (fake CLI's `pwd` dump equals the worktree path)
- [ ] **Step 2: Run** `cargo test -p helm-worktree -p helm-core`. Expect: FAIL.
- [ ] **Step 3: Implement.** Use `std::process::Command` for git, with `GIT_TERMINAL_PROMPT=0`.
- [ ] **Step 4: Run the workspace tests.** Expect: PASS.
- [ ] **Step 5: Commit** `feat(worktree): per-agent git worktrees`.

---

### Task 9: `helm hooks install/uninstall/status`, docs, and the M1a exit check

**Files:**
- Create: `daemon/bins/helm/src/hooks_cmd.rs`
- Modify: `daemon/bins/helm/src/main.rs`, `README.md`, `docs/m0-follow-ups.md` (strike fixed items)
- Test: `daemon/bins/helm/tests/hooks_cmd.rs` (new, using a fake `claude` that records argv)

**Interfaces:**
- **`helm hooks install [--claude-bin <path>]`:**
  1. `materialize_plugin(~/.helm/claude-plugin, current_exe)`.
  2. `claude plugin marketplace add ~/.helm/claude-plugin`. Treat an "already" message or a non-zero exit with an existing marketplace as fine; the subagent decides the detection.
  3. `claude plugin install helm@helm-local`.
  4. Print `Helm hooks installed. New Claude Code sessions will report to Helm; restart running sessions to include them.`
  - If any `claude` command fails, print the exact commands for the developer to run and exit 1. Never write any Claude settings file.
- **`helm hooks uninstall`:** `claude plugin uninstall helm@helm-local`, then `claude plugin marketplace remove helm-local`.
- **`helm hooks status [--json]`:**
  - reports `installed: bool` (from `claude plugin list` containing `helm@helm-local`);
  - reports `helmPathOk: bool` (the path inside the materialized `hooks.json` exists);
  - reports `blockedByPolicy: Option<String>`: the first of `disableAllHooks: true`, `allowManagedHooksOnly: true`, `strictPluginOnlyCustomization` found in the managed settings files. On macOS that is `/Library/Application Support/ClaudeCode/managed-settings.json`; on Linux `/etc/claude-code/managed-settings.json`. These are read-only checks; a missing file means not blocked.
  - `--json` prints `{"installed":..,"helmPathOk":..,"blockedByPolicy":..}`. M1b parses this exact shape.
- `claude` is located with the same discovery as the adapter (`helm_adapters::claude_code::locate`).

- [ ] **Step 1: Write failing tests**
  - `install_runs_marketplace_add_then_install` (the fake claude argv log)
  - `install_failure_prints_manual_commands`
  - `status_json_shape`
  - `status_detects_policy_block` (point the managed path at a temp file through the test-only env var `HELM_MANAGED_SETTINGS_PATH`)
- [ ] **Step 2: Run** `cargo test -p helm`. Expect: FAIL.
- [ ] **Step 3: Implement. Update the README:**
  - "Terminal sessions": `helm hooks install`, the trust-prompt note, auto mode meaning fewer approvals, and the IDE-first behavior.
  - The new RPC methods table.
- [ ] **Step 4: Run the full workspace suite plus fmt and clippy.** Expect: all green.
- [ ] **Step 5: Commit** `feat(cli): helm hooks install/uninstall/status; docs`.

**M1a exit check (controller only, with the developer's consent, real `claude`):**
1. `helm hooks install`.
2. Start an interactive `claude` in a scratch repo.
3. `helm tail` shows the terminal session.
4. A synthetic client (small script using `helm-client`) answers an approval with `Allow` and the file is written.
5. Inject → delivered at the end of the turn.
6. `agent.takeOver` → the resumed agent answers.
7. A Helm-run agent dispatched with `worktree: true` requests approval and is approved.
8. `helm hooks uninstall`.
