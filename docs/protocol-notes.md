# Protocol notes for client authors

Short, practical notes on the Subvisor daemon's (`subvisor serve`) JSON-RPC protocol for anyone writing a client (first: the M1b Android Studio plugin). The types are in `daemon/crates/subvisor-protocol/src/` and generated into `protocol/generated/` (Kotlin, TypeScript). The method list is [below](#methods).

## Methods

JSON-RPC over the daemon's WebSocket (see `daemon/crates/subvisor-protocol/src/rpc.rs`).

| Method | Purpose |
|---|---|
| `session.hello` | Handshake: client name, protocol version, whether it answers approvals. |
| `task.dispatch` | Start a Subvisor-run agent (optionally in its own git worktree, or resuming a session). |
| `agents.list` | List known agents and their state. |
| `agent.kill` | Kill an agent. |
| `agent.inject` | Queue a message for an agent (delivered at the end of its turn for terminal sessions). |
| `agent.stop` | Terminal: soft stop at the next tool call; Subvisor-run: kill. |
| `agent.endSession` | End a terminal session. |
| `agent.finish` | Close a Subvisor-run agent's conversation. |
| `agent.takeOver` | End a terminal session and resume it as a Subvisor-run agent. |
| `agent.pause` / `agent.resume` | Hold or release an agent (a subagent, or a session and all its subagents) at its next tool call. |
| `agent.result` | A finished subagent's final reply. |
| `sessions.unconnected` | Claude Code processes running without a Subvisor hook connection. |
| `events.subscribe` | Stream events, replaying from a sequence number. |
| `event` | Notification carrying one event. |
| `approvals.list` | List pending approvals. |
| `approval.respond` | Answer an approval; the first answer wins. |
| `worktree.remove` | Remove an agent's worktree. |
| `hook.report` | Used by `subvisor hook` to report a Claude Code hook event. |
| `hook.wait` | Used by `subvisor hook` to wait for a held `PreToolUse` to be released. |
| `settings.get` / `settings.set` | Read or change daemon settings. |

## Connecting: snapshot, then subscribe

