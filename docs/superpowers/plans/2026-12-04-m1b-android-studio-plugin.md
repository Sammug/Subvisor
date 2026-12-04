# M1b — Android Studio plugin — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Build a Kotlin plugin for Android Studio (and IntelliJ) that connects to `helmd`, lists and steers every local Claude Code agent (Helm-run and terminal sessions), shows approvals with the native diff viewer, and starts agents from the editor.

**Architecture:**
- **Thin plugin:**
  - One application service owns a WebSocket to `helmd` (JSON-RPC, generated protocol types) and exposes `StateFlow`s.
  - The UI (status bar, tool window, approval cards, actions) only renders those flows and sends requests.
  - All logic lives in the daemon (M1a).

**Tech Stack:**
- Kotlin and JDK 21. The JBR bundled with Android Studio at `/Applications/Android Studio.app/Contents/jbr/Contents/Home` works.
- IntelliJ Platform Gradle Plugin 2.x and the Gradle wrapper.
- `java.net.http.WebSocket`, from the JDK.
- `kotlinx.serialization` and coroutines as provided by the platform.
- The generated `protocol/generated/kotlin/HelmProtocol.kt`.

**Spec:**
- `docs/superpowers/specs/2026-12-02-android-studio-claude-orchestration-design.md` §2 (G1–G9) and §5.8
- `docs/adr/0003-claude-code-hooks-and-control.md`
- `docs/superpowers/plans/2026-12-04-m1a-daemon-orchestration.md`, Task 1 (exact protocol names) and Task 9 (`helm hooks status --json` shape)

## Global Constraints

- **Location:** the plugin lives in `ide/jetbrains/`. Plugin id `dev.helm.jetbrains`, name `Helm`, package `dev.helm.jetbrains`.
- **Supported IDEs:** `sinceBuild = "251"`, `untilBuild = "253.*"`. Compile against IntelliJ IDEA Community 2025.1. `runIde` targets the local Android Studio (`/Applications/Android Studio.app`).
- **Dependencies:** only `com.intellij.modules.platform` and the bundled `Git4Idea` plugin (optional dependency via `<depends optional="true" config-file="helm-git.xml">Git4Idea</depends>`; without Git the branch is just omitted).
- **Generated types:** the protocol types come from `protocol/generated/kotlin/HelmProtocol.kt`, added as a source dir. Never hand-edit or copy it. If it doesn't compile, fix the Rust types or `protocol/scripts/gen.sh` (then regenerate) in the same task, and record why.
- **Bundling:**
  - Do not bundle `kotlinx-coroutines` or the Kotlin stdlib. Use the platform's (`compileOnly`, `kotlin.stdlib.default.dependency=false`).
  - Bundle `kotlinx-serialization-json` only if the platform's copy isn't visible to plugins. Check it once and record the result in the README.
  - WebSocket: `java.net.http.HttpClient.newWebSocketBuilder()`. No Ktor or OkHttp.
- **EDT discipline:** no network, process or file I/O on the EDT. Use `ApplicationManager.getApplication().executeOnPooledThread` or a service `CoroutineScope` (injected by the platform), and `withContext(Dispatchers.EDT)` only for UI updates.
- **Discovery file:** `~/.helm/daemon.json`, overridable by env `HELM_HOME` (same as the daemon). It holds `port`, `token`, `pid`, `version`. Read the token on each connect and never store it.
- **Connection rules:**
  - Send `Host: 127.0.0.1:<port>` and `Authorization: Bearer <token>`, and no `Origin` header. Check this against `daemon/crates/helm-server/src/auth.rs`.
  - `session.hello { client: "helm-jetbrains/<version>", protocol: 1, approvals: true }`.
  - Reconnect with backoff 1 s, doubling, capped at 30 s.
- **Copy:**
  - Status-bar states: `Helm: Stopped`, `Helm: Starting…`, `Helm: Running`, and `Helm: Running · N agents · M approvals` when either count is > 0.
  - Approval timeout setting label: `Wait for an IDE answer before showing the terminal prompt (seconds, 0 = off)`.
  - Queued-message hint: `Queued — delivered when the agent finishes its current step`.
