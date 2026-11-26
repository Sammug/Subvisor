# Helm — Multi-Provider AI Agent Control Plane & IDE Governance Studio

**Owner:** Sammug
**Date:** 26 Nov 2026
**Status:** Draft plan — implementation not started (rev 3: Rust daemon confirmed; plugin stays Kotlin)

---

## 1. What we're building

A local-first **control plane** that runs, watches, steers and governs AI agents — cloud API agents (Anthropic, OpenAI, Gemini) and local CLI coding agents (Claude Code, Gemini CLI, Codex CLI) — from one place, with the developer's IDE as the main context source and approval surface.

Agents are treated as steerable processes, not log streams: pause, inspect, swap tools/instructions, rewind, fork, approve edits.

### Core user story (first usable slice)

> "I highlight a failing function in Android Studio, right-click → *Send to Helm agent*. A Claude agent picks it up with the code, the compiler errors and the branch. It proposes an edit; I see it in the native diff viewer, click Approve, and Helm runs the Gradle test task to confirm it passes."

### Non-goals (for now)

- Hosted/multi-tenant SaaS. Helm runs on the developer's machine; a team/server mode is a later decision.
- Building our own coding agent. We wrap and govern existing ones and run a thin agent loop only for raw cloud API agents.
- Replacing the IDE's own AI assistants.

---

## 2. Decisions so far

| Area | Decision |
|---|---|
| Project name | `helm` (daemon binary `helmd`, CLI `helm`) |
| Orchestrator daemon | **Rust** (tokio, axum, SQLite via sqlx) — separate process, talks to the IDE over a local socket |
| Web Command Center | **React + TypeScript** (Vite) |
| JetBrains plugin | **Kotlin**, IntelliJ Platform Gradle Plugin **2.x** (logitcat-intellij uses 1.x; 2.x is the supported line for 2024.2+ IDEs incl. Android Studio) |
| VS Code / Cursor extension | TypeScript (Phase 4) |
| Wire protocol | JSON-RPC 2.0 over WebSocket on `127.0.0.1`, token-authenticated |
| Protocol source of truth | Rust types → JSON Schema (`schemars`) → generated Kotlin (plugin) and TS (web/VS Code) types |
| Persistence | SQLite (event log, checkpoints, policies, skills registry) |
| Tool plumbing | MCP everywhere (official Rust `rmcp` SDK) |
| Build | Cargo workspace (daemon) + Gradle (plugin) + pnpm (web/VS Code), one monorepo |
| Distribution | Static `helmd` binaries per OS/arch, bundled inside the plugin zip (see §3.4) and also installable standalone |

---

## 3. Architecture

```
 ┌───────────────────┐   ┌──────────────────┐   ┌───────────────────┐
 │ JetBrains plugin  │   │ Web Command Ctr  │   │ VS Code ext (P4)  │
 │ (Kotlin)          │   │ (React)          │   │ (TS)              │
 └────────┬──────────┘   └────────┬─────────┘   └────────┬──────────┘
          │  JSON-RPC / WebSocket (127.0.0.1, bearer token)  │
          └───────────────────────┼──────────────────────────┘
                         ┌────────▼─────────┐
                         │      helmd       │  Rust daemon
                         │ ─ Session/Agent supervisor (lifecycle FSM)
                         │ ─ Event bus + normalizer
                         │ ─ Policy engine (firewall, breakers, budgets)
                         │ ─ Skill registry (MCP + SOP)
                         │ ─ MCP gateway (proxy all tools)
                         │ ─ Checkpoint store / worktree manager
                         │ ─ Cost & resource meter
                         └──┬──────────┬──────────┬──────────┘
            ┌───────────────┘          │          └─────────────────┐
   ┌────────▼────────┐      ┌──────────▼─────────┐      ┌───────────▼─────────┐
   │ Cloud adapters  │      │ CLI adapters       │      │ IDE tool provider   │
   │ Anthropic/OpenAI│      │ Claude Code /      │      │ (diagnostics, build,│
   │ /Gemini (own    │      │ Gemini CLI / Codex │      │ diff approval via   │
   │ agent loop)     │      │ (subprocess+hooks) │      │ plugin, exposed as  │
   └─────────────────┘      └────────────────────┘      │ MCP tools)          │
                                                        └─────────────────────┘
```

### 3.1 Key design ideas

