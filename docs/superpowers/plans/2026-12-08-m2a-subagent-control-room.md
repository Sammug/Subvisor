# M2a — Subagent control room (Part A) — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Show every Claude Code subagent as its own agent in Helm, so the developer can see each one and its result and can pause, resume and stop it. This works in the tool window's tree and on a full-tab board.

**Architecture:**
- **Daemon** (Tasks 1–7).
  - A subagent registry in `helm-core` turns hook events that carry `agent_id` into agents with their own id, log and state, linked to their parent session.
  - `PreToolUse` can now be held. `helm hook` asks with a short timeout, and when the daemon answers "hold" it long-waits on a second call. Pause, resume and stop are built on that hold.
  - Helm-run sessions become aware of background subagents.
  - A process scan lists `claude` sessions that don't report to Helm.
- **Plugin** (Tasks 8–12). Only renders and sends requests: a tree model shared by the tool window and the board, actions, a result view, and the board editor tab.

**Tech Stack:** As in M1: Rust 1.96 (edition 2024, tokio, serde, schemars, sqlx/SQLite), the generated protocol types via quicktype (npm), and Kotlin on IntelliJ Platform Gradle Plugin 2.20.1.

**Spec:**
- `docs/superpowers/specs/2026-12-08-subagent-control-room-design.md`, which is binding.
- `docs/adr/0003-claude-code-hooks-and-control.md`, findings 9, 9b and 9c.
- The M1 spec and plans, for conventions.
- Recorded payloads: `daemon/crates/helm-core/tests/fixtures/subagents/` (see its README).

## Global Constraints

**From M1, unchanged:**
- Rust 1.96, edition 2024; localhost only, with the bearer token and the Origin/Host checks; no `--bare`, no bypass flags.
- Protocol types are written only in `helm-protocol`. After any change, run `cargo run -p helm-protocol --bin export-schema` and `npm --prefix protocol run gen`, and commit the regenerated `protocol/schemas`, `protocol/generated/kotlin/HelmProtocol.kt` and `protocol/generated/ts/helm-protocol.ts`. Never hand-edit generated files.
- npm for `protocol/`, never pnpm.
- The plugin constraints in M1b's Global Constraints: supported builds 251–253.*, EDT discipline, no bundled coroutines or stdlib, `java.net.http` WebSocket. Build with `JAVA_HOME="/Applications/Android Studio.app/Contents/jbr/Contents/Home"`.
- Tests never run a real `claude`. Integration tests use `daemon/target/debug/helmd --enable-fake` and replay the recorded fixtures.

**Exact values:**
- Subagent agent id: `sub_` + Claude's `agent_id`. The `agent_id` is validated with `valid_session_id`, and a hook whose `agent_id` fails that check is treated as a main-thread hook.
- Tool names that start a subagent: `Agent` (2.1.337) and `Task` (older).
- `PreToolUse` handler timeout in `hooks.json.tmpl`: `3600`. New template events: `SubagentStart` and `SubagentStop`, each with timeout `10`.
- Hold ceiling: the daemon releases a hold after **3540 s** (60 s before the hook timeout) and records `pause.released {reason: "ceiling"}`.
- Subagent stop reason, verbatim: `Helm: the developer stopped this subagent. Do not run any more tools. Reply now with what you have so far.`
- **Stale subagent:** after **30 minutes** without a hook from it and without a hook or stream event from its session, a still-running subagent is marked `Ended` with reason `"no activity"`.
- **Process scan:** every **10 s**, only while at least one approvals-capable client is connected.
- A `<task-notification>` prompt is a handback turn. In the prompt, `<task-id>` is Claude's subagent `agent_id` and `<status>` is `completed` or another status.
- **Copy:**
  - `Pausing…`
  - `Paused · {m}m left`
  - `waiting on {n} subagents` (with `n = 1`: `waiting on 1 subagent`)
  - `Not connected — restart this session to include it`
  - `Open as Board`
  - `Pause All` / `Resume All`
  - `View Result`
  - `Open in Editor`
  - `Copy`
- **Redaction:** subagent prompts, results and tool payloads go through the existing redaction before storage, like every other event.
- **Fail-open:** if the daemon is gone, unreachable or dies during a hold, `helm hook` exits 0 with no output. With no daemon it does so within 500 ms.

## Review Focus

1. **The daemon dies while a subagent is held.** The held tool call proceeds at once: the second call's connection drops, and `helm hook` exits 0 with no output. Test: `hold_fails_open_when_daemon_dies` (Task 3).
2. **A hook arrives for a subagent Helm never saw start** (helmd started mid-run, or `SubagentStart` was missed). The subagent is registered lazily, with its description from `.meta.json` or `Subagent <first 7 chars of agent_id>`. It is never dropped and never attributed to the session. Test: `late_hook_registers_unknown_subagent` (Task 2).
3. **Two identical Agent calls launched in parallel.** Each subagent links to its own call. `.meta.json` `toolUseId` decides when present, and order otherwise. Test: `parallel_identical_calls_link_by_tool_use_id` (Task 2).
4. **A pause with no IDE connected, or forgotten.** The ceiling releases the hold, the subagent runs on, and `pause.released {ceiling}` is in its log. Test: `pause_released_at_ceiling` (Task 3, ceiling shortened through `SupervisorConfig`).
5. **The session ends while subagents are paused or running** (`SessionEnd`, End Session, or process death after a restart). Every child becomes `Ended`, and every held hook is released with no output, so nothing hangs. Test: `session_end_ends_children_and_releases_holds` (Task 4).

## File structure

