# M0 follow-ups

Known issues left after M0 (the walking skeleton). None blocks colleagues from using Helm. Each one was found during review and deliberately deferred. Ordered by what to do first.

## Do first

- **Flaky-prone test:** `cancel_kills_process_group` uses a fixture that ends with a `result` line, so the post-result deadline (500 ms) can beat the cancel on a slow CI runner. Switch it to `no_result.jsonl`.
- **Unbounded wait:** if Claude Code closes stdout without a `result` line but keeps running, `child.wait()` has no bound. `helm kill` and daemon shutdown still recover it.
- **`helm run` output order:** the trailing newline goes to stdout *after* the final state line goes to stderr, so the two are glued together in a terminal. Write the newline before any stderr line once text has been streamed.
- **Supervisor timeout path:** a kill timeout aborts the *outer* agent task. That can drop an in-flight terminal publish, and the inner adapter isn't awaited. Abort only the inner task, and keep a clonable `AbortHandle` in the entry so later kills can abort if the first kill's future is dropped.
- **Shutdown racing dispatch:** an agent is registered as `created` before that event is persisted, so a `killed` event can land before `created`. A `shutting_down` flag should reject new dispatches.
- **Post-lock liveness probe:** a stale `daemon.json` whose port is now used by an unrelated process makes helmd refuse to start. The lock is authoritative, so drop the probe or check pid liveness.

## Docs

- `nohup helmd` no longer survives closing the terminal, because SIGHUP now triggers a graceful shutdown. Use `setsid helmd` or `disown`.
- Redaction works per event. A secret split across streamed deltas is not caught. The database is 0600, like Claude Code's own transcripts.
- CI artifacts: a `v*` tag builds binaries but creates no GitHub Release.

## Later

- **Process handling:**
  - Non-UTF-8 stdout from `claude` aborts the run without the stderr tail.
  - A spawn failure caused by a bad cwd is attributed to `claude`.
  - The adapter's "not found" message is misleading when `HELM_CLAUDE_BIN` is set but invalid.
  - A relative `HELM_CLAUDE_BIN` resolves against the agent's cwd.
- **Model names:** model validation rejects suffixes like `[1m]`. Unverified whether Claude Code accepts them.
- **Store:**
  - Per-event fsync under a global lock (set `synchronous=NORMAL` once agents run in parallel).
  - The optional agent filter likely bypasses the index.
  - Unknown `kind` rows fail a whole replay page.
  - No `rerun-if-changed` on migrations.
  - A pre-existing 0644 db keeps 0644 sidecars until the post-migrate chmod.
- **Server:**
  - `agent.kill` and `task.dispatch` are awaited inside the connection's reader loop (up to about 13 s).
  - A replacing `events.subscribe` can still deliver already-queued old notifications after its response.
  - Serialization failures send `params: null`.
- **Client and CLI:**
  - Unbounded client event channel.
  - Non-numeric response ids are dropped.
  - A corrupt `daemon.json` reports a protocol error instead of "not running".
  - `helm tail | head` panics on a closed pipe.
  - `helm tail` with no args replays the whole database.
  - There is no `helm ps`.
  - Only `\n` is escaped in event summaries.
- **Protocol and codegen:**
  - Generated names leak (`EventSchema`, `RPCResponseSchema`).
  - TS interfaces have index signatures.
  - The drift check misses untracked generated files.
  - No payload-struct deserialization tests.
  - Kotlin output has not been compiled yet (it gets compiled in M1).
- **Tests:**
  - The seq-order bus test would likely pass without the mutex.
  - The integration lag test doesn't actually lag (a unit test covers it).
  - The after-normal-exit group-kill test doesn't reach its path.
  - Several coverage gaps are listed in the review notes.
- **Platforms:** Windows can't find `claude` without `--claude-bin` and is not tested in CI. Job Objects are not used.
