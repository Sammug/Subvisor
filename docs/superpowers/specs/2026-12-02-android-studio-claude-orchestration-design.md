# Android Studio orchestration of local Claude Code agents: design

- **Date:** 2026-12-02
- **Status:** Approved 2026-12-04 (IDE-first approvals for terminal sessions)
- **Builds on:** M0 walking skeleton (branch `m0-walking-skeleton`): `helmd`, the `helm` CLI, the Claude Code adapter, the SQLite event log and the generated Kotlin/TS protocol types.
- **Spec authority:** PLAN.md. This document narrows PLAN.md Phase 1 and pulls parts of M2 and M4 forward. Where it differs from PLAN.md, it says so.

## 1. Intent

The developer works in Android Studio and runs several Claude Code agents on their machine at once. Some are started from Helm; others are ordinary `claude` sessions the developer started in a terminal. They want to see and steer all of them from one place inside the IDE instead of juggling terminals:

- what each agent is doing
- approving or rejecting its edits and commands
- sending it messages
- stopping it
- starting new agents from code and errors in the editor

Other agents (Gemini CLI, Codex, cloud APIs) come later. The first user is the developer; colleagues on company Claude seats follow once their Claude admin or Legal has confirmed that wrapping Claude Code is allowed (a prerequisite for rollout, not for building).

"Usable" means it is reliable enough for daily work, not that every PLAN.md feature exists.

## 2. Goals

**G1. Daemon connection from the IDE.**
- The plugin finds a running `helmd` through `~/.helm/daemon.json` and connects.
- A status-bar widget shows *Stopped / Starting… / Running (N agents, M awaiting approval)*.
- *Start Helm* and *Stop Helm* work as in PLAN.md §3.4, manual by default.
- `helmd` is found from a plugin setting (path), else `PATH`. Bundling it in the plugin zip is a non-goal.

**G2. One list of all Claude agents.** A Helm tool window lists:
- **Helm-run agents,** started by Helm: full control.
- **Terminal sessions,** started by the developer: observed through hooks.

Each row shows:
- the title (the first prompt, truncated)
- the project and working directory
- the origin (Helm or Terminal)
- the state
- the time of the last activity
- tokens and cost, when the stream reports them

Selecting a row shows its live output: assistant text, tool calls and results, approvals and state changes. A message box and the actions for that agent (Stop, Take over, Done) sit below the output.

**G3. Start an agent from the editor.** *Send to Helm…* appears on the editor context menu, the Project view and the Problems view. A popup asks for the instruction and offers the model and an "isolate in a worktree" option. The agent receives:
- the instruction
- the file path
- the selection with line numbers
- the file's current errors and warnings
- the git branch
- the project root as its working directory