1. **Event-sourced core.** Every agent action is an append-only event (`helm.event.v1`). The UI, cost meter, loop detector and checkpoints are all projections of the event log. Rewind = replay to event N.
2. **Helm owns the tool boundary.** Every agent — cloud or CLI — reaches tools *through* Helm's MCP gateway. That one choke point gives us the firewall, approvals, hot-swap of tools, loop detection and audit in one place regardless of vendor.
3. **Two control depths, stated honestly.**
   - *Own-loop agents* (raw cloud APIs): Helm runs the loop, so pause/swap/rewind/model-swap are exact.
   - *Wrapped agents* (CLI tools): Helm controls at the tool-call boundary (hooks / permission gateway / MCP proxy) and the process level. Rewind and model-swap are best-effort (session resume/fork + worktree snapshot). The UI shows each agent's capability level.
4. **IDE is a tool provider.** The plugin registers IDE capabilities (diagnostics, build, tests, diff approval) with helmd, which exposes them to agents as MCP tools (`ide.diagnostics`, `ide.run_gradle_task`, `ide.propose_edit` …).

### 3.2 Agent lifecycle (FSM)

`Created → Running ⇄ AwaitingApproval → Running ⇄ Paused → Running → Completed | Failed | Killed`
plus `Forked(from: checkpoint)`.

Pause semantics per adapter:

| Adapter | Graceful pause | Hard stop |
|---|---|---|
| Cloud own-loop | At next turn/tool boundary; mid-stream = cancel stream, keep partial text as a draft, resume re-requests | Drop HTTP stream |
| Claude Code | Hold the next `PreToolUse` hook / permission request until resume | SIGINT → SIGKILL after grace |
| Gemini CLI / Codex | Hold next tool call at MCP gateway / approval hook | SIGINT → SIGKILL |
| Any process | Optional SIGSTOP "freeze" (warn: upstream timeouts) | — |

### 3.3 Repo layout (planned)

```
helm/
├── PLAN.md
├── protocol/                 # generated JSON Schemas + golden fixtures
├── daemon/                   # Rust cargo workspace
│   ├── crates/
│   │   ├── helm-protocol/    # wire types, schemars → JSON Schema
│   │   ├── helm-core/        # supervisor, FSM, event bus
│   │   ├── helm-store/       # SQLite (sqlx), migrations, projections
│   │   ├── helm-adapters/    # anthropic, openai, gemini, claude_code, gemini_cli, codex
│   │   ├── helm-mcp/         # MCP gateway (client + server via rmcp)
│   │   ├── helm-policy/      # firewall rules, breakers, budgets
│   │   ├── helm-worktree/    # git worktree + snapshot refs
│   │   └── helm-server/      # axum WS/HTTP, auth, static web assets
│   └── bins/ helmd, helm (CLI, clap)
├── ide/
│   ├── jetbrains/            # Kotlin plugin (Phase 1) — uses generated Kotlin protocol types
│   └── vscode/               # TS extension (Phase 4)
├── web/                      # React command center (Phase 3)
├── skills/                   # sample Skill+SOP packages
└── docs/                     # ADRs, protocol reference
```

### 3.4 How the Rust daemon works with Android Studio / IntelliJ

JetBrains plugins must be JVM code, so the plugin is Kotlin; the Rust daemon runs **beside** the IDE as its own process. This is the same pattern rust-analyzer, gopls and other language servers use with IDEs.

1. **Shipping:** the plugin zip contains `helmd` for macOS (arm64, x64), Windows x64 and Linux x64/arm64, built in CI with `cargo-zigbuild` / cross. macOS binaries are codesigned + notarized; Windows signed. (Alternative if zip size matters: download the matching binary on first run and verify its SHA-256.)
2. **Startup (manual by default — the developer starts it from the IDE):**
   - On project open the plugin does **not** start anything. It only checks `~/.helm/daemon.json` to see whether a daemon is already running (started earlier from another IDE window, the web UI or `helm start` in a terminal). If one is, it connects quietly; if not, the status bar shows **Helm: Stopped**.
   - The developer starts it with **Start Helm** — from the status-bar widget, the Helm tool window, or *Tools → Helm → Start Daemon*.
   - If the developer uses an action that needs the daemon while it's stopped (e.g. *Fix with Helm*), the plugin shows a prompt: "Helm isn't running — Start now?" rather than failing.
   - What happens on Start: the plugin launches the bundled `helmd` in the background (`GeneralCommandLine`, off the UI thread), shows **Helm: Starting…**, and waits (up to ~10 s) for `helmd` to write `~/.helm/daemon.json` with its port and token. It then connects and the status turns **Helm: Running**. On timeout it shows the daemon's log path and a Retry button. *This is the only "wait" in the flow — the plugin waiting for the daemon it just launched to be ready.*
   - Optional setting **Start Helm automatically when a project opens** — off by default.
   - One daemon serves all open projects and IDEs (Android Studio + IntelliJ at once is fine).