| Area | Files |
|---|---|
| Protocol | `daemon/crates/helm-protocol/src/{lib.rs,rpc.rs,payloads.rs}`, `src/bin/export-schema.rs`, regenerated `protocol/*` |
| Subagents (new) | `daemon/crates/helm-core/src/subagents.rs` (the registry, linking, summaries); `daemon/crates/helm-core/src/holds.rs` (the hold table, ceiling, release) |
| Existing core | `helm-core/src/{hooks.rs,supervisor.rs,fsm.rs,terminal.rs,lib.rs}` |
| Unconnected scan (new) | `daemon/crates/helm-core/src/procscan.rs` |
| Store | `daemon/crates/helm-store/src/lib.rs` (`unreleased_pauses`) |
| Server | `daemon/crates/helm-server/src/conn.rs` (new methods) |
| Adapter | `daemon/crates/helm-adapters/src/claude_code/{mapper.rs,process.rs}` |
| Hook binary, template | `daemon/bins/helm/src/hook.rs`, `daemon/claude-plugin/hooks/hooks.json.tmpl` |
| Plugin (new) | `ide/jetbrains/src/main/kotlin/dev/helm/jetbrains/toolwindow/{AgentTree.kt,AgentTreePanel.kt,ResultView.kt}`, `.../board/{BoardFile.kt,BoardEditorProvider.kt,BoardPanel.kt,AgentCard.kt}` |
| Plugin (modified) | `rpc/HelmConnection.kt`, `toolwindow/{AgentActions.kt,AgentDetailPanel.kt,HelmToolWindowFactory.kt}`, `plugin.xml`, `HelmBundle.properties`; `AgentListPanel.kt` is replaced by `AgentTreePanel.kt`, and its helpers (`inThisProject`, `relativeTime`, …) move to `AgentTree.kt` |
| Docs | `docs/protocol-notes.md`, `README.md`, `ide/jetbrains/README.md`, `docs/m2-follow-ups.md` (new) |

---

### Task 1: Protocol, FSM and error codes

**Files:**
- Modify: `daemon/crates/helm-protocol/src/{lib.rs,rpc.rs,payloads.rs}`, `src/bin/export-schema.rs`, `daemon/crates/helm-core/src/fsm.rs`, `daemon/crates/helm-core/src/supervisor.rs` (`SupervisorError` only)
- Regenerate: `protocol/*`

**Interfaces — Produces** (all `#[serde(rename_all = "camelCase")]`, with `JsonSchema`):

- **`enum AgentKind { Session, Subagent }`**, default `Session`.
- **`AgentSummary` gains these fields.** All are optional or defaulted, with `#[serde(default)]`, so old clients still parse:

  | Field | Type |
  |---|---|
  | `kind` | `AgentKind` |
  | `parent_agent_id` | `Option<String>` |
  | `subagent_type` | `Option<String>` |
  | `model` | `Option<String>` |
  | `tool_calls` | `u32` |
  | `current_tool` | `Option<String>` |
  | `started_at` | `Option<String>` (RFC 3339) |
  | `background` | `bool` |
  | `pausing` | `bool` |
  | `pause_deadline` | `Option<String>` |
  | `result_available` | `bool` |
  | `running_subagents` | `u32` |

- **`EventKind` gains:**
  - `SubagentStarted` = `"subagent.started"`
  - `SubagentResult` = `"subagent.result"`
  - `PauseRequested` = `"pause.requested"`
  - `PauseReleased` = `"pause.released"`
- **Payloads:**

  | Payload | Fields |
  |---|---|
  | `SubagentStartedPayload` | `parent_agent_id: String`, `session_agent_id: String`, `claude_agent_id: String`, `subagent_type: Option<String>`, `description: String`, `model: Option<String>`, `background: bool`, `tool_use_id: Option<String>`, `transcript_path: Option<String>` |
  | `SubagentResultPayload` | `text: String`, `status: String` (`"completed"`, `"stopped"` or `"failed"`) |
  | `PauseRequestedPayload` | `deadline: String` |
  | `PauseReleasedPayload` | `reason: String` (`"resumed"`, `"stopped"`, `"ceiling"` or `"ended"`) |

  `MessagePayload` gains `handback: Option<String>`, the subagent agent id of a handback turn, skipped when `None`.
- **RPC:**
  - methods `AGENT_PAUSE = "agent.pause"`, `AGENT_RESUME = "agent.resume"` (both `AgentIdParams` → `AgentStateResult`)
  - `AGENT_RESULT = "agent.result"` (`AgentIdParams` → `AgentResult { text: String, status: String, transcript_path: Option<String> }`)
  - `SESSIONS_UNCONNECTED = "sessions.unconnected"` (no params → `UnconnectedSessionsResult { sessions: Vec<UnconnectedSession { pid: u32, cwd: String, started_at: String } > }`)
  - `HOOK_WAIT = "hook.wait"` (`HookWaitParams { hold_id: String }` → `HookReportResult`)
  - `HookReportResult` gains `hold: Option<String>`.
- **Codes:**
  - `NOT_SUPPORTED_FOR_KIND = -32016`
  - `NO_RESULT = -32017`
  - matching `SupervisorError::NotSupportedForKind(AgentKind)` and `SupervisorError::NoResult(String)` in `rpc_code`.
- **FSM** allows, in addition: `(Paused, Completed | Ended | Idle)`.

- [ ] **Step 1: Write failing tests.**
  - `fsm_table` gets the three new pairs.
  - In `helm-protocol`:
    - `agent_summary_old_json_parses` deserializes an M1 `AgentSummary` JSON without the new fields, and gets `kind == Session`, `tool_calls == 0` and `parent_agent_id == None`.
    - `event_kind_names` asserts the four new wire names.
    - `hook_report_result_hold_omitted_when_none` serializes `HookReportResult{output:None,hold:None}` as `{}`.
