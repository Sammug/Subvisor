# 0002 — Adapter trait & Claude Code adapter

- **Status:** Accepted
- **Date:** 2026-11-27

## Context

Helm drives several kinds of agent backends. Some are plain model APIs where Helm runs the tool loop itself; others are agent CLIs that already run their own loop. The first real adapter must work on a developer's company Claude login with no API key, so it launches the developer's own installed Claude Code CLI.

## Decision

**The trait.** `helm_adapters::Adapter` has `provider()` and `async run(RunContext) -> Result<(), AdapterError>`. The adapter receives an `EventSink` and emits `session.started`, `message.delta`, `reasoning.delta`, `tool_call.requested`, `tool_call.completed` and `usage`. Cancellation goes through a `CancellationToken`; the adapter returns `Err(Cancelled)` only once the agent has stopped.

**Adapters never emit `state`.** The supervisor owns lifecycle state and derives it from the adapter's return value and events.

**Capability levels (PLAN §3.1.3).**
- *Own-loop* adapters (Anthropic, OpenAI, Gemini APIs): Helm runs the loop, so it can gate every tool call itself.
- *Wrapped* adapters (Claude Code, Gemini CLI, Codex): the CLI runs the loop; Helm observes the event stream and can only gate tools through the CLI's own hook mechanism.

Claude Code is a wrapped adapter.

**Claude Code invocation** (tested against CLI `2.1.332`):

```
claude -p --output-format stream-json --verbose --include-partial-messages \
       --permission-prompts none --session-id <uuid-v4> [--model <m>]
```
The prompt is written to stdin (never argv), then stdin is closed. The working directory is the agent's cwd.

- `-p`, `--output-format stream-json`, `--verbose`: headless mode with one JSON object per line (stream-json requires `--verbose`).
- `--include-partial-messages`: emits `stream_event` deltas so output streams token by token.
- `--session-id`: a fresh UUID so Helm knows the session id up front.
- `--permission-prompts none`: nothing can prompt in a headless run. This stays until Helm-side approvals exist.
- **No `--bare`:** bare mode skips OAuth/keychain, which breaks company logins.
- **No bypass flags** (`--dangerously-skip-permissions`, `bypassPermissions`): Helm never silently widens the CLI's permissions.

**Binary discovery.** Explicit config path (authoritative when set); else `HELM_CLAUDE_BIN`; each `PATH` entry; then `/opt/homebrew/bin`, `/usr/local/bin`, `~/.local/bin`, `~/.claude/local`. If none is found the run fails with `Unavailable`.

**Stream mapping** (one JSON object per stdout line):

| Input | Helm event |
|---|---|
| `system/init` | `session.started` (`session_id`, `model`, `cwd`, tool names, `cli_version` from `claude_code_version`, else `--version`) |
| `stream_event` `text_delta` | `message.delta` |
| `stream_event` `thinking_delta` | `reasoning.delta` |
| `assistant` `tool_use` block | `tool_call.requested` (risk from tool name) |
| `assistant` text block | ignored (already streamed as deltas) |
| `user` `tool_result` block | `tool_call.completed` (tool name looked up from the request; output truncated to 2048 chars + `…`) |
| `result` | `usage` (tokens; `usd` is `0.0`, the CLI's `total_cost_usd` is reported in the payload); outcome `Ok` iff `is_error == false` and `subtype == "success"` |
| other `system` subtypes, `rate_limit_event`, unknown types, non-JSON | ignored (debug log) |

Lines with a non-null `parent_tool_use_id` (subagent traffic) are skipped: M0 shows the main agent only. Risk: `Read|Glob|Grep|LS|TodoWrite` low; `Edit|MultiEdit|Write|NotebookEdit|Bash|PowerShell` high; everything else medium.

**Process handling.** The child runs in its own process group. On cancel Helm sends SIGINT to the group, waits `kill_grace` (default 3 s), then SIGKILL to the group, so grandchildren (tool subprocesses) die too. On Windows it falls back to `Child::kill`. If stdout ends with no `result` line the run fails with `Process { exit_code, stderr_tail }` (covers logged-out or crashed CLI); the last 2 KiB of stderr are kept.

**Bounded wait after `result`.** Once the `result` line has been seen, the CLI gets `kill_grace` to close stdout and exit; if it lingers, the process group is SIGKILLed and the run returns the recorded outcome. After any normal or failed exit Helm also sends a final SIGKILL to the group (ESRCH ignored) so leftover group members never outlive the agent.

## Consequences

- Works with whatever login the developer's CLI has; Helm holds no Anthropic credentials.
- Helm depends on an external CLI's output format; the tested version is recorded here and the mapper ignores unknown lines rather than failing.
- The `tool_use`/`tool_result` shapes were confirmed against a real 2.1.332 run on 2026-11-27.
- `--permission-prompts none` means tools needing approval are denied by the CLI. Hook-based approvals (Helm gating tool calls through Claude Code hooks) arrive in M4.
- Costs are reported, not computed: `usd` stays `0.0` until Helm has its own price table.
