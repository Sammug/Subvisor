# 0003 — Claude Code hooks, approvals and session control

- **Status:** Accepted
- **Date:** 2026-12-04
- **Verified against:** Claude Code CLI `2.1.332` on macOS (Darwin 27). The test hooks were loaded per run with `--plugin-dir`; nothing was installed and the user's settings were not changed.

## Context

The Android Studio orchestration design (`docs/superpowers/specs/2026-12-02-android-studio-claude-orchestration-design.md`, §5.9) depends on Claude Code interfaces that were only known from summarized docs. Each point below was tested against the real CLI with throwaway prompts in a scratch git repo.

## Findings

| # | Question | Result |
|---|---|---|
| 1 | Do plugin hooks load in `-p` mode, and does `PermissionRequest` fire with `--permission-prompts none`? | **Yes, and yes.** A plugin loaded with `--plugin-dir` fires all hooks in `-p` mode. `PermissionRequest` fires before `none` applies. |
| 2 | `PermissionRequest` decision shape and wait behavior | `{"hookSpecificOutput":{"hookEventName":"PermissionRequest","decision":{"behavior":"allow"}}}` allows the action. `"behavior":"deny"` with `"message"` denies it, and Claude sees the message. Exit 0 with no output in `-p`/`none` means denied (counted in `permission_denials`). A 25 s wait in the hook worked; the tool ran after it. |
| 2b | Interactive: is the terminal prompt shown while the hook waits? | **Yes.** The normal "Do you want to …?" prompt is on screen while the hook is still running. If the developer answers in the terminal, the action proceeds at once (file written 0.3 s later), and the hook's later answer is ignored. |
| 3 | Does a `Stop` hook with `{"decision":"block","reason":…}` continue the turn? | **Yes.** Claude acted on the reason, creating the requested file. The second `Stop` in that chain carries `stop_hook_active: true` (first: `false`). |
| 4 | `--input-format stream-json` | User message: `{"type":"user","message":{"role":"user","content":"…"}}` per line. A message sent mid-turn is queued and answered as the next turn (two `result` lines; 2.1.332 — on 2.1.336 it may instead be folded into the current turn, see 4b). Closing stdin after the last result ends the process with exit 0. |
| 4b | Mid-turn messages on 2.1.336 (2026-12-04) | A message sent mid-turn may be folded into the current turn: one `result`, `num_turns` > 1, no second `result` (observed: dispatch "create c.txt", a message ~1 s later while the tool ran). Otherwise it is answered as its own turn, as in finding 4. `--replay-user-messages` (stream-json in and out only) echoes each consumed message as `{"type":"user","message":{"role":"user","content":"<text>"},"isReplay":true,…}` before the `result` of the turn that consumed it: merged, replay(1) … tool_use … tool_result … replay(2) … result; separate, replay(1), result, replay(2), result. Tool results are `user` lines without `isReplay`. A turn is over and the session idle iff a `result` arrives when every message written to stdin has been replayed. |
| 5 | Signals to an interactive session | Ctrl-C in a terminal is a keystroke (raw mode), not a signal. An **external SIGINT ends the whole session** gracefully: `SessionEnd` with `reason: "other"`, exit 0 within about 1.3 s. There is no signal that only interrupts the current turn. |
| 5b | Resume after that | `claude -p --resume <session_id> --input-format stream-json …` in the same cwd continues the conversation (it recalled earlier context) and keeps the same session id. |
| 5c | Soft stop | A `PreToolUse` hook returning `permissionDecision: "deny"` with a reason telling Claude to stop ends the turn: all pending tool calls are denied, and Claude ends with a summary. |
| 6 | Session pid from a hook | The hook command's **direct parent** (`$PPID`) is the `claude` process, for both `-p` and interactive. No walk is needed. Helm still checks the process name. |
| 7 | Scripted install | `claude plugin marketplace add <path>` and `claude plugin install <plugin>@<marketplace>` exist (plus `remove`/`uninstall`). Running them is left to `helm hooks install`. |
| 8 | Hook payload fields | Every event: `session_id`, `transcript_path`, `cwd`, `permission_mode`, `hook_event_name`, `prompt_id`, `effort`. `PreToolUse` adds `tool_name`, `tool_input`, `tool_use_id`. `PostToolUse` adds `tool_response`, `duration_ms`, `tool_use_id`. `PermissionRequest` adds `tool_name`, `tool_input`, `permission_suggestions`, and has **no `tool_use_id`**. `Stop` adds `stop_hook_active`, `last_assistant_message`. `SessionEnd` adds `reason`. |
| 9 | Subagents (2026-12-08, 2.1.337, foreground) | Three subagents were started with the Agent tool. `SubagentStart` (with `agent_id` and `agent_type`) fires right after the Agent call's `PreToolUse`. Every hook fired inside a subagent carries that subagent's `agent_id` and `agent_type`; hooks from the main session carry neither. `SubagentStop` adds `agent_transcript_path` and `last_assistant_message`, which is the subagent's final reply. Holding one subagent's `PreToolUse` for 75 s paused only that subagent, and the others finished. A `PreToolUse` deny with a stop reason ended that subagent, and the session continued. `updatedInput` with `"model":"sonnet"` on the Agent call ran that subagent on Sonnet. Claude Code writes `<session transcript dir>/subagents/agent-<id>.jsonl` and `.meta.json`, which hold `description`, `model`, `toolUseId` and `finished`. |
| 9b | Subagents, background (`run_in_background: true`) | The Agent call's `PostToolUse` returns at once with `tool_response: {"isAsync":true,"status":"async_launched","agentId":…}`. The session's turn ends (`Stop`) while the subagents keep running. Their hooks carry `agent_id` as in finding 9. On `SubagentStop`, Claude Code starts a new session turn (`UserPromptSubmit`) to hand back the result. |
| 9c | Background subagents in `-p --input-format stream-json --replay-user-messages` (2026-12-08) | After the launching turn's `result`, stdout carries `system` lines: `background_tasks_changed` (the live task list, `[]` when none), `task_started` (`task_id` = subagent id, `tool_use_id`, `description`, `subagent_type`), `task_progress` (a short description of each step, e.g. "Running Print A-1"), `task_updated` and `task_notification` (`status: completed`). Once the subagent finishes, Claude Code runs a handback turn on its own: a second `result` arrives with **no** new stdin message and no replay. Tasks owned by a subagent (its own background Bash) carry `owned_by_subagent: true`. |