3. **Talking:** JSON-RPC over `ws://127.0.0.1` with the token. Kotlin types are generated from the daemon's JSON Schema, so the two sides can't drift (CI fails on schema drift).
4. **Lifetime:** **Stop Helm** in the same widget/menu stops it (asks for confirmation if agents are still running). Closing the IDE does not stop it by default, since agents may still be working; a setting can change that, and `helm stop` or an idle timeout also shut it down.
5. **Why not embed Rust in the IDE via JNI:** a native crash would take down Android Studio, and debugging is harder. A separate process isolates failures and lets the web UI, CLI and VS Code share the same daemon.

Nothing here depends on Android Studio specifics beyond the plugin itself; Android Studio is an IntelliJ-platform IDE, so the same plugin targets both.

### 3.5 Detecting local CLI agents (Claude Code first) and their context

Helm treats CLI agents in two groups:

**A. Managed — agents Helm launches (full control).** This is the main path.
- *Discovery of the tool:* on start, `helmd` looks for `claude` (then `gemini`, `codex`) on `PATH` and common install locations, runs `--version`, and shows each as Available / Not installed / Needs login in the UI. Paths can be overridden in settings.
- *Launch:* Helm spawns Claude Code headless in the agent's worktree with streaming JSON input/output, an MCP config pointing at Helm's gateway, and a settings file whose hooks call `helm hook` (which forwards to the daemon). The session id comes from the first `init` event.
- *Context:* Helm knows everything because it supplied it — the prompt, IDE context (file, selection, diagnostics, branch), enabled skills/SOPs — plus what the stream reports: messages, tool calls, token usage, cost. Claude Code still loads the repo's own `CLAUDE.md` and settings as normal.