- **Settings defaults:**
  - `helmd` path empty (look up `PATH`)
  - start automatically on project open: off
  - default model: empty (Claude Code's default)
  - show terminal sessions from all projects: off
  - The terminal approval timeout is the daemon setting `settings.get/set`, default 30.
- **Build commands:** `./gradlew build`, `./gradlew test`, `./gradlew verifyPlugin`, `./gradlew runIde`. These must pass before each commit, with `JAVA_HOME` set to the JBR path above when there is no system JDK 21. `verifyPlugin` runs against IC-251 and the local Android Studio 253.
- **Tests:** no real `claude`. Integration tests use `daemon/target/debug/helmd --enable-fake` (build it first with `cargo build -p helmd -p helm`).

## Review Focus

1. **The daemon restarts while the tool window is open.** The plugin reconnects without user action and re-syncs `agents.list`/`approvals.list`. No duplicated output lines after resubscribing with `afterSeq = lastSeq`. Test: `reconnect_resyncs_without_duplicates` (Task 2).
2. **An approval for a file whose `old_string` no longer matches** (the user edited the file meanwhile). The card shows the raw input with "could not preview" instead of a wrong diff or an exception. Test: `edit_preview_old_string_missing` (Task 5).
3. **An approval resolved elsewhere** (another IDE window, the terminal, a timeout). The card disappears and its buttons can't send a stale answer. An `APPROVAL_RESOLVED` reply is shown as "Already answered", not as an error balloon. Test: `resolved_elsewhere_removes_card` (Task 5).
4. **`Send to Helm` in a file outside any git repo, with worktree checked.** A clear message ("Not a git repository — run without a worktree?") rather than a stack trace. Test: `dispatch_not_a_repo_offers_retry_without_worktree` (Task 6).
5. **Many agents or a very long output.** The tool window keeps at most 5,000 rendered lines per agent (older ones are dropped with a "… earlier output hidden" marker) and stays responsive. Test: `output_buffer_caps_lines` (Task 4).

---

### Task 1: Gradle project and compiled protocol types

**Files:**
- Create:
  - `ide/jetbrains/{settings.gradle.kts,build.gradle.kts,gradle.properties}`
  - the Gradle wrapper
  - `ide/jetbrains/src/main/resources/META-INF/{plugin.xml,helm-git.xml}`
  - `ide/jetbrains/src/main/kotlin/dev/helm/jetbrains/HelmBundle.kt`
  - `ide/jetbrains/src/test/kotlin/dev/helm/jetbrains/ProtocolTest.kt`
- Modify: `.github/workflows/ci.yml` (job `plugin`: build, test and `verifyPlugin` on ubuntu with JDK 21), `.vscode/tasks.json` (`plugin: runIde`, `plugin: build`)

**Interfaces — Produces:**
- The Gradle project compiles `protocol/generated/kotlin` as an extra source dir.
- `Json` config object: `dev.helm.jetbrains.rpc.HelmJson.json = Json { ignoreUnknownKeys = true; explicitNulls = false; encodeDefaults = true }`.

- [ ] **Step 1: Write a failing test** `ProtocolTest`. Decode each `protocol/fixtures/*.json` into its generated type and re-encode it. The JSON must be equal ignoring key order (fixtures are named after the type; follow the Rust round-trip test's mapping).
- [ ] **Step 2: Run** `./gradlew test`. Expect: FAIL (no build yet), then compile errors to work through.
- [ ] **Step 3: Implement the build.**
  - Use the newest IntelliJ Platform Gradle Plugin 2.x and the Gradle version it requires. Record both in `gradle.properties` comments.
  - Fix generated-code compile issues at the source (Global Constraints).
- [ ] **Step 4: Run** `./gradlew build test verifyPlugin`. Expect: PASS, with a verifier report free of compatibility problems for 251 and 253.
- [ ] **Step 5: Commit** `feat(jetbrains): plugin project with generated protocol types`.

---

### Task 2: `HelmConnection` service

**Files:**
- Create in `ide/jetbrains/src/main/kotlin/dev/helm/jetbrains/rpc/`:
  - `Discovery.kt`
  - `RpcClient.kt`
  - `HelmConnection.kt`
- Tests: `ide/jetbrains/src/test/kotlin/dev/helm/jetbrains/rpc/{DiscoveryTest,HelmConnectionIT}.kt`

**Interfaces — Produces:**
- `object Discovery { fun helmHome(): Path; fun read(): DaemonInfo? }`. It returns `null` when the file is missing or unparsable.
- `class RpcClient(info: DaemonInfo, scope: CoroutineScope)`:
  - `suspend fun <P, R> request(method: String, params: P, ps: KSerializer<P>, rs: KSerializer<R>): R` throws `RpcException(code: Int, message: String, data: JsonElement?)`
  - `val events: SharedFlow<Event>`
  - `val closed: Deferred<Throwable?>`
  - `fun close()`
  - Numeric ids, concurrent requests, a 30 s default timeout except where the caller passes another.
- `@Service(Service.Level.APP) class HelmConnection(scope: CoroutineScope)`:
  - `val state: StateFlow<ConnState>`, with `sealed interface ConnState { Stopped; Connecting; Connected(info: DaemonInfo, approvalsAvailable: Boolean) }`
  - `val agents: StateFlow<Map<String, AgentSummary>>`
  - `val approvals: StateFlow<Map<String, Approval>>`
  - `fun events(agentId: String): Flow<Event>` (replay from the store via `events.subscribe { agentId, afterSeq: 0 }` on a separate RPC connection per opened agent, cancelled with the collector)
  - `suspend fun <P,R> call(...)` (delegates to the live client and throws `NotConnected`)
  - `fun connectNow()`
  - **Sync algorithm on connect:**
    1. `hello`
    2. `settings.get` (approvalsAvailable)
    3. `agents.list` → set `agents` and remember `lastSeq`
    4. `approvals.list`
    5. `events.subscribe { afterSeq: lastSeq }`
    6. Then fold events into `agents`/`approvals`:
       - `session.started` upserts a summary.
       - `state` updates the state.
       - `approval.requested` adds.
       - `approval.resolved` removes.
       - Any event updates `lastActivity`.
  - **Polling:** while `Stopped`, poll `Discovery.read()` every 2 s and connect when a file appears.

- [ ] **Step 1: Write failing tests**
  - `DiscoveryTest`: missing file → `null`; valid file → fields; `HELM_HOME` honoured (inject via a constructor parameter, not real env).
  - `HelmConnectionIT` (real `helmd --enable-fake` with a temp `HELM_HOME`):
    - `connects_and_lists_agents`: dispatch a fake agent via `RpcClient`; the agent appears in `agents` within 2 s.
    - `reconnect_resyncs_without_duplicates`: kill helmd, restart it on the same `HELM_HOME`, reconnect. `agents` contains the agent once, and `events(agentId)` collected across the restart has strictly increasing seqs.
    - `approval_flow_updates_state`: run `helm hook PermissionRequest` with `HELM_AGENT_ID` and a synthetic payload (as in M1a Task 5). It appears in `approvals`. Respond via `call("approval.respond")`, and it disappears.
- [ ] **Step 2: Run** `./gradlew test`. Expect: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `./gradlew test`. Expect: PASS.
- [ ] **Step 5: Commit** `feat(jetbrains): daemon connection service`.

---

### Task 3: Daemon lifecycle, status bar and settings

**Files:**
- Create in `ide/jetbrains/src/main/kotlin/dev/helm/jetbrains/`:
  - `daemon/DaemonLauncher.kt`
  - `ui/HelmStatusBarWidgetFactory.kt`
  - `settings/{HelmSettings.kt,HelmConfigurable.kt}`
- Modify: `plugin.xml`
- Tests: `DaemonLauncherTest.kt`, `HelmSettingsTest.kt`

**Interfaces — Produces:**
- `@Service(APP) class DaemonLauncher`:
  - `suspend fun start(): Result<Unit>`
    - resolves `helmd` from the settings path or `PATH`;
    - spawns it detached with `GeneralCommandLine` (stdout and stderr appended to `~/.helm/helmd.log`);
    - waits up to 10 s for `Discovery.read()`;
    - on timeout, fails with a message that includes the log path.
  - `suspend fun stop(confirmIfAgents: Boolean)`: SIGTERM to `info.pid` via `ProcessHandle.of(pid)`, after a confirm dialog if any agent is non-terminal.
- `HelmSettings` (`PersistentStateComponent`, APP level): `helmdPath: String`, `autoStart: Boolean`, `defaultModel: String`, `showAllProjects: Boolean`.
  - The configurable page also edits the daemon's `terminalApprovalTimeoutSecs` through `settings.get/set`. Disable it with a "Start Helm to change" note when disconnected.
- **Status-bar widget:**
  - text per the Global Constraints copy;
  - on click, a popup menu: Start Helm / Stop Helm / Open Helm / Connect terminal sessions… / Disconnect terminal sessions (the last two are wired in Task 7);
  - Tools menu group `Tools → Helm` with the same actions.
- `ProjectActivity` on startup: if `autoStart` and the daemon isn't running, start it. Otherwise do nothing (PLAN.md §3.4).

- [ ] **Step 1: Write failing tests**
  - `start_waits_for_discovery`: a fake `helmd` script writes the discovery file after 1 s. `start()` succeeds.
  - `start_times_out_with_log_path`: the script never writes it. The failure message contains `helmd.log`. Use a 1 s timeout via an internal parameter.
  - `settings_roundtrip`.
- [ ] **Step 2: Run** `./gradlew test`. Expect: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `./gradlew test`, then manual `./gradlew runIde`: the status bar shows `Helm: Stopped`, Start brings it to `Helm: Running`, and Stop returns it to `Stopped`. Expect: PASS.
- [ ] **Step 5: Commit** `feat(jetbrains): start/stop daemon, status bar, settings`.

---

### Task 4: Tool window: agent list, output, messages, actions

**Files:**
- Create in `ide/jetbrains/src/main/kotlin/dev/helm/jetbrains/toolwindow/`:
  - `HelmToolWindowFactory.kt`
  - `AgentListPanel.kt`
  - `AgentDetailPanel.kt`
  - `OutputModel.kt`
  - `AgentActions.kt`
- Tests: `OutputModelTest.kt`, `AgentActionsTest.kt`

**Interfaces — Produces:**
- **`class OutputModel(maxLines: Int = 5000)`:**
  - `fun apply(e: Event)`, `val lines: List<OutputLine>`
  - `sealed OutputLine { Text(String); Tool(name, summary, status); User(String); Notice(String) }`
  - It coalesces consecutive `message.delta` into one `Text`.
  - `tool_call.requested` and `tool_call.completed` with the same id update one `Tool` line.
  - `message.user`/`message.injected` → `User`.
  - `state`/`session.ended`/`approval.*` → `Notice`.
  - Over `maxLines`, drop the oldest and keep one leading `Notice("… earlier output hidden")`.
- **`object AgentActions`** — `fun available(s: AgentSummary): Set<Action>`, where `enum Action { Stop, EndSession, TakeOver, Done, RemoveWorktree, Send }`:
  - `Send`: any non-terminal agent.
  - `Stop`:
    - Helm-run in `running|awaitingApproval|idle`
    - Terminal in `running|awaitingApproval` with `hasPid`
  - `EndSession`, `TakeOver`: Terminal and not ended, with `hasPid`.
  - `Done`: Helm-run in `idle`.
  - `RemoveWorktree`: Helm-run, terminal state, `worktreePath != null`.
- **List:** sorted with awaiting-approval first, then running, then idle, then by `lastActivity` descending.
  - The filter shows only this project unless `showAllProjects`. "This project" means `repoRoot` or `cwd` is under `project.basePath`.
  - Row: state icon, title, origin badge `Helm`/`Term`, state text (`approval (N)`), relative time.
- **Detail:**
  - header: title, cwd, branch/worktree;
  - an output view (a `JBList` or read-only editor over `OutputModel`) that auto-scrolls when at the bottom;
  - a message field;
  - buttons per `AgentActions.available`.
- **Send behavior:**
  - On a terminal agent, Send shows the queued hint after `delivered == Queued`.
  - Take over opens a confirm dialog ("This ends the session in your terminal and continues it in Helm."), with an optional message, then selects the new agent.
  - End session and Remove worktree confirm first. Remove worktree on `WORKTREE_ERROR` with `changedFiles` shows them and offers "Remove anyway" (`force: true`).

- [ ] **Step 1: Write failing tests**
  - `output_coalesces_deltas`
  - `output_tool_line_updates_on_completion`
  - `output_buffer_caps_lines` (6,000 deltas separated by tool calls → `lines.size <= 5000`, and the first line is the hidden marker)
  - `actions_matrix` (one assertion per rule above)
- [ ] **Step 2: Run** `./gradlew test`. Expect: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `./gradlew test`, then `runIde` against `helmd --enable-fake`: dispatch with `helm run`, and the agent shows up with live output. Expect: PASS.
- [ ] **Step 5: Commit** `feat(jetbrains): Helm tool window`.

---

### Task 5: Approvals: cards, native diff, notifications

**Files:**
- Create in `ide/jetbrains/src/main/kotlin/dev/helm/jetbrains/approvals/`:
  - `EditPreview.kt`
  - `ApprovalCard.kt`
  - `ApprovalNotifier.kt`
- Modify: `AgentDetailPanel.kt`, `plugin.xml` (notification group `Helm approvals`)
- Tests: `EditPreviewTest.kt`, `ApprovalCardTest.kt`

**Interfaces — Produces:**
- `object EditPreview { fun proposed(toolName: String, input: JsonObject, current: String?): PreviewResult }`, where `sealed PreviewResult { Diff(before: String, after: String, path: String); Raw(reason: String) }`:
  - `Edit`: replace `old_string` with `new_string` (all occurrences if `replace_all`, else the first). Missing `old_string` → `Raw("could not preview: text to replace not found")`.
  - `MultiEdit`: apply `edits[]` in order. The first failure → `Raw`.
  - `Write`: `Diff(current ?: "", content)`.
  - Anything else → `Raw("")`.
  - `current` is read from VFS/disk off the EDT.
- **`ApprovalCard`:**
  - tool name, file path or command (`Bash` → `input.command` plus `input.description`), agent title;
  - buttons *View diff* (only for `Diff`; opens `DiffManager.getInstance().showDiff(project, SimpleDiffRequest(...))` with titles "Current" / "Proposed by <agent title>"), *Approve*, *Reject…* (asks for an optional reason).
  - Sends `approval.respond`.
  - Buttons disable after the click.
  - `RpcException(code = -32008)` → the card shows "Already answered" and is removed.
- **`ApprovalNotifier`:** on a new approval whose agent isn't currently visible in an open Helm tool window, post a balloon in group `Helm approvals` with actions *Review* (opens the tool window on that agent) and *Approve*.
- **After `tool_call.completed`** for an edit tool, refresh the file via `VfsUtil.markDirtyAndRefresh(true, false, false, file)`.

- [ ] **Step 1: Write failing tests**
  - `edit_preview_replaces_first`
  - `edit_preview_replace_all`
  - `edit_preview_old_string_missing`
  - `multiedit_applies_in_order`
  - `write_against_missing_file`
  - `resolved_elsewhere_removes_card` (feed `approval.resolved` into the connection fold: the card model is gone, and a click after that is a no-op)
- [ ] **Step 2: Run** `./gradlew test`. Expect: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `./gradlew test`, then `runIde` with fake helmd and a synthetic `helm hook PermissionRequest`: the card appears, View diff opens the diff viewer, and Approve makes the hook print allow. Expect: PASS.
- [ ] **Step 5: Commit** `feat(jetbrains): approvals with native diff`.

---

### Task 6: *Send to Helm…*

**Files:**
- Create in `ide/jetbrains/src/main/kotlin/dev/helm/jetbrains/dispatch/`:
  - `SendToHelmAction.kt`
  - `ContextCollector.kt`
  - `DispatchDialog.kt`
  - `GitBranch.kt` (in the `helm-git.xml` optional part)
- Modify: `plugin.xml`
- Tests: `ContextCollectorTest.kt` (`BasePlatformTestCase`), `DispatchDialogTest.kt`

**Interfaces — Produces:**
- **The action** is registered in `EditorPopupMenu`, `ProjectViewPopupMenu` and `ProblemsView.ToolWindow.TreePopup`, text `Send to Helm…`.
- `object ContextCollector { fun collect(project, editor: Editor?, file: VirtualFile?, problem: Problem?): DispatchContext }`:
  - `file` is the path relative to the project base.
  - `selection` is 1-based lines plus text, only when non-empty.
  - `diagnostics`: for the file, from `DaemonCodeAnalyzerImpl.getHighlights(document, HighlightSeverity.WARNING, project)`. Up to 50 entries, `severity` is `"error"`/`"warning"`, `line` is 1-based.
  - `branch`: from Git4Idea when available.
  - It runs in a read action off the EDT.
- **`DispatchDialog`** has:
  - an instruction text area (required)
  - a model field (default from settings)
  - an "Isolate in a git worktree" checkbox
- **The checkbox default** is on iff `agents` contains a Helm-run, non-terminal agent whose `repoRoot` equals this project's repo root (design §5.7).
- **Dispatch:** `task.dispatch { prompt: instruction, cwd: project.basePath, model?, context, worktree }`.
  - `NOT_A_REPO` → a dialog "Not a git repository — run without a worktree?" that retries with `worktree = false`.
  - On success, open the tool window on the new agent.
- **When the daemon is stopped,** the action first asks "Helm isn't running — start it now?" (PLAN.md §3.4).

- [ ] **Step 1: Write failing tests**
  - `collects_selection_lines` (a 3-line selection in a test file → `startLine`/`endLine`/`text`)
  - `collects_error_diagnostics` (a Java/Kotlin test file with a deliberate error → at least one `"error"` entry with the right line)
  - `worktree_default_on_when_other_agent_active` / `..._off_when_none`
  - `dispatch_not_a_repo_offers_retry_without_worktree` (RPC fake raises `-32013`; the retry is sent with `worktree=false`)
- [ ] **Step 2: Run** `./gradlew test`. Expect: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `./gradlew test`. Expect: PASS.
- [ ] **Step 5: Commit** `feat(jetbrains): Send to Helm with IDE context`.

---

### Task 7: Terminal-session hooks UI, README, and the M1b exit check

**Files:**
- Create: `ide/jetbrains/src/main/kotlin/dev/helm/jetbrains/hooks/HooksManager.kt`
- Modify: the status-bar menu and Tools actions (Task 3), `ide/jetbrains/README.md` (new), root `README.md` (Layout table, Colleague setup → "Android Studio")
- Tests: `HooksManagerTest.kt`

**Interfaces — Produces:**
- `@Service(APP) class HooksManager`:
  - `suspend fun status(): HooksStatus?` (runs `helm hooks status --json`; parses `{installed, helmPathOk, blockedByPolicy}`; `helm` is resolved next to `helmd` or from `PATH`; `null` if `helm` is missing)
  - `suspend fun install(): Result<String>`, `suspend fun uninstall(): Result<String>` (run the commands and return stdout, or on failure the printed manual commands)
- **Menu entries:**
  - *Connect terminal sessions…*: shows what it does ("Installs a small Claude Code plugin that reports your terminal sessions to Helm. Uninstall any time.") and runs `install`. On failure it shows the manual commands with a Copy button.
  - *Disconnect terminal sessions*.
  - If `blockedByPolicy != null`, the entry is disabled with the tooltip "Blocked by your organization's Claude Code policy: <setting>".
  - If `helmPathOk == false`, the entry reads *Repair terminal-session hooks*.
- **Tool-window empty state** when hooks aren't installed: one line, "Terminal sessions aren't connected. Connect…".

- [ ] **Step 1: Write failing tests**
  - `parses_status_json`
  - `install_failure_returns_manual_commands` (a fake `helm` script exits 1 and prints commands)
- [ ] **Step 2: Run** `./gradlew test`. Expect: FAIL.
- [ ] **Step 3: Implement. Write the plugin README:** build, `runIde`, install from disk (`build/distributions/*.zip` → Settings → Plugins → Install from Disk), and the platform-bundled serialization finding from Task 1.
- [ ] **Step 4: Run** `./gradlew build test verifyPlugin`. Expect: PASS.
- [ ] **Step 5: Commit** `feat(jetbrains): connect terminal sessions; docs`.

**M1b exit check (controller only, with the developer's consent, real `claude`, in `runIde` with Android Studio):** the manual smoke test from design §5.11:
1. A terminal session appears.
2. A terminal edit is approved in the IDE (the diff is shown).
3. A queued message is delivered.
4. Take over works.
5. *Send to Helm* starts a Helm-run agent in a worktree, which is then approved, messaged and marked Done.
6. Stopping `helmd` mid-approval falls back to the terminal prompt.