## Other observations

- **Trust prompt.** Interactive sessions in an untrusted folder show a trust prompt first, and hooks don't fire until the folder is trusted. The prompt's default choice is "No, exit".
- **Auto mode.** The developer's own settings use `defaultMode: "auto"`. In that mode Claude Code approves many actions itself, so fewer approval requests reach Helm. That is the developer's choice, and Helm does not override it.
- **Inherited environment.** Claude Code started from inside another Claude Code session inherits `CLAUDECODE`, `CLAUDE_CODE_*` and `CLAUDE_PID`. In that case interactive sessions were not saved and could not be resumed. `helmd` must remove the nested-session markers among them from the environment of agents it spawns (decision 5).

## Decisions

1. **Approvals for Helm-run agents** use the `PermissionRequest` hook from a per-launch `--plugin-dir` with `--permission-prompts none`. The `host` and `--permission-prompt-tool` fallbacks are not needed and are not built.
2. **Terminal-session approvals race the terminal prompt.** The approval is resolved as "answered in terminal" when a `PostToolUse` (allowed) or `PermissionDenied` arrives for the same session and tool input, or when the hook's connection drops. The IDE-first timeout (default 30 s) only stops Helm waiting. The terminal prompt is visible the whole time.
3. **Correlating a request with its tool call.** `PermissionRequest` has no `tool_use_id`, so it is matched to the preceding `PreToolUse` of the same session with equal `tool_name` and `tool_input`.
4. **"Stop" for terminal sessions is a soft stop.** The next `PreToolUse` is denied with a stop instruction, ending the turn at the next tool boundary. A separate **End session** action sends SIGINT. Take over is End session plus resume.
5. **Spawned agents get a cleaned environment.** The nested-session markers are removed, and `HELM_AGENT_ID` is set. The markers are `CLAUDECODE`, `CLAUDE_PID`, `CLAUDE_AGENT_SDK_VERSION`, `CLAUDE_EFFORT`, `CLAUDE_CODE_ENTRYPOINT`, `CLAUDE_CODE_EXECPATH`, `CLAUDE_CODE_SESSION_ID`, `CLAUDE_CODE_SESSION_ATTENDED`, `CLAUDE_CODE_EMIT_STARTUP_TIMING`, `CLAUDE_CODE_STARTUP_FAILURE_RESULTS`, `CLAUDE_CODE_QUESTION_PREVIEW_FORMAT`, `CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING`, `CLAUDE_CODE_ENABLE_TASKS`, and any variable starting with `CLAUDE_CODE_CHILD_` or `CLAUDE_CODE_MESSAGING_`. Other `CLAUDE_CODE_*` variables are deliberate user configuration (for example `CLAUDE_CODE_USE_BEDROCK`, `CLAUDE_CODE_USE_VERTEX`, `CLAUDE_CODE_OAUTH_TOKEN`) and pass through. *(Amended 2026-12-04: originally every `CLAUDE_CODE_*` variable was removed, which broke Bedrock, Vertex and token logins.)* The list lives in one constant in `helm-adapters/src/claude_code/process.rs`.

## Consequences

- One approval path for both kinds of agent.
- "Stop" cannot cancel a long tool call already running in a terminal session, for example a slow build. Only End session can.
- These findings are tied to `2.1.332`. The adapter records `cli_version`, and a contract test with the fake CLI pins the payload shapes used.
