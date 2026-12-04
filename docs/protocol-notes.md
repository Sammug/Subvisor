# Protocol notes for client authors

Short, practical notes on `helmd`'s JSON-RPC protocol for anyone writing a client (first: the M1b Android Studio plugin). The types are in `daemon/crates/helm-protocol/src/` and generated into `protocol/generated/` (Kotlin, TypeScript). The method list is in the [README](../README.md#rpc-methods).

## Connecting: snapshot, then subscribe

1. `session.hello {client, protocol: 1, approvals: true}`. Only a client that says `approvals: true` counts as able to answer approvals (see [Approvals](#approvals)).
2. `agents.list` returns `{agents, lastSeq}`. `lastSeq` is read before the snapshot is taken.
3. `events.subscribe {afterSeq: lastSeq}`: replays every event newer than the snapshot, then streams live ones. Nothing is missed and nothing is applied twice.
4. `approvals.list`: the pending approvals. Merge with `approval.requested` / `approval.resolved` events by `approvalId` (a request can show up in both).

Repeat all four after every reconnect.

**Reconnect rule (the Android Studio plugin does this; do not "fix" it).** Seqs only grow within one event log, so after a reconnect a client that has already folded events up to `seenSeq` subscribes with `afterSeq = seenSeq`, not `lastSeq`, when `seenSeq <= lastSeq`. Agents it knows but that `agents.list` no longer returns (for example agents of an earlier daemon run, or ones the list omits) are kept and caught up from the replayed events; agents that are listed come from the snapshot, and replayed events up to the snapshot's `lastSeq` are ignored for them. Pending approvals always come from `approvals.list`. Only if `seenSeq > lastSeq` (a different event log) does the client drop what it had and start from `lastSeq`. Dropping known agents on every reconnect makes finished agents vanish when the daemon restarts; subscribing from `lastSeq` loses events for kept agents.

## Error codes

Every method can also return the standard JSON-RPC errors: `PARSE_ERROR` (-32700), `INVALID_REQUEST` (-32600), `METHOD_NOT_FOUND` (-32601), `INVALID_PARAMS` (-32602, malformed params), `INTERNAL_ERROR` (-32603, e.g. a store failure or more than 64 requests in flight on one connection) and, before `session.hello`, `HELLO_REQUIRED` (-32005).

| Method | Helm-specific errors |
|---|---|
| `session.hello` | `PROTOCOL_MISMATCH` -32004 |
| `task.dispatch` | `UNKNOWN_PROVIDER` -32003; `INVALID_PARAMS` (bad `model` or `resumeSessionId`); `INVALID_CWD` -32006; `NOT_A_REPO` -32013 (`worktree: true` outside a git repository); `WORKTREE_ERROR` -32012; `INTERNAL_ERROR` while the daemon shuts down |
| `agents.list`, `approvals.list`, `hook.report` | none |
| `agent.kill` | `AGENT_NOT_FOUND` -32001; `NOT_SUPPORTED_FOR_ORIGIN` -32009 (terminal session: use `agent.endSession`); `AGENT_NOT_RUNNING` -32002 (already ended) |
| `agent.stop` | `AGENT_NOT_FOUND`; `AGENT_NOT_RUNNING` (terminal session not in a turn, i.e. `idle` or `created`; Helm-run agent already ended) |
| `agent.inject` | `AGENT_NOT_FOUND`; `AGENT_NOT_RUNNING` (ended, finishing, or a terminal session being ended or taken over); `INBOX_FULL` -32015 (64 undelivered messages) |
| `agent.finish` | `AGENT_NOT_FOUND`; `NOT_SUPPORTED_FOR_ORIGIN` (terminal session); `AGENT_NOT_RUNNING` |
| `agent.endSession` | `AGENT_NOT_FOUND`; `NOT_SUPPORTED_FOR_ORIGIN` (Helm-run agent, or any agent on Windows); `AGENT_NOT_RUNNING` (ended, or another End session / Take over in progress); `NO_PROCESS` -32010 (no verified `claude` pid); `PROCESS_DID_NOT_EXIT` -32014 (survived SIGINT and SIGTERM) |
| `agent.takeOver` | `AGENT_NOT_FOUND`; `NOT_SUPPORTED_FOR_ORIGIN`; `TAKEOVER_FAILED` -32011 for everything else, with `data: {sessionId, cwd}` when known so you can offer `claude --resume <sessionId>` in `cwd` |
| `approval.respond` | `INVALID_PARAMS` (`decision: "none"`); `APPROVAL_NOT_FOUND` -32007; `APPROVAL_RESOLVED` -32008 (someone answered first, or it was settled otherwise) |
| `worktree.remove` | `AGENT_NOT_FOUND`; `INVALID_PARAMS` (agent still active, or has no worktree); `WORKTREE_ERROR` (`data.changedFiles` lists uncommitted files when the worktree is dirty and `force` is false) |
| `settings.get`, `settings.set` | none beyond the standard ones |

`agent.endSession` can take up to 10 s (2 × the 5 s grace). `agent.takeOver` takes as long, plus the new agent's start.

## Events: ordering you can rely on, and some you cannot

- **Take over emits two `session.ended` events** on the terminal session. The first has the end reason (`"signalled"`, or the `SessionEnd` reason) and is followed by `state: ended`. The second, after the new agent exists, has `reason: "taken over"` and `takenOverBy: <new agentId>`. Follow `takenOverBy` to the new agent.
- **`approval.resolved` may arrive after the agent's terminal `state`** (e.g. `killed`): the hook publishes it when its wait ends, which can be after the kill was recorded. Close the card whenever it arrives.
- Each approval has exactly one `approval.requested` and one `approval.resolved`, in that order.
- `approval.requested` carries the same fields as an `Approval` from `approvals.list` (`approvalId`, `agentId`, `toolName`, `toolInput`, `filePath`, `origin`, `requestedAt`), but its `toolInput` is redacted (it is stored). `approvals.list` returns the unredacted input, held in memory only: show that on the card and in the diff.

## Approvals

**Who waits.** A terminal session's request waits for an approvals-capable client for the configured timeout (`settings.terminalApprovalTimeoutSecs`, default 30 s), and not at all if none is connected. A Helm-run agent's request waits until answered if the agent was dispatched (or taken over) by an approvals-capable client, or if one is connected when the request arrives; otherwise (`helm run` with no IDE) it is not asked and the CLI denies it.

**One card per request.** If the same request of a Helm-run agent is reported twice (two copies of the hooks plugin), the daemon joins them: one approval, one answer.

**Labels for `approval.resolved`.** `decision` is `none` (no answer was returned to Claude Code) except when `by` is `client` (`allow` or `deny`) or when a Helm-run agent's request ends as `agentStopped` (`deny`).

| `by` | Terminal session (`origin: terminal`) | Helm-run agent (`origin: helm`) |
|---|---|---|
| `client` | "Approved" / "Denied" | "Approved" / "Denied" |
| `answeredInTerminal` | "Answered in terminal" | not used |
| `hookDisconnected` | "Answered in terminal" (the terminal prompt was answered, or the session went away) | "Timed out" (the hook's connection dropped, e.g. Claude Code's 1 h hook timeout) |
| `timedOut` | "Timed out — answer in terminal" | "Not asked: no approvals client connected (denied)" |
| `agentStopped` | "Agent stopped" | "Agent stopped" |

## IDE context

`task.dispatch.context` (`file`, `selection`, `diagnostics`, `branch`) is delivered to the agent as part of its first user message: the daemon appends a blank line and an `<ide-context>` block to `prompt` (lines `File:`, `Branch:`, `Selection (lines a-b):` in a code fence that is longer than any backtick run in the text, `Diagnostics:` as `- <severity> line <n>: <message>`; absent parts are omitted). Values are inserted verbatim. With no context, or an empty one, the prompt is sent unchanged. A block over 200,000 characters has the selection text truncated first, then the diagnostics, each marked `… (truncated)`. The `message.user` event for that first message records exactly the text the agent received (after the usual redaction). `resumeSessionId` dispatches are unaffected unless they carry context.

## Worktrees

With `worktree: true`, `task.dispatch` creates `<repoRoot>/.helm/worktrees/<agentId>` on a new branch `helm/<agentId>` and runs the agent at `cwd`'s place in it: dispatching from `<repoRoot>/app` runs the agent in `<repoRoot>/.helm/worktrees/<agentId>/app` (created if git doesn't track it; the worktree root if `cwd` can't be placed in the repository). The agent's `cwd` is that directory, `worktreePath` the worktree and `repoRoot` the original checkout's root. A context `file` relative to the dispatch `cwd` therefore names the same file in the worktree; an absolute one still points into the original checkout. To find "this project's" worktree agents, match `repoRoot` against the project's repository root, not `cwd` against the project directory.