1. `session.hello {client, protocol: 1, approvals: true}`. Only a client that says `approvals: true` counts as able to answer approvals (see [Approvals](#approvals)).
2. `agents.list` returns `{agents, lastSeq}`. `lastSeq` is read before the snapshot is taken.
3. `events.subscribe {afterSeq: lastSeq}`: replays every event newer than the snapshot, then streams live ones. Nothing is missed and nothing is applied twice.
4. `approvals.list`: the pending approvals. Merge with `approval.requested` / `approval.resolved` events by `approvalId` (a request can show up in both).

Repeat all four after every reconnect.

**Reconnect rule (the Android Studio plugin does this; do not "fix" it).** Seqs only grow within one event log, so after a reconnect a client that has already folded events up to `seenSeq` subscribes with `afterSeq = seenSeq`, not `lastSeq`, when `seenSeq <= lastSeq`. Agents it knows but that `agents.list` no longer returns (for example agents of an earlier daemon run, or ones the list omits) are kept and caught up from the replayed events; agents that are listed come from the snapshot, and replayed events up to the snapshot's `lastSeq` are ignored for them. Pending approvals always come from `approvals.list`. Only if `seenSeq > lastSeq` (a different event log) does the client drop what it had and start from `lastSeq`. Dropping known agents on every reconnect makes finished agents vanish when the daemon restarts; subscribing from `lastSeq` loses events for kept agents.

## Error codes

Every method can also return the standard JSON-RPC errors: `PARSE_ERROR` (-32700), `INVALID_REQUEST` (-32600), `METHOD_NOT_FOUND` (-32601), `INVALID_PARAMS` (-32602, malformed params), `INTERNAL_ERROR` (-32603, e.g. a store failure or more than 64 requests in flight on one connection) and, before `session.hello`, `HELLO_REQUIRED` (-32005).

| Method | Subvisor-specific errors |
|---|---|
| `session.hello` | `PROTOCOL_MISMATCH` -32004 |
| `task.dispatch` | `UNKNOWN_PROVIDER` -32003; `INVALID_PARAMS` (bad `model` or `resumeSessionId`); `INVALID_CWD` -32006; `NOT_A_REPO` -32013 (`worktree: true` outside a git repository); `WORKTREE_ERROR` -32012; `INTERNAL_ERROR` while the daemon shuts down |
| `agents.list`, `approvals.list`, `hook.report`, `hook.wait`, `sessions.unconnected` | none |
| `agent.pause`, `agent.resume` | `AGENT_NOT_FOUND`; `AGENT_NOT_RUNNING` (ended) |
| `agent.result` | `AGENT_NOT_FOUND`; `NOT_SUPPORTED_FOR_KIND` -32016 (a session or any non-subagent has no result); `NO_RESULT` -32017 (the subagent has not produced one yet) |
| `agent.kill` | `AGENT_NOT_FOUND` -32001; `NOT_SUPPORTED_FOR_KIND` (a subagent); `NOT_SUPPORTED_FOR_ORIGIN` -32009 (terminal session: use `agent.endSession`); `AGENT_NOT_RUNNING` -32002 (already ended) |
| `agent.stop` | `AGENT_NOT_FOUND`; `AGENT_NOT_RUNNING` (a subagent that already ended; terminal session not in a turn, i.e. `idle` or `created`; Subvisor-run agent already ended) |
| `agent.inject` | `AGENT_NOT_FOUND`; `NOT_SUPPORTED_FOR_KIND` (a subagent); `AGENT_NOT_RUNNING` (ended, finishing, or a terminal session being ended or taken over); `INBOX_FULL` -32015 (64 undelivered messages) |
| `agent.finish` | `AGENT_NOT_FOUND`; `NOT_SUPPORTED_FOR_KIND` (a subagent); `NOT_SUPPORTED_FOR_ORIGIN` (terminal session); `AGENT_NOT_RUNNING` |
| `agent.endSession` | `AGENT_NOT_FOUND`; `NOT_SUPPORTED_FOR_KIND` (a subagent); `NOT_SUPPORTED_FOR_ORIGIN` (Subvisor-run agent, or any agent on Windows); `AGENT_NOT_RUNNING` (ended, or another End session / Take over in progress); `NO_PROCESS` -32010 (no verified `claude` pid); `PROCESS_DID_NOT_EXIT` -32014 (survived SIGINT and SIGTERM) |
| `agent.takeOver` | `AGENT_NOT_FOUND`; `NOT_SUPPORTED_FOR_KIND` (a subagent); `NOT_SUPPORTED_FOR_ORIGIN`; `TAKEOVER_FAILED` -32011 for everything else, with `data: {sessionId, cwd}` when known so you can offer `claude --resume <sessionId>` in `cwd` |
| `approval.respond` | `INVALID_PARAMS` (`decision: "none"`); `APPROVAL_NOT_FOUND` -32007; `APPROVAL_RESOLVED` -32008 (someone answered first, or it was settled otherwise) |
| `worktree.remove` | `AGENT_NOT_FOUND`; `INVALID_PARAMS` (agent still active, or has no worktree); `WORKTREE_ERROR` (`data.changedFiles` lists uncommitted files when the worktree is dirty and `force` is false) |
| `settings.get`, `settings.set` | none beyond the standard ones |

`NOT_SUPPORTED_FOR_KIND` (-32016) on these session-only methods means the id is a subagent this daemon run knows; an unknown `sub_` id is `AGENT_NOT_FOUND`.

`agent.endSession` can take up to 10 s (2 × the 5 s grace). `agent.takeOver` takes as long, plus the new agent's start.

## Events: ordering you can rely on, and some you cannot

- **Take over emits two `session.ended` events** on the terminal session. The first has the end reason (`"signalled"`, or the `SessionEnd` reason) and is followed by `state: ended`. The second, after the new agent exists, has `reason: "taken over"` and `takenOverBy: <new agentId>`. Follow `takenOverBy` to the new agent.
- **`approval.resolved` may arrive after the agent's terminal `state`** (e.g. `killed`): the hook publishes it when its wait ends, which can be after the kill was recorded. Close the card whenever it arrives.
- Each approval has exactly one `approval.requested` and one `approval.resolved`, in that order.
- `approval.requested` carries the same fields as an `Approval` from `approvals.list` (`approvalId`, `agentId`, `toolName`, `toolInput`, `filePath`, `origin`, `requestedAt`), but its `toolInput` is redacted (it is stored). `approvals.list` returns the unredacted input, held in memory only: show that on the card and in the diff.

## Subagents

Claude Code subagents are agents of their own: `kind: "subagent"`, with `parentAgentId` (the subagent or session that started it), `subagentType`, `model` and `startedAt`. Their id is `sub_<Claude's agent_id>`. A hook whose `agent_id` is not a valid id is treated as a main-thread hook.

**Hooks template version, and sessions from before M2a.** Each hook command of the current template passes its version: `subvisor hook <Event> --template 2` (`HOOKS_TEMPLATE_VERSION`), and `subvisor hook` forwards it as `hook.report`'s `hooksTemplate`. A missing or unreadable `--template` is no version, never an error (the hook still fails open). A hook without `hooksTemplate` comes from a session that loaded M1's template (no `SubagentStart`/`SubagentStop`, a 10 s `PreToolUse` timeout), and the daemon handles it exactly as M1 did: no subagent is registered or routed by `agent_id`, its subagents' tool calls are logged on the session, nothing is held, and no Agent/Task call is linked. Such a session shows no subagents until it is restarted; `agent.pause` on it is accepted but never holds anything (it stays `pausing` until `agent.resume`). The plugin's `version` changes with the daemon's (0.2.0), so Claude Code reloads the template.

**`AgentSummary` fields added.** `kind` (`session` or `subagent`), `toolCalls`, `background`, `pausing`, `resultAvailable` and `runningSubagents` are always serialized. `parentAgentId`, `subagentType`, `model`, `currentTool`, `startedAt` and `pauseDeadline` are omitted when unset. The generated schema marks all of them optional, so a client treats an absent field as its default (`session`, `0`, `false`). `runningSubagents` on a session counts its running subagents; `pausing` is true from `agent.pause` until the hold begins; `pauseDeadline` is set while `paused` (and kept while `pausing` again after a dropped hold, see Fail-open). A subagent's `repoRoot` (and `cwd`, if it has none) is its session's, so filter subagents by project the same way as sessions. A terminal session whose turn is over stays `idle` while its background subagents work (their tool calls do not make it `running`); show it as `waiting on {n} subagents`. A session first heard of through a subagent's hook (e.g. the daemon started mid-turn) is `running`.

**Methods.**

| Method | Params | Result |
|---|---|---|
| `agent.pause` | `{agentId}` | `{state}` (`running` with `pausing: true` until the agent's next tool call is held, then `paused`) |
| `agent.resume` | `{agentId}` | `{state}` |
| `agent.result` | `{agentId}` | `{text, status, transcriptPath?}`; `status` is `completed`, `stopped` or `failed` |
| `sessions.unconnected` | `{}` | `{sessions: [{pid, cwd, startedAt}]}`: Claude Code processes with no hook connection. After a daemon restart, a terminal session of an earlier run (its latest `session.started` pid, for a process started no later than that event) is not listed while it waits for its next hook. |
| `hook.wait` | `{holdId}` | `{output?}`, like `hook.report` |

Pausing a session pauses the session and all its subagents; resuming it resumes them. `agent.result` text is stored redacted. The daemon scans the process table every 10 s for `sessions.unconnected`, only while at least one approvals-capable client is connected.

**Events.** `subagent.started` (`parentAgentId`, `sessionAgentId`, `claudeAgentId`, `subagentType?`, `description`, `model?`, `background`, `toolUseId?`, `transcriptPath?`), `subagent.result` (`text`, `status`), `pause.requested` (`deadline`) and `pause.released` (`reason`: `resumed`, `stopped`, `ceiling` or `ended`). `message.user` carries `handback: <subagent agent id>` when the turn hands a background subagent's result back to the session (its prompt starts `<task-notification>`; the `<task-id>` is Claude's `agent_id`). Show it as a subagent result, not as a message from the developer.

**Holds.** Pausing one agent holds only that agent's next `PreToolUse`; the session and other subagents keep running (ADR-0003 finding 9).

1. `subvisor hook` sends `hook.report` for the `PreToolUse`. If the agent is pausing, the answer is `{hold: "<id>"}` instead of an output.
2. `subvisor hook` then sends `hook.wait {holdId}` on the same connection and waits. The agent is `paused`.
3. `agent.resume`, `agent.stop`, the ceiling or the end of the agent answers it. `{}` lets the call go ahead. After stop, `output` is a `permissionDecision: "deny"` with the stop reason, so Claude Code ends that agent's work.

```jsonc
// subvisor hook -> daemon
{"jsonrpc":"2.0","id":7,"method":"hook.report","params":{"event":"PreToolUse","hooksTemplate":2,"payload":{"session_id":"<uuid>","agent_id":"a392f14a922872f72","agent_type":"general-purpose","tool_name":"Bash","tool_input":{"command":"echo A-2"},"tool_use_id":"toolu_01..."}}}
// daemon -> subvisor hook (the agent was pausing)
{"jsonrpc":"2.0","id":7,"result":{"hold":"3f0c2b1e-..."}}
// subvisor hook -> daemon, same connection
{"jsonrpc":"2.0","id":8,"method":"hook.wait","params":{"holdId":"3f0c2b1e-..."}}
// ... later, a client calls agent.resume; the daemon answers the wait
{"jsonrpc":"2.0","id":8,"result":{}}
// after agent.stop, instead:
{"jsonrpc":"2.0","id":8,"result":{"output":{"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"deny","permissionDecisionReason":"Subvisor: the developer stopped this subagent. Do not run any more tools. Reply now with what you have so far."}}}}
```

- **Ceiling.** The daemon releases a hold after 3540 s (60 s before the hook's 3600 s timeout) and records `pause.released {reason: "ceiling"}`. `pauseDeadline` is that time.
- **Fail-open.** If the daemon is gone, `subvisor hook` exits 0 with no output (within 500 ms when there is no daemon). If the connection of a `hook.wait` drops, the hold is dropped and the call goes ahead; the agent stays `pausing` with the deadline it was given, so its next call holds until then at most (a call after the deadline goes ahead and ends the pause with `pause.released {reason: "ceiling"}`). A pause still open after a daemon restart is restored from the log and holds the agent's next call, until its deadline at most.
- **Released before `hook.wait`.** A hold released between `hook.report` and `hook.wait` keeps its answer for about 60 s, so the wait still gets it (including a stop's deny). An unknown or already-claimed hold id answers `{}` at once.
- **Stop.** `agent.stop` on a subagent is a soft stop: its held or next tool call is denied with the stop reason above, and the session continues. A permission request it waits on is denied with the same reason (`approval.resolved {by: "agentStopped", decision: "deny"}`), a terminal session's subagent's too: Claude Code closes its own prompt and the subagent winds down. Stop on a terminal session stops the main thread and every running subagent the same way (each at its next tool call); a Subvisor-run session is killed, which ends its subagents. A Stop on a pausing or paused agent releases it with `pause.released {reason: "stopped"}`.
- **Stale subagents.** A subagent with no hook from it for 30 minutes, in a session with no hook or stream event for 30 minutes, is set to `ended` with reason `no activity` (checked every 60 s). Subagents that are pausing, held or waiting for an approval are never swept. A subagent sitting at a terminal-only permission prompt in a fully silent session can still be ended this way (it looks the same as a dead one).
- **Subvisor-run turns with background subagents.** A turn is over when every message Subvisor wrote has been replayed and its `result` has arrived, and no `local_agent` task is running (ADR-0003 findings 9b/9c). Only `local_agent` tasks count; background shells (`local_bash`) do not hold off `done`, `idle` or the exit of `subvisor run`. A `result` that arrives with nothing pending closes a handback turn and is not an error.
- **Latency.** The `PreToolUse` round trip for a Subvisor-run agent (`subvisor hook` to the daemon and back, no hold) measured p50 3.5 ms and p95 4.3 to 4.7 ms (debug build, Apple M4 Pro), against 2.9 ms p95 for a hook that never contacts the daemon.

## Approvals

**Who waits.** A terminal session's request waits for an approvals-capable client for the configured timeout (`settings.terminalApprovalTimeoutSecs`, default 30 s), and not at all if none is connected. A Subvisor-run agent's request waits until answered if the agent was dispatched (or taken over) by an approvals-capable client, or if one is connected when the request arrives; otherwise (`subvisor run` with no IDE) it is not asked and the CLI denies it.

**One card per request.** If the same request of a Subvisor-run agent is reported twice (two copies of the hooks plugin), the daemon joins them: one approval, one answer.

**Labels for `approval.resolved`.** `decision` is `none` (no answer was returned to Claude Code) except when `by` is `client` (`allow` or `deny`), or when a Subvisor-run agent's request, or any subagent's request when the subagent is stopped, ends as `agentStopped` (`deny`).

| `by` | Terminal session (`origin: terminal`) | Subvisor-run agent (`origin: subvisor`) |
|---|---|---|
| `client` | "Approved" / "Denied" | "Approved" / "Denied" |
| `answeredInTerminal` | "Answered in terminal" | not used |
| `hookDisconnected` | "Answered in terminal" (the terminal prompt was answered, or the session went away) | "Timed out" (the hook's connection dropped, e.g. Claude Code's 1 h hook timeout) |
| `timedOut` | "Timed out — answer in terminal" | "Not asked: no approvals client connected (denied)" |
| `agentStopped` | "Agent stopped" | "Agent stopped" |

## IDE context

`task.dispatch.context` (`file`, `selection`, `diagnostics`, `branch`) is delivered to the agent as part of its first user message: the daemon appends a blank line and an `<ide-context>` block to `prompt` (lines `File:`, `Branch:`, `Selection (lines a-b):` in a code fence that is longer than any backtick run in the text, `Diagnostics:` as `- <severity> line <n>: <message>`; absent parts are omitted). Values are inserted verbatim. With no context, or an empty one, the prompt is sent unchanged. A block over 200,000 characters has the selection text truncated first, then the diagnostics, each marked `… (truncated)`. The `message.user` event for that first message records exactly the text the agent received (after the usual redaction). `resumeSessionId` dispatches are unaffected unless they carry context.

## Worktrees

With `worktree: true`, `task.dispatch` creates `<repoRoot>/.subvisor/worktrees/<agentId>` on a new branch `subvisor/<agentId>` and runs the agent at `cwd`'s place in it: dispatching from `<repoRoot>/app` runs the agent in `<repoRoot>/.subvisor/worktrees/<agentId>/app` (created if git doesn't track it; the worktree root if `cwd` can't be placed in the repository). The agent's `cwd` is that directory, `worktreePath` the worktree and `repoRoot` the original checkout's root. A context `file` relative to the dispatch `cwd` therefore names the same file in the worktree; an absolute one still points into the original checkout. To find "this project's" worktree agents, match `repoRoot` against the project's repository root, not `cwd` against the project directory.