- [ ] **Step 2: Run** `cargo test -p helm-protocol -p helm-core fsm` and `cargo test -p helm-protocol`. Expect: FAIL to compile.
- [ ] **Step 3: Add the types, variants, codes and FSM pairs.** Extend `export-schema.rs` so every new top-level type gets a schema. Regenerate.
- [ ] **Step 4: Run** `cargo test --workspace`. Run `git diff --stat protocol/generated` and confirm the Kotlin file contains `enum class AgentKind` and `class SubagentStartedPayload`. Expect: PASS, including the schema drift test.
- [ ] **Step 5: Commit** `feat(protocol): subagent fields, events, pause/result/unconnected methods`.

### Task 2: Subagent registry for terminal sessions: start, link, tool calls, result

**Files:**
- Create: `daemon/crates/helm-core/src/subagents.rs`
- Modify: `hooks.rs` (route `SubagentStart`/`SubagentStop` and hooks that carry `agent_id`), `supervisor.rs` (owns the registry; `list()` merges subagents; per-session `running_subagents`), `lib.rs`, `helm-server/src/conn.rs` (`agent.result`)
- Test: `daemon/crates/helm-core/tests/subagents.rs`, driven by `tests/fixtures/subagents/hooks-*.jsonl`

**Interfaces:**
- **Produces** in `subagents.rs`:
  - `pub const SUBAGENT_AGENT_PREFIX: &str = "sub_";`
  - `pub(crate) struct SubagentRegistry`, a field of `Supervisor`, behind the same `std::sync::Mutex` discipline as `agents`.
  - `pub(crate) fn subagent_id(claude_agent_id: &str) -> Option<String>`
  - `Supervisor::subagent_start(&self, session_agent_id: &str, payload: &Value)`
  - `Supervisor::subagent_tool(&self, session_agent_id: &str, sub_id: &str, kind: EventKind, tool: &ToolUse, response: Option<&Value>)`
  - `Supervisor::subagent_stop(&self, session_agent_id: &str, payload: &Value)`
  - `Supervisor::agent_call(&self, session_agent_id: &str, caller: Option<&str>, tool: &ToolUse)`, which records a pending Agent/Task call.
  - `Supervisor::agent_call_returned(&self, session_agent_id: &str, tool: &ToolUse, response: &Value)` (background link)
  - `pub async fn Supervisor::result(&self, agent_id: &str) -> Result<AgentResult, SupervisorError>`
- **Consumes:** Task 1 types; `ToolUse`; `TERMINAL_AGENT_PREFIX`; `crate::redact`.

**Behaviour** (spec §5.1 and §5.3):
- **Pending calls.**
  - A main-thread or subagent `PreToolUse` whose tool is `Agent`/`Task` records a pending call: `tool_use_id`, `description`, `subagent_type`, `model` and `run_in_background` from `tool_input`, and caller = the hook's `agent_id`, if any.
  - `SubagentStart` takes the pending call whose `tool_use_id` equals `toolUseId` in `<transcript_path without .jsonl>/subagents/agent-<agent_id>.meta.json`.
  - That file is read only if its canonical path is under `$HOME/.claude/projects/`. If it's absent or unreadable, the oldest pending call is taken.
  - If no call is pending, the subagent is registered with `description = meta.description` or `Subagent <7 chars>`.
- **Registration** publishes, on the subagent's id:
  1. `state Running`
  2. `subagent.started` (Task 1 payload)
  3. `parent_agent_id` = the caller's subagent id if the caller was a subagent, else the session.
- **`model`** comes from `.meta.json` `model`, else from the call's `model`, else from the session's model.
- **Background link.** `PostToolUse` of an Agent call whose `tool_response.agentId` is set marks that subagent `background = true`. If `SubagentStart` came later, the link is made by that id.
- **Tool hooks with a valid `agent_id`** are logged on the subagent, not the session:
  - `tool_call.requested`, `tool_call.completed` and `tool_call.denied`, with the same payloads `hooks.rs` builds today;
  - `tool_calls += 1` on `PreToolUse`;
  - `current_tool = "<tool_name> <summary>"` on `PreToolUse`, and cleared on `PostToolUse`. The summary is the first non-empty of `command`, `file_path`, `pattern`, `url` or `description`, cut to 80 chars and redacted.
  - The session gets `terminal_activity` as today.
- **`SubagentStop`** publishes `subagent.result {text: last_assistant_message, status: "completed"}`, then `state Completed`, and sets `result_available`. A `SubagentStop` for an unknown id registers the subagent first. The status for a stopped subagent is Task 3's.
- **Unchanged session behaviour.** The session's own `PreToolUse`/`PostToolUse` (no `agent_id`) keep today's behaviour.
- **`running_subagents`** on a session counts its non-terminal subagents.
- **`agent.result`:**
  - `AgentNotFound` if the agent is unknown;
  - `NotSupportedForKind(Session)` on a session;
  - `NoResult` before a result exists;
  - otherwise `{text, status, transcript_path}`, where the text is the stored, redacted payload. Kept in memory and also read back from the store when it isn't in memory, for example after a restart.