**G4. Approvals in the IDE, for both kinds of agent.** When an agent asks permission (Claude Code's own permission prompt), Helm shows an approval card:
- **File edits** (`Edit`, `MultiEdit`, `Write`, `NotebookEdit` where practical) open in the native diff viewer: current content against proposed content.
- **Commands** (`Bash`) show the command and its description.
- **Other tools** show the tool name and its input.

The developer chooses **Approve** or **Reject**, with an optional reason that goes back to the agent. The first answer wins across all connected IDE windows. Fallbacks are in §5.4.

There is no CLI approve command this round (my call).

**G5. Messaging.**
- **Helm-run agents:** a message can be sent at any time and is delivered as the next user message.
- **Terminal sessions:** the message is queued and delivered when the session's current turn ends. The UI shows "queued, delivered when the agent finishes its current step".

**G6. Stop.**
- **Helm-run agents:** the existing kill (SIGINT, then SIGKILL to the process group).
- **Terminal sessions:** a soft stop. Helm refuses the agent's next tool call and tells it to end its turn now. A tool call that's already running finishes first. A separate **End session** action closes the terminal session entirely (ADR-0003 #5, #5c).

**G7. Take over a terminal session.** After a confirmation dialog, Helm ends the terminal session and continues the same conversation as a Helm-run agent (Claude Code resume by session id) in the same directory, optionally with a message. From then on it has full control. The terminal shows that the session ended.

**G8. Worktree isolation for Helm-run agents.** This is optional per dispatch.
- With it on, the agent runs in its own git worktree on its own branch, so parallel agents don't overwrite each other.
- The tool window shows the branch.
- *Remove worktree* is available once the agent is finished. It keeps the branch.
- Merging stays with the developer's normal git tools.

**G9. Hook management.**
- `helm hooks install | uninstall | status` exists.
- The plugin offers the same as *Connect terminal sessions* and *Disconnect*.
- The status shows whether the hooks are installed and whether an admin policy blocks them.

## 3. Non-goals (this round)

- Agents other than Claude Code.
- The web UI.
- Gradle and test triggers (`ide.run_gradle_task` and the like).
- Pause and resume.
- Checkpoints and rewind.
- Budgets and loop breakers.
- An MCP gateway.
- Skills.
- *Edit then approve,* where the developer changes the proposed edit before approving.
- Reading Claude Code transcript files. Hooks are the only source for terminal sessions, because the transcript format is officially internal.
- Bundling, codesigning or notarizing `helmd` in the plugin.
- Windows support for hooks and terminal sessions. Windows stays experimental, as in M0.
- Merge-back tooling for worktrees.
- Subagent (Task tool) activity. It stays hidden, as in M0.

## 4. Anti-goals (would make this a failure even if it works)

- **Helm slows down or blocks Claude Code when Helm is off, crashed or not answering.** A terminal session must behave exactly as without Helm whenever Helm can't respond.
- **Helm edits the developer's `~/.claude/settings.json` or widens Claude Code's permissions.** It never uses bypass modes and never auto-approves.
- **The plugin freezes Android Studio.** No network or process work runs on the EDT.
- **Source code, prompts or tool inputs leave the machine through Helm.**
- **Approvals behave differently for the two kinds of agent without the UI saying so.**

## 5. Design

### 5.1 Components

| Component | Change |
|---|---|
| `helm-protocol` | New methods, notifications and event kinds (§5.6). Kotlin and TS codegen as today. |
| `helm-core` | Agent registry gains the *origin* (`helm` or `terminal`) and new states. New approval broker. Message queue per agent. |
| `helm-adapters` (Claude Code) | Long-lived Helm-run agents using streaming JSON input (§5.3). Resume by session id. Worktree cwd. |
| `helm-server` | New RPC handlers. The hook endpoint is the existing WebSocket. |
| `helm` CLI | New `helm hook <event>` subcommand (called by Claude Code). New `helm hooks install/uninstall/status`. `helm run` keeps today's behavior. |
| Claude Code plugin (new, `claude-plugin/` in this repo) | `.claude-plugin/plugin.json` plus `hooks/hooks.json` calling `helm hook`. Installed from a local marketplace directory. |
| `ide/jetbrains/` (new) | Kotlin plugin: connection service, status bar, tool window, approvals and diff, *Send to Helm*, settings. |
| `docs/adr/0003-…` | Records the verified Claude Code interfaces (§5.9 spike results). |

### 5.2 Hooks: the path from Claude Code to Helm

**Events used:** `SessionStart`, `UserPromptSubmit`, `PreToolUse`, `PostToolUse`, `PermissionRequest`, `Stop`, `SessionEnd`. `Notification` is used only if the spike shows it adds anything.

**Hook handler.** The handler is a command: `<absolute path to helm> hook <EventName>`. The path is resolved and written into the plugin's `hooks.json` at install time. The handler:
1. Reads the event JSON from stdin.
2. Reads `daemon.json` and opens an authenticated WebSocket.
3. Sends `hook.report`, waits for the response and prints any decision JSON.
4. Exits 0.

**Fail-open in every case.** No discovery file, a refused connection, an auth error, a malformed response or an internal error all make the hook exit 0 with no output. The connect timeout is 300 ms.

**Speed budget.** On the non-blocking events (`SessionStart`, `UserPromptSubmit`, `PreToolUse`, `PostToolUse`, `SessionEnd`) the hook does not wait for anything except the daemon's acknowledgement. Its target is under 50 ms on a warm machine (p95, measured in the spike).

**Only `PermissionRequest` can wait** (§5.4). Its handler timeout in `hooks.json` is 3600 s, and the helm-side policy decides how long it actually waits.

**`Stop` always answers immediately,** either with the queued messages or with nothing (§5.5). It never holds. Its handler timeout is 10 s.

**`PreToolUse` never returns a decision.** It is observation only, so Helm never overrides Claude Code's own allow and deny rules.

**Telling the two kinds apart.** When `helmd` spawns a Helm-run agent, it sets the environment variable `HELM_AGENT_ID=<agentId>`. `helm hook` forwards it.
- For Helm-run agents, the daemon ignores the observation events, because the stream already carries them. It uses only `PermissionRequest` and `Stop`.
- A hook event without `HELM_AGENT_ID` belongs to a terminal session. Its agent id is derived from Claude Code's `session_id`.

**Process id of a terminal session.** This is needed for Stop and Take over. The hook's direct parent process is `claude` (ADR-0003 #6), so `helm hook` reports its parent pid, after checking that the process name is `claude`, on `SessionStart` and later events. If no pid is found, Stop and Take over are disabled for that session, with a tooltip explaining why.

**Installation.**
- `helm hooks install` writes the plugin into `~/.helm/claude-plugin/`, with the absolute `helm` path filled in. It registers that directory as a local marketplace and installs the plugin, using Claude Code's own plugin commands (exact commands confirmed in the spike).
- `uninstall` reverses both steps.
- `status` reports: installed or not, version, whether `disableAllHooks`, `allowManagedHooksOnly` or `strictPluginOnlyCustomization` (or their successors) would block it, and whether `helm` at the recorded path still exists.

**If the install can't be scripted** (spike item 7), `helm hooks install` and the plugin print the exact commands for the developer to run, with a copy button in the IDE. Helm still never edits `settings.json`.

**Helm-run agents don't depend on this install.** `helmd` passes the same plugin directory to every agent it spawns with `--plugin-dir ~/.helm/claude-plugin` (the flag exists in 2.1.332). Approvals for Helm-run agents therefore work whether or not the developer has connected terminal sessions.

**Deviation from PLAN.md §3.5.** PLAN.md proposed editing `~/.claude/settings.json`. A plugin was chosen instead because uninstalling it removes everything, and Helm never writes to the developer's settings.

### 5.3 Helm-run agents become conversations

Today a Helm-run agent is one prompt and one result. To accept messages, the adapter changes to:

- **Launch:**
  ```
  claude -p --input-format stream-json --output-format stream-json --verbose \
         --include-partial-messages --session-id <uuid> [--model m] \
         [--resume <session-id>]
  ```
  The `--permission-prompts` setting is decided by the spike (§5.4).
- **Prompt and messages:** the first prompt and every later message are written to stdin as stream-json user messages, and stdin stays open.
- **States:**
  - After the turn settles (every sent message acknowledged; see ADR-0002), the agent goes to **idle** (waiting for a message), not `completed`.
  - A message moves it back to **running**.
  - **Done** (UI) or `agent.finish` (RPC) closes stdin. The agent then reaches `completed` or `failed` from the last result.
  - **Stop** is the kill path, ending in `killed`.
- **`helm run "<prompt>"` keeps M0 behavior.** It sends `finish_after_first_result: true`, so the daemon closes stdin after the first result.
- **Idle timeout.** An idle Helm-run agent is finished automatically after a configurable period (default 2 h), so forgotten agents don't hold processes. My call.
- **Lifecycle states** (extends M0 and PLAN.md §3.2): `created → running ⇄ awaiting_approval → running ⇄ idle → completed | failed | killed`.
  - Terminal sessions use `running`, `awaiting_approval`, `idle` (waiting for the developer at the terminal) and `ended`.
  - `ended` is terminal-only. It means the session exited, so no success or failure is implied.
- **Restart reconciliation** stays as in M0, extended:
  - Non-terminal Helm-run agents become `failed "daemon restarted"`.
  - Terminal sessions become `ended`.
  - A terminal session that reports a hook again after a restart is re-registered under the same id.

### 5.4 Approvals

**Mechanism.** A `PermissionRequest` hook arrives, and the daemon creates an approval: an id, the agent, the tool, the input, and for edits the file path. It then:
- sets the agent to `awaiting_approval`
- emits `approval.requested` to all subscribed clients and records an event
- holds the hook's response open

`approval.respond {approvalId, decision: allow|deny, message?}` from any client resolves it. The first response wins and later ones get an `APPROVAL_RESOLVED` error. The hook prints the decision (`hookSpecificOutput.decision.behavior` = `allow` or `deny`, plus the message for `deny`). An `approval.resolved` event is recorded either way, as part of the audit trail.

**When nobody answers:**

| Situation | Terminal session | Helm-run agent |
|---|---|---|
| No IDE (or CLI subscriber) connected when the request arrives | Hook returns no decision immediately, so Claude Code's normal terminal prompt appears. | Wait, if an approvals-capable client (the IDE) dispatched the agent. The approval stays pending until someone answers or the agent is stopped. An agent dispatched by a client that does not answer approvals (`helm run`) gets no decision immediately, so Claude Code denies it (M0 behavior). (Amended 2026-12-04, M1a fix wave.) |
| IDE connected, no answer within the approval timeout (setting, default 30 s; 0 turns IDE-first off) | Hook returns no decision, so the terminal prompt appears. The card shows "answered in terminal / timed out". | Keep waiting. No timeout. |
| Agent stopped or killed while pending | Not applicable. | Approval is cancelled and the hook returns deny. |
| Daemon goes away while the hook waits | The hook's socket closes, the hook exits with no output, and the terminal prompt appears. | The agent is killed with the daemon anyway. |

**Terminal sessions are IDE-first** (the developer's decision, 2026-12-04). The request shows in Android Studio first. If nobody answers within the timeout (default 30 s), the hook returns no decision and Claude Code's normal terminal prompt appears.
- If the spike shows that the terminal prompt is visible while the hook waits, either place can answer and the first answer wins.
  - An answer given in the terminal is detected through the matching `PostToolUse`, `PermissionDenied` or `Stop` event, or when the hook's socket closes. The card then closes as "answered in terminal".
  - A late IDE answer gets `APPROVAL_RESOLVED`.

**Who counts as "connected".** Only a client that declared `approvals: true` in `session.hello` counts. The plugin declares it. `helm run` and `helm tail` don't, so they never make a terminal session wait.

**Approval path for Helm-run agents.** The spike confirmed option 1 (ADR-0003 #1, #2). Options 2 and 3 are not built. They are kept here as a record.
1. **`PermissionRequest` hook,** from the per-launch `--plugin-dir`, in headless `-p` mode.
2. **`--permission-prompts host`:** Claude Code sends permission requests over the stream-json control channel, and the adapter feeds them to the same approval broker. The flag exists in 2.1.332, but its message format is unverified.
3. **`--permission-prompt-tool`,** pointing at a permission tool served by `helmd` over MCP.
4. **None works,** or an admin policy blocks it: Helm-run agents keep M0 behavior (`--permission-prompts none`, so anything needing approval is denied). The tool window shows "Approvals unavailable on this machine" with the reason. Dispatch still works.

**Diff for edits.** The plugin computes the proposed content locally from the tool input against the file's current content:
- `Edit`: the old string is replaced by the new string, honoring `replace_all`.
- `MultiEdit`: the edits are applied in order.
- `Write`: the full new content, compared with the current file or with empty content.

If the old string isn't found, the card shows the raw input with a "could not preview" note instead of a diff.

Approving never makes the plugin write the file. Claude Code applies its own edit, and the IDE's file watcher picks it up. The plugin refreshes the file through VFS after the matching `tool_call.completed`.

### 5.5 Messages to terminal sessions, Stop and Take over

**Queued messages.**
- `agent.inject {agentId, text}` on a terminal session appends to its queue.
- On the session's next `Stop` hook, the daemon answers with `decision: "block"` and `reason` set to the queued messages. Multiple messages are joined, oldest first, with a short "Message from the developer via Helm:" preamble. Claude Code continues the turn with that instruction.
- Each delivery records a `message.injected` event.
- If the session is idle at its prompt, the message waits until the developer's next turn ends there. The UI says so and offers *Take over* for immediate delivery.
- The queue can be cleared from the UI.
- **If the spike shows that a `Stop` block doesn't continue the turn** (item 3), messaging terminal sessions becomes *Take over* only. The message box on a terminal row then offers "Take over and send".
- **Loop guard:** the daemon blocks at most once per `Stop` with a non-empty queue. If Claude Code reports `stop_hook_active: true` (or equivalent, per the spike) and the queue is empty, the hook returns no decision.

**Stop (terminal).** The daemon sets a stop flag on the session. The next `PreToolUse` hook gets `permissionDecision: "deny"` with a reason telling Claude to end its turn now. The flag is cleared on the next `Stop` hook, and the session goes to `idle`. If the session is already idle, Stop is disabled.

**End session (terminal).** After a confirmation, the daemon sends SIGINT to the recorded `claude` pid. This ends the session gracefully: `SessionEnd`, then exit. If the process is still alive after 5 s, it sends SIGTERM.

**Racing the terminal prompt** (ADR-0003 #2b). While Helm waits, the terminal shows its own prompt. If the developer answers there, the approval card closes as "answered in terminal". That's detected from a `PostToolUse` or `PermissionDenied` of the same session with matching tool name and input, from the next `PreToolUse` or `Stop`, or from the hook connection closing.

**Correlation.** `PermissionRequest` carries no `tool_use_id`. It is matched to the latest `PreToolUse` of that session with an equal `tool_name` and `tool_input`.

**Take over.**
1. Confirm dialog: "This ends the session in your terminal and continues it in Helm."
2. The daemon ends the session as in *End session*, waiting for `SessionEnd` or process exit (up to 5 s after SIGINT, then SIGTERM and up to 5 s more).
3. It starts a Helm-run agent with `--resume <session_id>` in the session's cwd, with the optional message as its first input.
4. The terminal session row is marked `ended (taken over)` and links to the new agent.
5. If the session can't be ended, the take-over is aborted with an error and the terminal session is left as is.

### 5.6 Protocol additions

All additions are generated into Kotlin and TS. Existing methods are unchanged except as noted.

**Requests:**
- `agents.list → [AgentSummary]`: a snapshot of every known agent, both origins, with state, title, cwd, branch/worktree, pid presence, pending approval count and usage.
- `task.dispatch`: gains `context` (file, selection range and text, diagnostics `[{severity, line, message}]`, branch), `worktree: bool` and `finish_after_first_result: bool`.
- `agent.inject {agentId, text} → {delivered: "now" | "queued"}`.
- `agent.stop {agentId}`: the soft stop for terminal sessions. For Helm-run agents it is an alias of `agent.kill`.
- `agent.endSession {agentId}`: terminal sessions only.
- `agent.finish {agentId}`: Helm-run agents only.
- `agent.takeOver {agentId, message?} → {newAgentId}`.
- `approval.respond {approvalId, decision, message?}`.
- `approvals.list → [Approval]`: pending approvals.
- `worktree.remove {agentId}`.
- `hook.report {event, payload, helmAgentId?, claudePid?} → {output?: object}`: used only by `helm hook`.

**Notifications:** `event` (existing), `approval.requested`, `approval.resolved`, `agent.stateChanged`, `agent.upserted` (a terminal session appeared or changed).

**Event kinds added:**
- `approval.requested`
- `approval.resolved`
- `message.injected`
- `message.user` (the prompts and messages a Helm-run agent received, and terminal prompts from `UserPromptSubmit`)
- `session.ended`
- the terminal-session equivalents of `tool_call.requested` and `tool_call.completed`, mapped from `PreToolUse`/`PostToolUse`, using the same kinds with an `origin` field

**Error codes:**
- `APPROVAL_NOT_FOUND`
- `APPROVAL_RESOLVED`
- `NOT_SUPPORTED_FOR_ORIGIN`
- `NO_PROCESS` (no pid for a terminal session)
- `TAKEOVER_FAILED`
- `WORKTREE_ERROR`

### 5.7 Worktrees

- **Location:** with `worktree: true`, the daemon runs `git worktree add <repo>/.helm/worktrees/<agentId> -b helm/<agentId>` from the current HEAD, and the agent runs there.
  - **Deviation from PLAN.md §2.** PLAN.md's worktree path is kept, but Helm also adds `.helm/` to the repo's `.git/info/exclude`, not to `.gitignore`, so the repo's tracked files are untouched.
- **Not a git repo:** the dispatch fails with `WORKTREE_ERROR`. It does not silently run in place.
- **Default in the popup:** on when another non-finished Helm-run agent exists in the same repo, otherwise off. My call.
- **Removal:** `worktree.remove` runs `git worktree remove` and keeps the branch. It refuses if the worktree has uncommitted changes, unless the request has `force: true`, which the plugin offers only after a confirmation that lists the changed files.
- **Git calls** go through the `git` CLI, per PLAN.md.

### 5.8 Android Studio plugin

**Stack:**
- Kotlin, IntelliJ Platform Gradle Plugin 2.x, Gradle wrapper, JDK 21. The JBR bundled with Android Studio works for local builds.
- Ktor client (CIO engine) with WebSockets and kotlinx.serialization, using the generated `HelmProtocol.kt`. This is where the generated Kotlin first gets compiled; fix codegen issues at the source, not by hand-editing.

**Target IDEs:**
- **My call:** Android Studio and IntelliJ builds 251 to 253.\* (2025.1 to 2025.3). The developer has Android Studio 2025.3 (build 253) installed.
- PLAN.md said 2024.2+. Supporting back to 242 would mean verifying against more IDE versions for little gain this round.
- Plugin Verifier runs against 251 and 253.

**Pieces:**
- **`HelmConnection` (application service):**
  - It owns one WebSocket, a coroutine scope and reconnect with backoff (1 s, doubling to 30 s).
  - It exposes connection state, the agent list, pending approvals and per-agent event streams as `StateFlow`s.
  - It calls `session.hello`, `agents.list`, `approvals.list` and `events.subscribe`, and re-syncs after every reconnect.
  - Nothing runs on the EDT.
- **Status-bar widget:** shows the state and counts. A click opens a menu: Start, Stop, open the tool window, connect or disconnect terminal sessions.
- **Tool window "Helm":**
  - The left side is the agent list (sketch below). Filtering covers this project versus all projects. Terminal sessions in this project's directory are shown by default.
  - The right side is the selected agent's output, rendered as a simple log of text blocks and tool-call lines, plus pending approval cards with a message field and actions.
- **Approvals:**
  - A balloon notification appears when an approval arrives while the tool window is hidden. The notification group can be configured.
  - The card has *View diff* (opens `DiffManager` with a `SimpleDiffRequest`), *Approve* and *Reject…*.
- ***Send to Helm…*:** registered on the editor popup, the Project view popup and the Problems view.
  - Context sources: diagnostics from the file's current highlighting (errors and warnings) and the branch through Git4Idea.
  - The popup takes the instruction (multi-line), the model (default from the setting) and the worktree checkbox.
- **Settings page:**
  - the `helmd` path
  - start Helm automatically on project open (default off)
  - the approval timeout for terminal sessions (default 30 s; 0 = always use the terminal prompt)
  - the default model
  - show terminal sessions from all projects (default off)

```
┌ Helm ─────────────────────────────────────────────────────────────┐
│ ● Fix login crash        Helm  running        12s   [Stop]        │
│ ◐ Write repo tests       Helm  approval (1)   now   [Review]      │
│ ○ terminal: refactor …   Term  idle           3m    [Take over]   │
│ ✓ Explain ViewModel      Helm  completed      1h                  │
├───────────────────────────────────────────────────────────────────┤
│ Write repo tests · worktree helm/ag_7f3                           │
│ > Read app/src/.../Repo.kt                                        │
│ ┌ Approval: Edit app/src/.../RepoTest.kt  [View diff] [Approve]   │
│ └                                          [Reject…]              │
│ [ message to agent…                                ] [Send] [Done]│
└───────────────────────────────────────────────────────────────────┘
```

### 5.9 Spike first (verify before building on it)

**Done 2026-12-04.** The results are in `docs/adr/0003-claude-code-hooks-and-control.md`. Two changes followed:
- terminal Stop became a soft stop plus *End session*
- `helmd` must remove `CLAUDECODE`, `CLAUDE_CODE_*` and `CLAUDE_PID` from the environment of the agents it spawns

The original list is kept below.

These interfaces come from summarized docs and are unverified on Claude Code 2.1.332. One short task verifies them against the real CLI, records the results in `docs/adr/0003-claude-code-hooks-and-control.md`, and adjusts §5.2 to §5.5 if needed, before the dependent work starts. Running the real `claude` needs the developer's consent, as in M0.

1. Does `PermissionRequest` fire in `-p` mode with `--permission-prompts none`, and with `host`? Do plugin hooks load in `-p` mode at all?
2. The exact `PermissionRequest` output shape. How long a hook may block, and what Claude Code does on timeout, on exit 0 with no output, and while waiting (does the terminal prompt also show?).
3. Does a `Stop` hook with `decision: "block"` and `reason` continue the turn with that text? The loop-guard field name.
4. With `--input-format stream-json`: the message shape, what happens to a message sent mid-turn, and that stdin EOF ends the process cleanly after the last result.
5. SIGINT on an interactive session: one interrupts the turn. What ends the session cleanly enough for `--resume` to continue it (two SIGINTs, SIGTERM)?
6. The parent-process walk from a hook reaches `claude`. The `claude agents --json` output for interactive sessions.
7. The exact local-marketplace install and uninstall commands. Whether managed settings block plugin hooks, and how `status` can detect that.
8. Hook latency on this Mac.

### 5.10 Security and data handling

- Hook payloads contain tool inputs: file contents, commands, possibly secrets. They pass through M0's redaction before being stored, and live in the 0600 database. Approval cards show unredacted content in memory only, because the developer must see what they approve. The stored event is redacted.
- `hook.report` requires the same bearer token and Origin/Host checks as every other method. `helm hook` reads the token from the 0600 discovery file, never from argv or the environment.
- `HELM_AGENT_ID` is not a secret and grants nothing. A process forging it can only misattribute its own events.
- Stop and Take over signal only pids that were reported through authenticated hook calls, and only after checking that the pid is still a process named `claude` owned by the same user.
- The plugin stores no token. It reads the discovery file on each connect.
- Nothing is sent off the machine. No telemetry.

### 5.11 Testing

- **Daemon:**
  - the M0 fake-claude script extended to stream-json input, multi-turn output and permission requests
  - synthetic hook payloads (recorded in the spike, scrubbed) driven through `helm hook` against a real `helmd`
  - approval races (two clients respond), each fallback row in §5.4, queue delivery on `Stop`, take-over with a fake process, and worktree add and remove in a temporary repo
- **Fail-open:** `helm hook` with no daemon, a dead port, a wrong token and a hung daemon. Each must exit 0 with no output within 500 ms.
- **Plugin:**
  - unit tests for the diff computation, context collection and the connection state machine against a fake WebSocket server
  - `BasePlatformTestCase` for the actions
  - one integration test against a real `helmd --enable-fake`
- **Manual smoke test** (with consent) using the real Claude Code:
  1. A terminal session appears.
  2. A terminal edit is approved in the IDE.
  3. A queued message is delivered.
  4. Take over works.
  5. A Helm-run agent is dispatched from *Send to Helm* in a worktree, approved, messaged and finished.
  6. Stopping `helmd` mid-approval falls back to the terminal prompt.

## 6. Constraints

- Everything from M0 still applies:
  - Rust 1.96 and edition 2024
  - localhost only, with the bearer token and the Origin/Host checks
  - no `--bare`, no bypass flags
  - protocol types are generated, never hand-written
  - npm for `protocol/`
  - pnpm is unverified for future work, because pnpm 12's native binary is killed on this Mac
- macOS and Linux. Windows is experimental.
- `helm` must be on a stable absolute path for hooks. If it moves, `helm hooks status` reports it, and re-running `install` fixes it.

## 7. Left to the builder

- Ktor or OkHttp details, coroutine structure, and tool-window rendering components.
- Exact debounce and backoff numbers beyond those stated.
- How the output log renders long tool results (truncate and expand).
- Event and table layout in SQLite (new migration).
- How the plan splits this into tasks and milestones. The suggested order:
  1. the spike
  2. the daemon conversation and approval core
  3. hooks and terminal sessions
  4. the plugin connection and tool window
  5. approvals and diff in the plugin
  6. *Send to Helm*
  7. messaging, take-over and worktrees
  8. hardening and the smoke test

## 8. Approaches considered

| Decision | Chosen | Alternatives and why not |
|---|---|---|
| Hook transport | Command hook running `helm hook` | HTTP hook: the daemon port changes per start, and the token would have to sit in Claude settings or the environment. |
| Hook install | Claude Code plugin from a local marketplace | Editing `~/.claude/settings.json` (PLAN.md): riskier to the developer's settings and harder to remove cleanly. |
| Approvals for Helm-run agents | Same `PermissionRequest` hook as terminal sessions, if the spike confirms it fires in `-p` mode | stream-json control channel (`--permission-prompts host`): the fallback. Two code paths if used alongside hooks. |
| Messages to terminal sessions | Queue, delivered via the `Stop` hook, plus Take over | Typing into the terminal (no supported mechanism). Channels: unverified research feature. |
| Build order | A thin vertical slice in the plugin early | All daemon features first: nothing usable until late. |
