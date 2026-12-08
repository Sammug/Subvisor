# M2a follow-ups

## Live check

Run on 2026-12-08 against Claude Code 2.1.337 (macOS, debug build of `helmd` and `helm` from branch `m2-subagents`). The run was isolated from any real Helm: a temp `HELM_HOME`, `helmd` started with it, and `--setting-sources project,local` so an installed hooks plugin could not fire into another daemon. `helm hook` inherits `HELM_HOME` through Claude Code's environment. No `--bare`, no permission-bypass flag.

```sh
cd daemon && cargo build -p helmd -p helm
export HELM_HOME=$(mktemp -d)
HELM_HOME=$HELM_HOME ./target/debug/helmd &        # writes $HELM_HOME/daemon.json and $HELM_HOME/claude-plugin
cd "$(mktemp -d)"                                  # scratch dir, not a git repository
HELM_HOME=$HELM_HOME env -u CLAUDECODE -u CLAUDE_PID -u CLAUDE_CODE_ENTRYPOINT \
  -u CLAUDE_CODE_SESSION_ID -u CLAUDE_CODE_EXECPATH -u CLAUDE_AGENT_SDK_VERSION \
  -u CLAUDE_EFFORT -u CLAUDE_CODE_SESSION_ATTENDED \
  claude -p --model haiku --setting-sources project,local \
    --plugin-dir "$HELM_HOME/claude-plugin" \
    --allowedTools "Bash(echo *)" "Bash(sleep *)" Agent \
    --output-format stream-json --verbose \
    "Start three foreground subagents A, B and C in parallel, each running 'echo X-1', 'sleep 20', 'echo X-2' and replying 'done X'."
```

A throwaway client (not committed) built on `helm-client` sent `session.hello {approvals: true}` and one request per call.

| Step | Result |
|---|---|
| `agents.list` about 20 s in | One `term_*` session (`running`) and three `sub_*` subagents (`kind: subagent`, `general-purpose`, `running`, current tool `Bash sleep 20`). |
| `agent.pause` on subagent A | Returned `{state: running}` with `pausing: true`. After its `sleep` ended it became `paused` with `pauseDeadline` about 1 h ahead, and was still `paused` 15 s later. The session and the other subagents were unaffected. |
| `agent.resume` on A | `pause.released {reason: "resumed"}`; A ran `echo A-2` and `completed`. |
| `agent.stop` on subagent B | B ended `killed`. Its `echo B-2` was denied with the stop reason (`permission_denials` in the CLI output) and the session carried on. |
| `agent.result` | A: `{status: completed, text: "done A"}`. C: `completed`, `done C`. B: `{status: stopped, text: "Stopped before finishing. ..."}`. On the session: error -32016 `NOT_SUPPORTED_FOR_KIND`. |
| Events | `subagent.started` x3, `pause.requested`, `pause.released {resumed}`, `subagent.result` x3. |
| Background run | A second run with one `run_in_background: true` subagent: the session went `idle` with `runningSubagents: 1` and the subagent was `running` with `background: true` while the launching turn was over. When the subagent finished, the session ran a handback turn (`running`, then `ended` when `claude` exited). The `message.user` event for that turn carried `handback: sub_<id>`, and `agent.result` returned the text. |

Everything matched ADR-0003 findings 9, 9b and 9c; no new finding was added. `helmd` was stopped and the temp `HELM_HOME` removed afterwards.

## Deferred


Deferred after the whole-branch review (2026-12-09). Nothing here blocks M2a; each line says what it costs.

**Check in the hands-on test**
- After upgrading, start a fresh Claude session and confirm its hooks carry `--template 2` (Claude Code reads `helm@helm-local` from `~/.helm/claude-plugin`, which `helmd` rewrites on start). If an old copy is used, the session degrades to M1 behaviour (no subagents) rather than breaking.
- Esc interrupt: what a running foreground subagent receives when the developer presses Esc in the terminal. If no `SubagentStop` arrives, the subagent shows running until the 30-minute stale rule ends it.
- Helm-run agent with two background subagents finishing close together after stdin is closed (*Done* pressed or `helm run`): the second one's handback turn may be cut after the kill grace. The run and the subagent's own result are correct; Claude's closing reply about it can be lost. Possible fix: during the linger, a new turn defers the kill to its `result`.
- Board: Open as Board twice reuses one tab; no unknown-file-type banner (`BoardFile` uses `FileTypes.UNKNOWN`); card layout and wrapping; approval cards in the board's detail pane.

**Daemon**
- Pause on a session that still runs the M1 hook template is accepted but never holds; the row shows "Pausing…" until Resume. (Pause All isn't offered there, since such sessions show no subagents.)
- After a daemon restart, a session resumed in a new process while `helmd` was down shows as not connected until its next hook.
- The terminal path attributes a subagent's `PermissionRequest` by matching name and input against recent `PreToolUse`s; it ignores the request's own `agent_id` (the Helm-run path uses it). Only identical parallel calls can be misattributed.
- A `PermissionRequest` with a valid `agent_id` for a subagent that is no longer live falls back to the session.
- `subagent_approval_gate` doesn't check `stop_requested`: a request already in flight when Stop runs waits instead of being denied at once.
- Helm-run subagents: `PermissionDenied` is not forwarded (no `tool_call.denied`, `currentTool` stays until the next call); a foreground Helm-run subagent can't reach `failed` (only `task_notification` does, as the spec requires).
- Late registration from parallel first hooks can log `tool_call.requested` before `subagent.started`; a `SubagentStart` arriving after `SessionEnd` registers a running orphan that the stale rule ends 30 min later.
- Stale sweep snapshot vs decision race (narrow).
- `ps`/`lsof` have no timeout (a hung `lsof` freezes the not-connected list, not the daemon); `comm == "claude"` may miss Node-launched or Linux kernel-named processes.
- `.meta.json` canonicalize-then-open race (same user only, 64 KiB read).
- `is_subagent_task` ignores `is_backgrounded` (harmless; doc comment wrong). Dead `PreTool::Stop` arm for Helm-run sessions.
- Test gaps: restored-pause expiry, held main thread at session end, restored pause on a `term_` main thread, background-link-after-start, give-up after two board fetch failures; flaky wall-clock bounds (`lingering_after_result_is_bounded…`, `no_daemon_exits_fast`). Test hygiene in `helm-protocol` (overlapping wire-name tests, no payload round-trips).
- Style: duplicated `ToolResultPayload` construction, `pub(crate)` Supervisor fields instead of accessors, `Decision::Hold{deadline: now}` placeholder.

**Plugin**
- Board: a card's result line isn't refetched after a second `subagent.result` (a resumed subagent); the fetch-failure counter isn't reset on reconnect; some renders bypass the 250 ms throttle; the section toggle is mouse-only; the header uses `Instant.now()`.
- Detail pane: `fetchResult` marks loaded before success (reselect recovers); Markdown parsing runs on the EDT (very large results may stall); task-list checkboxes lose their checked state; `AgentDetailPanel.kt` is ~650 lines.
- Tree: `model.reload()` on every event; a collapsed session that became a leaf re-expands; right-click on empty space uses the current selection; Pause All failure messages reuse the Pause labels.
- `HelmConnectionIT`'s not-connected assertion is vacuous; the live-refresh test covers only the predicate.
- The live-check client wasn't committed, so the live check isn't exactly repeatable.