- [ ] **Step 1: Write failing tests** in `tests/subagents.rs`. Each replays a fixture through `hook.report` against an in-process `helmd` server, as `tests/` in `helm-core` and `helm-server` already do for hooks. Use the test helpers there.
  - `foreground_fixture_yields_three_subagents`: replaying `hooks-foreground.jsonl` (skip the `_t` key) gives `agents.list` with exactly one `kind: session` and three `kind: subagent` entries.
    - Each subagent has `parent_agent_id == session id`, a description in {`Subagent A`, `Subagent B`, `Subagent C`}, and `tool_calls` A = 3, B = 3, C = 2.
    - B and A are `completed`; C's `subagent.result.text` contains `C-1`.
    - The session's event log has no `tool_call.requested` whose args contain `echo A-`.
  - `background_fixture_marks_background`: replaying `hooks-background.jsonl` gives one subagent with `background == true`, state `completed`, and `agent.result` text `done A`.
  - `late_hook_registers_unknown_subagent` (Review Focus 2): a `PreToolUse` with `agent_id: "abc1234def"` and no prior `SubagentStart` registers `sub_abc1234def`, titled `Subagent abc1234`, with `tool_calls == 1`.
  - `parallel_identical_calls_link_by_tool_use_id` (Review Focus 3):
    - Setup: two Agent `PreToolUse` with identical `tool_input` and `tool_use_id`s `t1` and `t2`. Then `SubagentStart` for `x2`, whose temp `.meta.json` says `toolUseId: t2`, then for `x1` (meta `t1`). Point `HOME` at a temp dir.
    - Assert: `sub_x2` came from call `t2` and `sub_x1` from `t1`. Check through `subagent.started.toolUseId`.
  - `meta_outside_claude_projects_is_ignored`: a `transcript_path` pointing outside `$HOME/.claude/projects` falls back to order, and the file is not read. Assert with a meta file whose `toolUseId` would mis-link.
  - `agent_result_errors`: on a session → `-32016`; on a running subagent → `-32017`.
- [ ] **Step 2: Run** `cargo test -p helm-core --test subagents`. Expect: FAIL.
- [ ] **Step 3: Implement** `subagents.rs` and the routing in `hooks.rs::terminal_hook`. Build the hook's `agent_id` branch before the existing `match p.event`. Keep `supervisor.rs` changes to the registry field, `list()` and the `running_subagents` count. Add `agent.result` to `conn.rs`.
- [ ] **Step 4: Run** `cargo test --workspace`. Expect: PASS. The M1 hook tests must be unchanged.
- [ ] **Step 5: Commit** `feat(core): subagents of terminal sessions as agents`.

### Task 3: Holds — pause, resume and stop for subagents and sessions

**Files:**
- Create: `daemon/crates/helm-core/src/holds.rs`
- Modify:
  - `hooks.rs`: `PreToolUse` may return a hold;
  - `supervisor.rs`: `pause`, `resume`, and `stop` extended;
  - `terminal.rs`: subagent stop output;
  - `helm-server/src/conn.rs`: `agent.pause`, `agent.resume`, `hook.wait`;
  - `bins/helm/src/hook.rs`: two-phase wait;
  - `daemon/claude-plugin/hooks/hooks.json.tmpl`;
  - `SupervisorConfig`: `hold_ceiling: Duration`, default 3540 s.
- Test: `daemon/crates/helm-core/tests/holds.rs`, `daemon/bins/helm/tests/hook_hold.rs`

**Interfaces:**
- **Produces:**
  - `pub async fn Supervisor::pause(&self, agent_id: &str) -> Result<AgentState, SupervisorError>`
  - `pub async fn Supervisor::resume(&self, agent_id: &str) -> Result<AgentState, SupervisorError>`
  - `pub(crate) async fn Supervisor::hook_wait(&self, hold_id: &str, conn_closed: CancellationToken) -> HookReportResult`
  - in `holds.rs`, `HoldTable` with `hold(agent_id) -> (hold_id, Receiver<Release>)` and `release(agent_id, Release)`, where `enum Release { Resume, Stop, Ceiling, Ended }`.
- **Consumes:** the Task 2 registry; `terminal::soft_stop_output()`.

**Behaviour:**
- **`agent.pause`.**
  - On a running subagent: sets `pausing`, publishes `pause.requested {deadline: now + hold_ceiling}`, and returns `Running`.
  - On a session: it is Pause All, which applies to the session's main thread and every non-terminal subagent.
  - On a terminal agent: `AgentNotRunning`.
- **The next `PreToolUse`** of a pausing agent (matched by `agent_id`, or the main thread for a session) registers a hold:
  - state `Paused`, `pausing = false`, `pause_deadline` set;
  - `hook.report` returns `{output: None, hold: Some(hold_id)}`.
- **`helm hook`:**
  - Calls `hook.report` with the 2 s timeout as today.
  - When `hold` is set, it calls `hook.wait {holdId}` on the same connection with **no** client timeout, and prints that result's output.
  - Any error, or the connection closing, means exit 0 with no output.