**B. External — sessions the developer started themselves in a terminal (observe, limited control).**
Helm cannot take over a process it didn't start, so it detects and observes these through three sources, all opt-in:
1. **Hooks (best source, live).** With the developer's consent, Helm adds hook entries to `~/.claude/settings.json` (backed up first, removable via *Helm → Disconnect Claude Code*). Session start/end, prompt submit, before/after each tool call and stop events then report to `helmd` with the session id, working directory and transcript path. The daemon shows the session within a second of it starting. Because the before-tool hook can block or ask, Helm's firewall and approval cards also work for these sessions. If `helmd` is stopped, `helm hook` exits immediately and allows the action, so Claude Code is never slowed down or blocked by Helm being off.
2. **Session transcripts (history & usage).** Claude Code keeps per-session JSONL transcripts under `~/.claude/projects/…`. Helm reads them (read-only, local only) to show the conversation, tool calls, token use and an estimate of how full the context window is.
3. **Process scan (fallback).** `sysinfo` lists running `claude` processes and their working directories to flag "running, not connected to Helm" sessions.
- *Adopt:* once the developer exits the terminal session, Helm can resume it as a managed agent (Claude Code's resume-by-session-id), gaining full control from that point.
- *Limits shown in the UI:* external sessions can't be paused mid-turn, have skills hot-swapped, or be rewound — only approved/blocked at tool calls (with hooks) and observed.

**Gemini CLI / Codex CLI:** same two-group model; each has its own config dir, session logs and approval/hook mechanism, which differ in detail.

**Verify at implementation time:** hook event names and payload fields, transcript location and format (internal and undocumented — treat as best-effort and version-gate the parser), and headless flags change between releases. Record the confirmed interface per CLI version in an ADR.

**Data handling:** transcripts contain source code and possibly secrets. They're read on the local machine only, never sent anywhere, with redaction applied before display/storage and a per-project opt-out.

---

## 4. Protocol (shared by every client)

JSON-RPC 2.0 over `ws://127.0.0.1:<port>/rpc`. Discovery file `~/.helm/daemon.json` (`port`, `token`, `pid`, `version`), mode `0600`.

**Client → daemon (requests):** `session.hello`, `task.dispatch`, `agent.pause|resume|kill|fork`, `agent.inject` (guidance message), `agent.setModel`, `skills.list|toggle`, `policy.get|set`, `approval.respond`, `checkpoint.list|restore`, `ide.registerCapabilities`.

**Daemon → client (notifications):** `event` (normalized stream), `approval.requested`, `agent.stateChanged`, `meter.update`, `ide.invoke` (daemon asks the IDE to run a capability; IDE replies with `ide.result`).

**Normalized event (sketch):**

```json
{
  "v": 1, "seq": 1042, "ts": "2026-11-26T09:14:03.120Z",
  "agentId": "ag_7f3", "taskId": "tk_19", "provider": "claude-code", "model": "…",
  "kind": "tool_call.requested",          // message.delta | reasoning.delta | tool_call.* | file_edit.proposed | usage | state | error
  "payload": { "tool": "fs.write", "args": { "path": "…" }, "risk": "high" },
  "usage": { "inTok": 0, "outTok": 0, "cacheTok": 0, "usd": 0.0 }
}
```

Versioning: `v` field + `session.hello` capability negotiation; additive changes only within a major version. Golden fixtures in `protocol/fixtures/` are tested in Rust, Kotlin and TS.

---

## 5. Phases

The concept lists the JetBrains plugin as Phase 1. The plugin needs something to talk to, so Phase 0 builds a thin "walking skeleton" daemon first. Phases 1 and 2 then proceed largely in parallel.

### Phase 0 — Walking skeleton (≈1–2 weeks)

- Cargo workspace, `helm-protocol` types, JSON Schema export, Kotlin + TS codegen pipeline.
- `helmd` (axum) with WS server, token auth, discovery file, SQLite event log.
- One adapter: **Anthropic Messages API** own-loop with streaming + one tool (`fs.read`).
- `helm` CLI: `helm run "<prompt>"`, `helm tail`, `helm kill`.
- CI: `cargo test/clippy/fmt`, schema-drift check, cross-compiled `helmd` binaries for all target OS/arch.

**Exit:** dispatch a task from CLI, watch normalized events stream, kill it, see it persisted.

### Phase 1 — JetBrains / Android Studio companion plugin

| Feature | Implementation notes |
|---|---|
| Background daemon bridge | Project-level `@Service` with a coroutine-based WS client (Ktor client or OkHttp) using the generated Kotlin protocol types; reconnect with backoff; never on EDT. Connects to an already-running daemon automatically; otherwise the developer starts/stops `helmd` from the status bar or tool window (manual by default, see §3.4). Status bar widget shows connection + active agents. |
| Context & diagnostics streamer | Active editor/selection via `FileEditorManagerListener` + `CaretListener`; Git branch via Git4Idea; diagnostics via `WolfTheProblemSolver` / `DaemonCodeAnalyzer` highlight infos + Android lint where available. Debounced, sent as `ide.context` events and served on demand as `ide.diagnostics` tool. |
| One-click task dispatch | Editor/Project View context actions ("Fix with Helm", "Explain", "Write tests"), Problems-view action on an error, status-bar quick dispatch. Popup to pick agent profile + skills. |
| Native diff + HITL approval | `file_edit.proposed` → `DiffManager.showDiff` with `SimpleDiffRequest`; Approve / Edit-then-approve / Reject actions. Apply via `WriteCommandAction` (undoable), then VFS refresh. Approval result → `approval.respond`. Tool-window queue of pending approvals. |
| Native build & test triggers | Expose `ide.run_gradle_task` / `ide.run_tests` using `ExternalSystemUtil.runTask` (Gradle) and run configurations; stream output + parsed test results back as tool results. Respect project JDK. |
| Tool window | Lightweight agent list, live log, pending approvals (full UI lives in web). |

Compatibility target: IntelliJ 2024.2+ and the matching Android Studio builds (verify exact build range at start). Plugin is "dumb": no business logic beyond IDE glue.

**Exit:** the core user story in §1 works end to end against a Phase 0 daemon.

### Phase 2 — Orchestrator daemon & multi-provider adapters

- **Adapters (one trait, many impls):** `start`, `send`, `pause`, `resume`, `kill`, `capabilities()`.
  - Cloud own-loop: Anthropic, OpenAI (Responses API), Gemini — shared agent loop, per-provider streaming parsers, tool-schema translation, usage → USD via a pricing table in config (never hard-coded).
  - Claude Code: subprocess with stream-JSON I/O, hooks / permission-prompt tool routed to Helm for approvals, session resume/fork for checkpoints.
  - Gemini CLI, Codex CLI: subprocess with their JSON/stream output modes and MCP config pointed at Helm's gateway. *Exact flags and hook surfaces change often — verify each CLI's current interface at implementation time and record it in an ADR.*
- **MCP gateway:** Helm is the only MCP server each agent sees; it fans out to real MCP servers and IDE tools, applies policy, emits `tools/list_changed` on skill toggles.
- **Lifecycle intervention:** FSM above, graceful pause, kill switch, state persisted so a paused agent survives a daemon restart (own-loop agents fully; CLI agents via session id).
- **Git worktree isolation:** each coding agent gets `.helm/worktrees/<agentId>` on branch `helm/<agentId>`; merge-back via IDE diff approval; cleanup policy. Use `git` CLI via subprocess (most faithful to the user's config/hooks); consider `gix` later.
- **Loop & budget breakers (core logic):** identical-tool-call repetition, no-progress detection, per-agent/per-task USD and token caps, wall-clock caps.
- **Resource meter:** CPU/RAM per agent process (`sysinfo`).
- **Process control:** `tokio::process` with process groups so a kill takes the whole agent tree; SIGINT/SIGSTOP/SIGCONT via `nix` on macOS/Linux, Job Objects on Windows.

**Exit:** run a Claude API planner and two CLI coding agents concurrently on one repo in separate worktrees, pause/inject/resume each, costs metered.

### Phase 3 — Web Command Center & Skill Studio

- Stack: React + Vite + TS, TanStack Query (RPC), Zustand (live event store), virtualized log lists, TS protocol types generated from the daemon's JSON Schema. Served by `helmd` at `http://127.0.0.1:<port>/`.
- **3-pane layout:** Fleet (left) · Live Inspector (center: messages, reasoning, tool calls, diffs) · Context/Controls (right: skills, policy, meters).
- **Fleet overview:** status, provider/model, stage progress, tokens, USD, context-window %, loop alerts, CPU/RAM.
- **Skill & SOP registry:** a *Skill* = `skill.toml` (MCP server ref + tools + risk defaults) + `SKILL.md` (SOP). Toggle globally or per agent, including while paused; SOP changes injected at resume.
- **Risk-tiered firewall UI:** per tool/path/command rules → `Autonomous | RequiresApproval | Disabled`; inline approval cards with diff preview; breaker configuration.

**Exit:** everything in Phases 1–2 is operable from the browser; skill toggling on a paused agent changes its next tool list.

### Phase 4 — Time travel, multi-agent workflows, VS Code

- **Checkpoints:** before every mutating action store `{eventSeq, conversation state, worktree snapshot ref (refs/helm/ckpt/<id>)}`. Timeline scrubber; restore = reset worktree + truncate/replay conversation; fork = new agent from checkpoint, optionally with a different model/provider.
- **Multi-agent handoffs:** planner agent emits a task DAG via a `helm.delegate` tool; node-graph view (React Flow) to inspect/edit/re-route nodes.
- **VS Code / Cursor extension:** same protocol; diagnostics via `vscode.languages.getDiagnostics`, diff via `vscode.diff`, tasks via `vscode.tasks`. Reuse patterns from `logitcat-vscode`.

---

## 6. Security & data handling

Helm handles source code, prompts and API keys, so these are baseline requirements, not extras:

- **Localhost only** by default; reject non-loopback binds unless explicitly configured. Bearer token on every connection; strict `Origin` check and Host-header validation (defends against DNS rebinding / browser CSRF).
- **Secrets** (provider API keys) in the OS keychain (macOS Keychain / Windows Credential Manager / libsecret via the `keyring` crate), never in config files, logs or events. Redaction filter on the event pipeline for key-like strings.
- **Least privilege for agents:** default policy = writes and shell commands require approval; network tools disabled until enabled per skill.
- **Audit log:** approvals, policy changes and kills are immutable events.
- **Data at rest:** SQLite under `~/.helm/` with `0700`; optional encryption (SQLCipher) as a later setting. Retention/purge command for transcripts.
- **No telemetry** leaves the machine. Only the user's chosen providers receive prompts.
- Supply chain: `cargo deny` / `cargo audit`, `npm audit`, Gradle dependency verification, signed release binaries.

---

## 6a. Development environment (VS Code)

The project is developed in **VS Code**. Recommended extensions are in `.vscode/extensions.json` (VS Code offers to install them on opening the folder).

| Part | VS Code support | Notes |
|---|---|---|
| Rust daemon | Excellent — rust-analyzer + CodeLLDB debugger | `cargo run -p helmd`, debug via LLDB launch config |
| Web UI (React/TS) | Excellent — ESLint, Prettier, Vitest, Playwright | `pnpm dev` with Vite proxying to `helmd` |
| VS Code extension | Native — F5 launches an Extension Development Host | Same as `logitcat-vscode` |
| JetBrains plugin (Kotlin) | **Usable but weaker** | See below |

**JetBrains plugin in VS Code:** building and running work fine from the VS Code terminal — `./gradlew buildPlugin`, and `./gradlew runIde` launches a sandbox IntelliJ/Android Studio with the plugin loaded. Debugging works by attaching VS Code's Java debugger to the sandbox IDE (`runIde --debug-jvm`, port 5005). The gap is code intelligence: VS Code's Kotlin support (JetBrains' Kotlin LSP is still early) gives weaker completion and navigation for the large IntelliJ Platform API than IntelliJ does. Options:
- **Recommended:** VS Code for everything, and open just `ide/jetbrains/` in IntelliJ IDEA Community (free) or Android Studio when doing heavy plugin work.
- VS Code only: workable since the plugin is deliberately thin; expect to lean on docs and `runIde` more.

Workspace tasks to add at M0: `daemon: run`, `daemon: test`, `web: dev`, `plugin: runIde`, `plugin: build`, plus a compound launch that starts `helmd` and the web UI together.

---

## 7. Testing strategy

- Protocol: golden fixtures round-tripped in Rust, Kotlin and TS.
- Adapters: recorded provider streams (fixtures) + a fake CLI agent binary that emits scripted stream-JSON, to test pause/kill/approval without spending tokens.
- Daemon: real-WS integration tests; property tests on the FSM (`proptest`).
- Plugin ↔ daemon: CI job starts the real `helmd` and runs plugin tests against it.
- JetBrains: `BasePlatformTestCase` for actions/diff; UI smoke via IntelliJ Starter/robot later.
- Web: Vitest + Playwright against a daemon running with the fake adapter.

---

## 8. Milestones (indicative, one developer)

| # | Milestone | Rough size |
|---|---|---|
| M0 | Walking skeleton (Phase 0) | 1–2 wks |
| M1 | Plugin: bridge, dispatch, diff approval | 2–3 wks |
| M2 | Plugin: diagnostics streamer, Gradle/test tools | 1–2 wks |
| M3 | Daemon: OpenAI + Gemini adapters, MCP gateway, policy engine | 2–3 wks |
| M4 | Daemon: Claude Code adapter, worktrees, breakers | 2–3 wks |
| M5 | Gemini CLI + Codex adapters | 1–2 wks |
| M6 | Web Command Center + Skill Studio | 3–4 wks |
| M7 | Checkpoints / time travel | 2–3 wks |
| M8 | Multi-agent DAG + node graph | 2–3 wks |
| M9 | VS Code extension | 1–2 wks |

---

## 9. Risks

| Risk | Mitigation |
|---|---|
| CLI agents change flags/output formats frequently | Adapter per CLI behind a capability-flagged trait; contract tests against pinned versions; version detection at spawn |
| "Pause mid-thought" can't be exact for wrapped agents | Pause at tool boundary; label capability level in UI |
| Rewind of CLI agents is lossy | Combine session fork + worktree snapshot; mark as best-effort |
| IntelliJ API churn across IDE versions (esp. Android Studio lag) | Narrow supported build range; Plugin Verifier in CI |
| Cost accounting drift as prices change | Pricing table in user-editable config with "last updated" date |
| Local WS exposed to malicious web pages | Token + Origin/Host checks (§6) |
| Shipping native binaries for 5 OS/arch targets | Cross-compile in CI; codesign/notarize; first-run download fallback |
| Corporate machines blocking unsigned executables | Signed binaries; option to point the plugin at an admin-installed `helmd` |
| Two languages (Rust + Kotlin) to maintain | Plugin kept thin; protocol types generated, never hand-written |

---

## 10. Open questions

1. Single-user local only, or plan for a shared team server (remote agents, shared policies) later? Affects auth and storage choices.
2. Ship `helmd` bundled inside the JetBrains plugin (per-OS binaries, larger zip) or download on first run / separate install (Homebrew, cargo)?
3. Which agent should be the first CLI adapter after the API adapter — Claude Code (richest hook surface) is the assumed default.
4. Licensing / open source vs. private.
5. Should the web UI also be packaged as a desktop app later (Tauri fits the Rust stack)?

---

## 11. Next steps

1. Review this plan and settle the open questions in §10.
2. Write ADR-001 (protocol & transport) and ADR-002 (adapter trait & capability levels).
3. Start M0.
