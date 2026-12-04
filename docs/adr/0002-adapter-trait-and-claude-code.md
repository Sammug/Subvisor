# 0002 — Adapter trait & Claude Code adapter

- **Status:** Accepted
- **Date:** 2026-11-27

## Context

Helm drives several kinds of agent backends. Some are plain model APIs where Helm runs the tool loop itself; others are agent CLIs that already run their own loop. The first real adapter must work on a developer's company Claude login with no API key, so it launches the developer's own installed Claude Code CLI.

## Decision

**The trait.** `helm_adapters::Adapter` has `provider()` and `async run(RunContext) -> Result<(), AdapterError>`. The adapter receives an `EventSink` and emits `session.started`, `message.delta`, `reasoning.delta`, `tool_call.requested`, `tool_call.completed`, `usage` and `turn.completed`. Cancellation goes through a `CancellationToken`; the adapter returns `Err(Cancelled)` only once the agent has stopped.

**A run is a conversation** (amended 2026-12-04, M1a). `RunContext.prompt` is the first user message. Later messages arrive on `RunContext.inbox` as `AdapterInput::Message(text)`; `AdapterInput::Finish` (or a closed inbox) means no more messages. With `finish_after_first_result` the adapter behaves as if `Finish` arrived right after the first result (`helm run`). `resume_session_id` continues an existing provider session and `plugin_dir` adds a plugin directory (Helm's hooks). The supervisor derives `running → idle` from `turn.completed` once every message sent has been answered (a turn may answer several messages: `EventSink::turn_completed(payload, messages)`, default one; amended 2026-12-04, ADR-0003 finding 4b) and `idle → running` from a new message; the outcome of the last turn decides `completed` or `failed`.

**Adapters never emit `state`.** The supervisor owns lifecycle state and derives it from the adapter's return value and events.

**Capability levels (PLAN §3.1.3).**
- *Own-loop* adapters (Anthropic, OpenAI, Gemini APIs): Helm runs the loop, so it can gate every tool call itself.
- *Wrapped* adapters (Claude Code, Gemini CLI, Codex): the CLI runs the loop; Helm observes the event stream and can only gate tools through the CLI's own hook mechanism.

Claude Code is a wrapped adapter.

**Claude Code invocation** (tested against CLI `2.1.332`; amended 2026-12-04 for conversations, ADR-0003 finding 4, and for `--replay-user-messages`, finding 4b, verified on `2.1.336`):

```
claude -p --input-format stream-json --output-format stream-json --verbose \
       --include-partial-messages --replay-user-messages \
       --permission-prompts none \
       --session-id <uuid-v4>         # omitted when resuming
       [--resume <id>] [--model <m>] [--plugin-dir <dir>]
```
Every user message (the prompt first) is one stdin line, never argv:
`{"type":"user","message":{"role":"user","content":<text>}}`. Stdin stays open until `Finish` or cancel; EOF on stdin is the normal end, and the CLI then exits after its last result. The working directory is the agent's cwd.

- `-p`, `--output-format stream-json`, `--verbose`: headless mode with one JSON object per line (stream-json requires `--verbose`).
- `--input-format stream-json`: user messages arrive as JSON lines on stdin, so one process serves the whole conversation. A message sent mid-turn is either answered as its own turn or folded into the current turn (one `result` for both; ADR-0003 finding 4b), so `result` lines do not pair with messages.
- `--include-partial-messages`: emits `stream_event` deltas so output streams token by token.
- `--replay-user-messages` (stream-json in and out only): echoes each user message as the CLI consumes it, `{"type":"user","message":{"role":"user","content":<text>},"isReplay":true,…}`, before the `result` of the turn that consumed it. Helm counts these echoes (*acknowledged*) against the messages it wrote to stdin (*sent*); a `result` with acknowledged = sent ends the conversation's current work (*settled*). A `result` with no echo since the previous one counts as answering one message (as before replays existed, e.g. an error before the message was consumed).
- `--session-id`: a fresh UUID so Helm knows the session id up front. `--resume <id>` replaces it when continuing a session (take over).
- `--plugin-dir`: loads Helm's hooks plugin for this launch only (ADR-0003 decision 1).
- **Environment:** the nested-session markers listed in ADR-0003 decision 5 (`CLAUDECODE`, `CLAUDE_PID`, `CLAUDE_CODE_ENTRYPOINT`, `CLAUDE_CODE_SESSION_ID`, …) are removed, and `HELM_AGENT_ID=<agentId>` is set. Other `CLAUDE_CODE_*` variables (e.g. `CLAUDE_CODE_USE_BEDROCK`) are user configuration and pass through.
- `--permission-prompts none`: nothing can prompt in a headless run. Permission requests reach Helm through the `PermissionRequest` hook of the `--plugin-dir` plugin instead (ADR-0003 decision 1; amended 2026-12-04). The hook waits for a client's answer while an approvals-capable client is connected or when the agent was dispatched by one; otherwise (`helm run` with no IDE) it returns no decision at once and the CLI denies the action, as in M0.
- **No `--bare`:** bare mode skips OAuth/keychain, which breaks company logins.
- **No bypass flags** (`--dangerously-skip-permissions`, `bypassPermissions`): Helm never silently widens the CLI's permissions.

**Binary discovery.** Explicit config path (authoritative when set); else `HELM_CLAUDE_BIN`; each `PATH` entry; then `/opt/homebrew/bin`, `/usr/local/bin`, `~/.local/bin`, `~/.claude/local`. If none is found the run fails with `Unavailable`.

**Stream mapping** (one JSON object per stdout line):

| Input | Helm event |
|---|---|
| `system/init` | `session.started` (`session_id`, `model`, `cwd`, tool names, `cli_version` from `claude_code_version`, else `--version`); once per run, although the CLI repeats `init` every turn |
| `stream_event` `text_delta` | `message.delta` |
| `stream_event` `thinking_delta` | `reasoning.delta` |
| `assistant` `tool_use` block | `tool_call.requested` (risk from tool name) |
| `assistant` text block | ignored (already streamed as deltas) |
| `user` `tool_result` block | `tool_call.completed` (tool name looked up from the request; output truncated to 2048 chars + `…`) |
| `user` with `isReplay: true` | no event (the supervisor already recorded `message.user` when it sent the message); counted as an acknowledged message |
| `result` | `usage` (tokens; `usd` is `0.0`, the CLI's `total_cost_usd` is reported in the payload), then `turn.completed {ok, subtype}` (passed to the sink with the number of messages the turn answered: those acknowledged since the previous `result`); `ok` iff `is_error == false` and `subtype == "success"`. The run's outcome is that of the **last** `result` |
| other `system` subtypes, `rate_limit_event`, unknown types, non-JSON | ignored (debug log) |

Lines with a non-null `parent_tool_use_id` (subagent traffic) are skipped: M0 shows the main agent only. Risk: `Read|Glob|Grep|LS|TodoWrite` low; `Edit|MultiEdit|Write|NotebookEdit|Bash|PowerShell` high; everything else medium.

**Process handling.** The child runs in its own process group. On cancel Helm sends SIGINT to the group, waits `kill_grace` (default 3 s), then SIGKILL to the group, so grandchildren (tool subprocesses) die too. On Windows it falls back to `Child::kill`. If stdout ends with no `result` line the run fails with `Process { exit_code, stderr_tail }` (covers logged-out or crashed CLI); the last 2 KiB of stderr are kept.

**Bounded wait after `result`** (amended 2026-12-04; replaces the M0 rule "starts at the `result` line"). The bounded wait starts only once stdin is closed **and** the conversation is settled (the latest `result` came after every message sent was acknowledged, and nothing was acknowledged since; amended 2026-12-04 for finding 4b, replacing "every message sent has its `result`"): from then the CLI gets `kill_grace` to close stdout and exit; if it lingers, the process group is SIGKILLed and the run returns the recorded outcome. Between turns the CLI is idle by design and is not waited on. With `finish_after_first_result`, stdin is closed at the first settled `result` (with no injected messages, the first `result`). If stdout ends while stdin is still open, a message sent was never acknowledged, or the last acknowledged message has no `result`, the CLI died mid-conversation: the run fails with `Process { exit_code, stderr_tail }`, never with an earlier turn's success, and once a `result` has been seen the wait for its exit is bounded by `kill_grace`. After any normal or failed exit Helm also sends a final SIGKILL to the group (ESRCH ignored) so leftover group members never outlive the agent.

## Consequences

- Works with whatever login the developer's CLI has; Helm holds no Anthropic credentials.
- Helm depends on an external CLI's output format; the tested version is recorded here and the mapper ignores unknown lines rather than failing.
- The `tool_use`/`tool_result` shapes were confirmed against a real 2.1.332 run on 2026-11-27.
- `--permission-prompts none` means a tool needing approval is denied by the CLI unless Helm's `PermissionRequest` hook returns `allow`, which it does only when a human answered `allow` (M1a; see the `--permission-prompts` bullet above for when the hook waits).
- Costs are reported, not computed: `usd` stays `0.0` until Helm has its own price table.