- **`hook.wait` resolves:**

  | Release | Output | Events |
  |---|---|---|
  | `Resume` | `None` | `state Running`, `pause.released {resumed}` |
  | `Stop` | the subagent stop output (deny with the Global Constraints reason; the M1 soft-stop text for a session's main thread) | `state Running`, then `pause.released {stopped}`; the agent keeps `stop_requested` |
  | `Ceiling` (after `hold_ceiling`) | `None` | `pause.released {ceiling}` and `state Running` |
  | `Ended` | `None` | none |

  A `hook.wait` whose connection closes releases the hold as `Resume`, without logging `resumed`. The agent stays `pausing`, so its next tool call holds again (fail-open).
- **`agent.resume`** releases with `Resume`, or clears `pausing` if no hold has started yet. On a session it is Resume All. On an agent that isn't paused: `AgentNotRunning`.
- **`agent.stop`:**
  - On a subagent: sets its `stop_requested`. Its next `PreToolUse` is denied with the subagent stop output, logged `tool_call.denied`, and a held subagent is released with `Stop`. Its later `SubagentStop` gives `subagent.result {status: "stopped"}` and `state Killed`.
  - On a terminal session: also stops every non-terminal subagent (spec G4, "stops everything").
  - On a Helm-run session: kill, unchanged.
- **Template:**
  - `PreToolUse` timeout `3600`;
  - add `SubagentStart` and `SubagentStop` (timeout `10`);
  - `helmd` re-materializes `~/.helm/claude-plugin` on start, as today, so installed hooks pick the change up when a session restarts.
  - Ruling: no separate "outdated hooks" detection in this milestone; `helm hooks status` shows the template version as today.

- [ ] **Step 1: Write failing tests.**
  - **`tests/holds.rs`**, with an in-process server and a short `hold_ceiling` where noted:
    - `pause_then_resume`: pause `sub_x`. Its next `PreToolUse` gets `hold`, and the state is `paused`. `agent.resume` makes `hook.wait` return `{}`, the state is `running`, and the log has `pause.requested` then `pause.released{resumed}`.
    - `pause_then_stop`: `hook.wait` returns a deny whose `permissionDecisionReason` equals the Global Constraints string. The following `SubagentStop` gives `killed` and `subagent.result.status == "stopped"`.
    - `pause_released_at_ceiling` (Review Focus 4): ceiling 200 ms. `hook.wait` returns `{}` within 1 s, and the log has `pause.released{ceiling}`.
    - `pause_does_not_hold_siblings`: with `sub_a` paused, a `PreToolUse` from `sub_b` answers at once with no `hold`.
    - `pause_all_and_resume_all`: pausing the session marks the session and both subagents `pausing`; resuming clears all three.
    - `session_stop_stops_subagents`: `agent.stop` on a terminal session denies the next `PreToolUse` of the main thread and of each running subagent.
    - `closed_wait_keeps_pausing`: dropping the `hook.wait` connection leaves the subagent `pausing`, and its next `PreToolUse` holds again.
  - **`bins/helm/tests/hook_hold.rs`**:
    - `hold_fails_open_when_daemon_dies` (Review Focus 1): start `helmd --enable-fake` with a temp `HELM_HOME`, register a pause, and run `helm hook PreToolUse` with the subagent payload. While it waits, kill `helmd`. `helm hook` exits 0 with empty stdout within 1 s of the kill.
    - `no_daemon_exits_fast`: no discovery file → exit 0, empty stdout, under 500 ms.
- [ ] **Step 2: Run** `cargo test -p helm-core --test holds` and `cargo test -p helm --test hook_hold`. Expect: FAIL.
- [ ] **Step 3: Implement** `holds.rs`, the supervisor methods, `hook.wait` in `conn.rs` (its cancel comes from the connection's `conn_closed`), the two-phase `hook.rs`, and the template.
- [ ] **Step 4: Run** `cargo test --workspace`. Expect: PASS.
- [ ] **Step 5: Commit** `feat: pause, resume and stop for subagents via held PreToolUse`.

### Task 4: Lifecycle edges, approvals, handback turns, pause across restart

**Files:**
- Modify: `subagents.rs`, `hooks.rs`, `supervisor.rs` (`terminal_end`, `terminal_register_approval`, `reconcile`), `helm-store/src/lib.rs`, `bins/helmd/src/main.rs`
- Test: `daemon/crates/helm-core/tests/subagents.rs` (extend), `daemon/crates/helm-store` unit tests

**Interfaces:**
- **Produces:**
  - `helm_store::Store::unreleased_pauses(&self) -> Result<Vec<(String, String)>, StoreError>`: agent id and deadline, for agents whose latest `pause.*` event is `pause.requested` with a deadline in the future.
  - `Supervisor::restore_pauses(&self, pauses: Vec<(String, String)>)`, called in `helmd` before `reconcile`.

**Behaviour** (spec §5.3):
- **Session end** (`terminal_end`, End Session, or `reconcile` at start) ends every non-terminal child:
  - `state Ended`, reason `"session ended"`;
  - its holds are released with `Ended`;
  - `reconcile` treats `sub_` ids like `term_` ids (`Ended`, not `Failed`).
- **`Failed`:**
  - A foreground Agent call's `PostToolUse` that arrives while its subagent is still non-terminal, with no `SubagentStop`, gives `subagent.result {text: tool_output, status: "failed"}` and `state Failed`.
  - A handback `<task-notification>` whose `<status>` is not `completed` does the same, using that status's text.
- **Stale:** a 60 s sweep marks subagents `Ended`, reason `"no activity"`, per Global Constraints. The sweep task is owned by `Supervisor` and stops on `shutdown`.
- **Nested:** covered in Task 2 by the caller's `agent_id`. Add a test only.
- **Approvals.**
  - `TerminalSession.last_pre_tool` becomes a ring of the last 16 `PreToolUse`, each with its `agent_id`.
  - `terminal_register_approval` matches name and input newest-first, and registers the approval under the subagent's id when the match came from a subagent. The `Approval.agent_id` is then the subagent, so its card and badge belong to it.
  - The session's `pending` list and the IDE-first and terminal-answer logic are unchanged.
- **Handback turns.**
  - A `UserPromptSubmit` whose prompt starts with `<task-notification>` is published as `message.user` with `handback: Some(sub_<task-id>)`.
  - It does not replace the session title.
  - The plugin shows it as "Result from <description>".
- **Pause across restart.**
  - `restore_pauses` marks those agent ids `pausing`, with their deadline, before any hook arrives.
  - A subagent re-registered lazily (Task 2) after a restart inherits it.
  - A deadline in the past is ignored.

- [ ] **Step 1: Write failing tests.**
  - `session_end_ends_children_and_releases_holds` (Review Focus 5): a held `sub_a` and a running `sub_b`, then `SessionEnd`. Both are `ended`, and the pending `hook.wait` returns `{}`.
  - `foreground_post_without_stop_is_failed`
  - `handback_notification_failed_status`
  - `stale_subagent_is_ended`, with the sweep interval and staleness injected through `SupervisorConfig` (`stale_after`, `sweep_every`)
  - `nested_subagent_links_to_caller`: an Agent `PreToolUse` carrying `agent_id: "p1"`, then `SubagentStart` for `c1`, gives `sub_c1.parent_agent_id == "sub_p1"`.
  - `subagent_permission_request_belongs_to_subagent`
  - `handback_prompt_is_labelled`: the second `UserPromptSubmit` of `hooks-background.jsonl` → `message.user.handback == "sub_<id>"`, and the session title is still the first prompt.
  - Store: `unreleased_pauses_ignores_released_and_expired`.
  - `pause_survives_restart`: an in-process restart over the same database. The subagent's first `PreToolUse` after the restart gets `hold`.
- [ ] **Step 2: Run** the new tests. Expect: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `cargo test --workspace`. Expect: PASS.
- [ ] **Step 5: Commit** `feat(core): subagent endings, approvals, handback turns, pause across restart`.

### Task 5: Helm-run agents: subagents and background-aware turns

**Files:**
- Modify:
  - `bins/helm/src/hook.rs`: Helm-run agents now forward `PreToolUse`, `SubagentStart` and `SubagentStop`, plus `PostToolUse` when the payload has `agent_id`;
  - `hooks.rs::helm_agent_hook`: route these to the Task 2/3 code, with the Helm agent as the session;
  - `helm-adapters/src/claude_code/{mapper.rs,process.rs}`;
  - `supervisor.rs`: `turn_completed`, `start_idle_timer`, `finish_inner`.
- Test: `helm-adapters` mapper/process unit tests using `fixtures/subagents/stream-background.jsonl`, copied to `daemon/crates/helm-adapters/tests/fixtures/claude_code/background_subagent.jsonl`, and the fake CLI extended to emit it.

**Interfaces:**
- **Produces:**
  - `Mapper::background_tasks(&self) -> usize`, from the latest `system` `background_tasks_changed` (count of `tasks` entries without `owned_by_subagent: true`);
  - `EventSink::background_tasks(&self, n: usize)`, with a default no-op, implemented by `BusSink` to set the agent's `running_subagents` hint.
- **Consumes:** Tasks 2 and 3.

**Behaviour** (spec §5.3, "Helm-run agents with background subagents"; finding 9c):
- **`settled`** in `process.rs` now also requires `mapper.background_tasks() == 0`.
  - A `result` that arrives with nothing pending (no new replays and `acked == sent`) is a handback turn. It emits `turn.completed` answering 0 messages, and never errors.
  - Linger, and `finish_after_first_result`, start only when settled under the new rule, so `helm run`, *Done* and the idle timeout no longer close stdin while background subagents run.
- **Supervisor.**
  - `turn_completed` doesn't go `Idle → Running` on a 0-message turn.
  - `start_idle_timer` doesn't start while `running_subagents > 0`. It is started when the count drops to 0 and the agent is idle.
- **`agent.finish`** while background subagents run returns the current state and sets `finishing`. The process ends when they finish, which `process.rs` handles.
- **Speed.** The hook binary's `PreToolUse` for Helm-run agents takes the same 2 s timeout path. The extra daemon round-trip per tool call must stay under the M1 speed budget (p95 < 50 ms, measured once on this machine, with the number written into `docs/protocol-notes.md`).

- [ ] **Step 1: Write failing tests.**
  - `mapper_counts_background_tasks`: feeding `background_subagent.jsonl` line by line, the count is 1 after `background_tasks_changed` with one task and 0 after the empty one. `owned_by_subagent` tasks are not counted.
  - `handback_result_is_zero_message_turn`: driving the fake CLI with the fixture produces exactly two `turn.completed`, the second answering 0 messages, and the agent ends idle.
  - `finish_waits_for_background_subagents`: `agent.finish` sent after the first `result` doesn't close stdin until `background_tasks_changed []` (assert through the fake CLI's stdin-closed marker).
  - `helm_run_subagent_hooks_route_to_helm_agent`: hooks with `HELM_AGENT_ID=<id>` and `agent_id` register `sub_*` with `parent_agent_id == <id>`.
- [ ] **Step 2: Run** them. Expect: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `cargo test --workspace`. Expect: PASS. The M1 4b mid-turn tests must be unchanged.
- [ ] **Step 5: Commit** `feat: Helm-run agents track subagents and wait for background ones`.

### Task 6: `sessions.unconnected`

**Files:**
- Create: `daemon/crates/helm-core/src/procscan.rs`
- Modify: `supervisor.rs` (scan task while clients are connected), `conn.rs`
- Test: unit tests in `procscan.rs`

**Interfaces:**
- **Produces:**
  - `pub(crate) fn parse_ps(output: &str, me_uid: u32) -> Vec<ProcRow>`, with `ProcRow { pid, ppid, uid, started_at, comm }`;
  - `pub(crate) fn unconnected(rows: &[ProcRow], known: &HashSet<u32>, helm_children: &HashSet<u32>) -> Vec<u32>`;
  - `Supervisor::unconnected_sessions(&self) -> UnconnectedSessionsResult` (the cache).
- **Platform commands:**
  - Unix: `ps -A -o pid=,ppid=,uid=,lstart=,comm=` (`lstart` is parsed as local time). The cwd comes from `lsof -a -p <pid> -d cwd -Fn` on macOS, or `/proc/<pid>/cwd` on Linux.
  - Windows: the list is always empty.

**Behaviour:**
- A process counts when it is named `claude`, owned by the same uid, and none of these apply:
  - its pid is a reporting terminal session's pid;
  - its pid or ppid is a Helm-run agent's process (or its descendant);
  - its parent is itself a `claude`, i.e. a helper.
- **Scan** every 10 s while `approvals_capable_clients() > 0`. Each pid's cwd is looked up once and cached for that pid. Results go in the cache.
- **Exposed fields** are only pid, cwd and start time. Command lines are never read past `comm`.

- [ ] **Step 1: Write failing tests:**
  - `parse_ps_reads_rows` and `filters_other_users`, from a captured `ps` text with synthetic values;
  - `excludes_known_helpers_and_helm_children`;
  - `scan_runs_only_with_clients`, with an injected scanner fn.
- [ ] **Step 2–4: Run** (FAIL) → **implement** → **run** `cargo test --workspace` (PASS).
- [ ] **Step 5: Commit** `feat(core): list claude sessions that do not report to Helm`.

### Task 7: Daemon docs and live check

**Files:** `docs/protocol-notes.md`, `README.md`, `docs/adr/0003-claude-code-hooks-and-control.md`, `docs/m2-follow-ups.md` (create)

- [ ] **Step 1: Document** the new methods, error codes, events and hold semantics in `protocol-notes.md`, with one example `hook.report → hold → hook.wait` exchange. Add the `PreToolUse` latency measured in Task 5.
- [ ] **Step 2: Live check with real Claude Code** (consent was given for `--plugin-dir` runs). Build `helm` and `helmd`, start `helmd`, then run in a scratch dir:

  ```
  claude -p --model haiku --plugin-dir ~/.helm/claude-plugin
  ```

  with the Task 2 fixture's prompt, using a clean environment as in ADR-0003. Check:
  - three `sub_*` agents in `agents.list` (via a tiny `helm-client` test binary or `websocat`);
  - `agent.pause` on one holds it, and `agent.resume` releases it;
  - `agent.stop` on another gives `killed`;
  - `agent.result` returns text.

  Record the commands and results in `docs/m2-follow-ups.md` under "Live check".
- [ ] **Step 3: Commit** `docs: M2a protocol notes and live check`.

### Task 8: Plugin — connection and tree model

**Files:**
- Modify: `ide/jetbrains/src/main/kotlin/dev/helm/jetbrains/rpc/HelmConnection.kt`
- Create: `toolwindow/AgentTree.kt`
- Test: `src/test/kotlin/dev/helm/jetbrains/toolwindow/AgentTreeTest.kt`, extend `rpc/HelmConnectionIT.kt`

**Interfaces — Produces:**
- `HelmConnection.unconnected: StateFlow<List<UnconnectedSession>>`, polled with `sessions.unconnected` every 10 s while connected, and emptied when disconnected.
- `updateAgent` handles `subagent.started`: a placeholder with `kind = Subagent`, `parentAgentId`, `title = description`, `subagentType`, `model` and `background`. It also refreshes `toolCalls`, `currentTool` and `pausing` from `agents.list` on `state` events, with the same refresh pattern used today. `pause.*` events trigger that refresh.
- In `AgentTree.kt`:
  - `data class AgentNode(val agent: AgentSummary, val children: List<AgentNode>)`
  - `fun buildTree(agents: Collection<AgentSummary>, visible: (AgentSummary) -> Boolean): List<AgentNode>`. Roots are sessions, or subagents whose parent is unknown. Children are ordered by `startedAt`, roots by M1's `sortAgents` rank. A root is visible if it or any child is visible.
  - `fun subagentCounts(node: AgentNode): Pair<Int, Int>`, returning total and running.
  - `fun pauseLeft(a: AgentSummary, now: Instant): String?` → `Paused · {m}m left`.
  - `fun waitingText(n: Int): String`, using the Global Constraints copy.
  - Moved here from `AgentListPanel.kt`: `displayTitle`, `stateText`, `sortAgents`, `inThisProject`, `visibleAgents`, `relativeTime`.

- [ ] **Step 1: Write failing tests:**
  - `tree_groups_subagents_under_session`
  - `orphan_subagent_is_root`
  - `nested_subagent_under_its_parent`
  - `children_ordered_by_start`
  - `session_visible_if_child_in_project`
  - `waiting_text_singular_plural`
  - `pause_left_minutes`
  - `HelmConnectionIT.subagent_started_event_adds_placeholder`, against `helmd --enable-fake` plus a replayed `hook.report` fixture.
- [ ] **Step 2–4: Run** `./gradlew test` (FAIL) → **implement** → **run** (PASS).
- [ ] **Step 5: Commit** `feat(jetbrains): subagent-aware connection and tree model`.

### Task 9: Plugin — tool window tree and actions

**Files:**
- Create: `toolwindow/AgentTreePanel.kt`, which replaces `AgentListPanel.kt` (delete it)
- Modify: `AgentActions.kt`, `HelmToolWindowFactory.kt`, `HelmBundle.properties`, `plugin.xml` (actions `Helm.Pause`, `Helm.Resume`, `Helm.PauseAll`, `Helm.ResumeAll`, `Helm.ViewResult`, `Helm.OpenBoard`)
- Test: `toolwindow/AgentActionsTest.kt` (extend), `toolwindow/AgentTreePanelTest.kt`

**Behaviour** (spec §5.7):
- **The tree** uses `com.intellij.ui.treeStructure.Tree` with a `ColoredTreeCellRenderer`:
  - **session rows:** M1's row plus model and `N subagents (k running)`, or `waiting on …` when idle with running subagents;
  - **subagent rows:** a state icon, the description, the model, `currentTool` or the elapsed time from `startedAt`, and `· {toolCalls} tools`;
  - **unconnected rows:** greyed, `claude in {cwd}` plus the Global Constraints text, not selectable for actions.
- **Expansion state** is kept across refreshes, keyed by agent id. Selection keeps M1's `select(agentId)` contract.
- **`AgentActions.available`** adds:

  | Kind | State | Adds |
  |---|---|---|
  | Subagent | running, not pausing | `Pause` |
  | Subagent | paused or pausing | `Resume` |
  | Subagent | running or paused | `Stop` |
  | Subagent | `resultAvailable` | `ViewResult` |
  | Session | — | `PauseAll`/`ResumeAll` (`ResumeAll` when any child or the session is paused or pausing) |

  Subagents never get `Send`, `EndSession`, `TakeOver`, `Done` or `RemoveWorktree`.
- **Toolbar** gets `Open as Board` and the right-click menu gets the same actions. Errors use M1's `AgentActions.describe`, with new texts for `-32016` and `-32017`.

- [ ] **Step 1: Write failing tests:**
  - `subagent_actions_by_state`, as a table test over the rows above;
  - `session_never_gets_view_result`;
  - `tree_keeps_expansion_on_refresh`;
  - `unconnected_rows_have_no_actions`.
- [ ] **Step 2–4: Run** `./gradlew test` (FAIL) → **implement** → **run** (PASS). Also run `./gradlew build`.
- [ ] **Step 5: Commit** `feat(jetbrains): agent tree with subagents, pause/resume/stop`.

### Task 10: Plugin — detail pane for subagents and the result view

**Files:**
- Create: `toolwindow/ResultView.kt`
- Modify: `AgentDetailPanel.kt`
- Test: `toolwindow/ResultViewTest.kt`, `AgentDetailPanelTest.kt` (extend or create)

**Behaviour:**
- **Subagent header:** description; `{subagentType} · {model}`; `{toolCalls} tool calls · {elapsed}`; and `Pausing…` or `Paused · {m}m left` when relevant. There is no message box for subagents.
- **Live output** uses M1's `OutputView` on the subagent's own events.
- **When `resultAvailable`,** a `ResultView` above the output shows the `agent.result` text with `Copy` and `Open in Editor`. *Open in Editor* opens a read-only `LightVirtualFile` named `<description>.md` (sanitized to `[A-Za-z0-9 ._-]`, 60 chars max).
- **Markdown** is rendered with the platform's bundled JetBrains markdown library (`org.intellij.markdown`) if it is visible to plugins on IC-251. Otherwise it is shown as monospace plain text. Check once, and record which in `ide/jetbrains/README.md`.
- **Session events** labelled `handback` show as `Result from <description>`.

- [ ] **Step 1: Write failing tests:**
  - `result_view_copy_puts_text_on_clipboard`
  - `open_in_editor_file_is_read_only_md`
  - `sanitized_file_name`
  - `subagent_header_text`
  - `handback_line_label`
- [ ] **Step 2–4: Run** (FAIL) → **implement** → **run** `./gradlew test` (PASS).
- [ ] **Step 5: Commit** `feat(jetbrains): subagent detail and result view`.

### Task 11: Plugin — the board

**Files:**
- Create: `board/BoardFile.kt` (a `LightVirtualFile` subclass, one per project, named `Helm Board`), `board/BoardEditorProvider.kt` (a `FileEditorProvider`, `DumbAware`, registered in `plugin.xml`), `board/BoardPanel.kt`, `board/AgentCard.kt`
- Modify: `plugin.xml`, `HelmBundle.properties`, and `Helm.OpenBoard`'s action class
- Test: `board/BoardPanelTest.kt`, `board/AgentCardTest.kt`

**Behaviour** (spec §5.7, with the sketch there):
- **Sections.** One section per root from `buildTree`, using the same visibility rule as the tool window. Each section header shows the title, `(Origin, model)`, the state text with the `waiting on …` count, and `Pause All`/`Resume All`.
- **Cards** in a wrapping grid, with a minimum card width of 260 px (scaled). Each card shows:
  - the state icon and description;
  - `{model} · {elapsed} · {toolCalls} tools`, or `Paused · {m}m left`;
  - one line: `▸ {currentTool}`, or `▸ held before: {currentTool}` while paused, or the first line of the result when done;
  - the buttons from `AgentActions.available` (`Pause`/`Resume`, `Stop`, `Open`, `Result`, `Copy`);
  - an approval badge `⚠ {n}` when `pendingApprovals > 0`.
- **Nested subagents** appear as cards in their root's section, with `↳ {parent description}` under the title.
- **Finished sections** collapse to one line, expandable. Unconnected sessions are listed at the bottom, greyed, with the Global Constraints text.
- **Detail.** *Open* shows the agent in an `AgentDetailPanel` on the right of the board, in a `OnePixelSplitter` with proportion `0.6` stored under the key `Helm.Board.Splitter`. The approval cards there work as in the tool window.
- **Updates.** Collect `connection.agents` and `connection.unconnected`, conflated to at most one rebuild per 250 ms on the EDT. Reuse a card component when its agent id is unchanged, and update it in place.

- [ ] **Step 1: Write failing tests:**
  - `board_sections_follow_tree`
  - `card_line_running_paused_done`
  - `card_buttons_match_actions`
  - `finished_section_collapses`
  - `card_reused_across_updates` (same component instance for the same id)
  - `open_board_twice_reuses_one_tab`
- [ ] **Step 2–4: Run** (FAIL) → **implement** → **run** `./gradlew test` (PASS).
- [ ] **Step 5: Commit** `feat(jetbrains): Open as Board`.

### Task 12: Plugin docs, verification and zip

**Files:** `ide/jetbrains/README.md`, `README.md`, `docs/m2-follow-ups.md`

- [ ] **Step 1: Update the docs.** The READMEs get the tree, board, pause, stop and result features, and a manual smoke list copied from spec §5.10 (items 1–4 of the trimmed list).
- [ ] **Step 2: Verify.** Run `./gradlew build test verifyPlugin`. Expect: BUILD SUCCESSFUL, and the verifier reports `Compatible` for IC-251 and the local Android Studio, with no new deprecation classes beyond M1's `GeneratedSerializer` ones.
- [ ] **Step 3: Build the plugin.** Run `./gradlew buildPlugin` and copy `build/distributions/helm-jetbrains-*.zip` to `~/Downloads/`.
- [ ] **Step 4: Commit** `docs(jetbrains): M2a subagent control room`.
