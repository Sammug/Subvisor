# M1 follow-ups

Minor findings from the M1a (daemon) and M1b (Android Studio plugin) reviews that were deliberately deferred. None blocks use. Copied from the execution ledgers on 2026-12-04.

## M1a (daemon)

- **Task 2:** PRIORITY_CAPACITY comment overclaims (conn.rs:37-39)
- **Task 2:** duplicated test helpers src/conn/tests.rs vs tests/server.rs
- **Task 2:** redundant assertion conn_closed_token test; docs/m0-follow-ups.md "Server" item stale
- **Task 2:** minor (deferred → T3 dispatch): timed-out teardown aborts the OUTER agent task → can lose a terminal event mid-publish; abort only the inner adapter task (m0 follow-up "Supervisor timeout path").
- **Task 2:** minor (deferred → T9): docs/m0-follow-ups.md "Server" first item resolved — strike it.
- **Task 3:** pending/outstanding assume one result per user message (note in ADR-0002); supervisor wiring of plugin_dir/resume untested; no conversation test ending Failed; no stdin escaping test.
- **Task 4:** approval.resolved may land after terminal state; hook flow JoinError swallowed w/o log; hooks.rs module doc overclaims; fragile tests (.skip(3), sleep(50ms) proxy); allow logged though hook dropped
- **Task 5:** minor (deferred → T9): canonicalized helm path pins versioned Homebrew path; find_helm doesn't check exec bit; mode assertions incomplete; compactness check weak; stderr silence untested
- **Task 5:** hook_fails_open_no_daemon 500 ms bound flaked once on cold start — consider measuring after warm-up or 1 s bound
- **Task 5:** dead Command::Hook arm in main; stale tmp file on failed rename
- **Task 6:** Stopping path settles all pending approvals of the agent; NoWait adds two state events per prompt; vague reconcile log; ended/killed terminal sessions come back on stray hooks (T7 to decide).
- **Task 6:** last_pre_tool single slot — parallel PreToolUse can overwrite the one a PermissionRequest correlates with (consider small map keyed by name+input)
- **Task 7:** messages recorded injected before delivery known; soft stop leaves open IDE card; take-over uses latest-hook cwd (unverified drift); late non-SessionEnd hooks re-register ended session; double session.ended on real take-over (clients key on takenOverBy).
- **Task 7:** late "signalled" end may hit a re-registered session in the until_exit window; queued messages lost if take-over fails after SessionEnd; Stop during failed-ending window delays delivery. (SIGINT-while-idle exit IS verified: ADR-0003 spike G, 1.3 s.)
- **Task 8:** exclude append not atomic across parallel first dispatches; changed_files porcelain quoting; 2 extra git spawns per dispatch
- **Task 8:** dispatch future dropped between add and cleanup could orphan a worktree (dispatch runs in a spawned request task; consider detaching); failed dispatch leaves stale registry entry; weak final assertion in add_rejects_unsafe_agent_ids.
- **Task 9:** "already" substring match lenient (verify real wording in exit check); README:43 stale "until Helm approvals land"; m0-follow-ups intro wording; hook.rs bounds comment placement; managed-settings drop-ins/Windows not read.
- **Final:** minor (deferred → M1b): approval.requested events stored before af3a704 lack agentId/requestedAt — plugin decodes leniently; joiner shares first hook's fate (note in protocol-notes); spec §5.4 row header wording; e2e relies on repeated hello.

## M1b (plugin)

- Task 1: CI gate for new deprecated usages beyond DefaultImpls baseline; Gradle 10 deprecation warnings uninvestigated; runIde workaround comment; quicktype header boilerplate; CI timeout-minutes.
- Task 2: cancellable await on shared socket future / mid-send cancel (RpcClient.kt:157,166); reader death → zombie connection (wrap loop); per-agent stream retries every 1 s without backoff; stale CONFLATED wake token; vacuous map-key assertion; no IT for approvals resync after restart or live unknown-kind skip.
- Task 3: settings page connected snapshot; dead bundle keys; no setsid; log perms/rotation; stop no escalation; N balloons on autoStart; Windows unsupported note; helm.xml roaming; "Starting…" while Connecting-backoff (verify in runIde).
- Task 4: pendingSelect never expires; RPCs on HelmAppScope capture project (use project-scoped); O(n²) delta concat / whole Text replace; list rebuild churn every 250 ms; leftovers (unused key, duplicated term_ prefix, "Session ended ()", OpenHelmAction literal id); runWriteAction via Dispatchers.EDT untested.
- Task 4: stick flag may clear on deferred layout events (check in click-through with a large burst); busy not cleared on project-close cancellation (panel disposed anyway).
- Task 5: seen-set eviction at 1000 comment.
- Task 5: closing-window race could post into a closing project (keep a `closing` set); no retry after an exception in decide; balloon answer cancelled if its project closes mid-send; done-set 1000 cap; dismissed balloon not re-posted on project close.
- Task 6: collect context before the daemon gate (snapshot selection at right-click); use ProblemNode.getSeverity() when ≥0; dispatch timeout may duplicate agents; concurrent sends unguarded; friendly copy for WORKTREE_ERROR; test gaps (SELECTED_ITEM extraction, start() still called when already starting).
- T6b (daemon context): complete (commits adc29cb..51c2520, review clean — Approved). misleading truncation marker when only diagnostics overflow; file/branch fields uncapped (1 MiB WS cap bounds); quadratic diagnostics loop; delimiter spoofing doc note; tests for non-ASCII truncation / resume unchanged.
- Task 7: hand-parsed HooksStatus treats missing `installed` as false (was null); no tests for fallback dialog text / stderr+stdout join.

## Not yet verified

- CI has never run (no git remote): daemon, protocol-codegen, helm-binaries and plugin jobs.
- Plugin UI has not been clicked through in a running IDE by a human (see the hands-on checklist in the M1b handover).
- `helm hooks install` against the real Claude Code has not been run on the developer's machine (needs consent: it registers a Claude Code plugin).
- The approvals-unavailable banner can't say why (the daemon reports only a boolean).
