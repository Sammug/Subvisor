# Helm

Local control plane for running, steering and governing AI agents — cloud APIs (Anthropic, OpenAI, Gemini) and CLI coding agents (Claude Code, Gemini CLI, Codex CLI) — with JetBrains/Android Studio and VS Code as the context and approval surface.

**Status:** M0 complete — manual smoke test passed on 2026-11-27 with Claude Code 2.1.332. See [PLAN.md](PLAN.md).

## Layout

| Path | What | State |
|---|---|---|
| `daemon/` | Rust cargo workspace: `helmd` daemon, `helm` CLI, `helm-*` crates | Daemon, CLI and Claude Code adapter implemented (M0) |
| `protocol/` | Generated JSON Schemas + golden fixtures | Generated from `helm-protocol` |
| `ide/jetbrains/` | Kotlin plugin for Android Studio / IntelliJ ([README](ide/jetbrains/README.md)) | Implemented (M1b) |
| `ide/vscode/` | TS extension (Phase 4) | Not started |
| `web/` | React Command Center (Phase 3) | Not started |
| `skills/` | Sample Skill + SOP packages | Not started |
| `docs/adr/` | Architecture decision records | ADR-0001 (protocol and transport), ADR-0002 (adapter trait and Claude Code) |

## Quick start (daemon)

Requires Rust (toolchain pinned in `daemon/rust-toolchain.toml`).

```sh
cd daemon
cargo test --workspace                                  # includes schema drift check
cargo clippy --workspace --all-targets -- -D warnings
cargo run -p helm -- --help
cargo run -p helm-protocol --bin export-schema          # after changing protocol types
```

VS Code tasks (`daemon: run|test|lint`, `protocol: export schema`) and LLDB launch configs are in `.vscode/`.

## Colleague setup

1. Install the binaries `helmd` and `helm` (for now, download the `helm-<target>` artifact from the latest CI run on `main`), make them executable with `chmod +x helmd helm` (CI artifacts lose the exec bit), and put them on your `PATH`.
2. Be signed in to Claude Code: `claude` must work in a terminal. No API key is needed; Helm uses your existing Claude Code login.
3. Start the daemon: `helmd`
4. In another terminal: `helm run "Summarize README.md in one sentence"`, then `helm tail <id>` to replay or follow an agent and `helm kill <id>` to stop it.

### Android Studio

Build the plugin (`cd ide/jetbrains && ./gradlew build`, JDK 21), then Settings | Plugins | Install Plugin from Disk... and pick `build/distributions/helm-jetbrains-*.zip` (supports IntelliJ-platform builds 251-253, including Android Studio). Start Helm from the status bar, then use **Connect Terminal Sessions…** to include your terminal Claude Code sessions. Details and limitations: [ide/jetbrains/README.md](ide/jetbrains/README.md).

Notes:

- Binaries are not codesigned or notarized yet. macOS may quarantine downloaded binaries: `xattr -d com.apple.quarantine helmd helm`.
- Approvals: Helm-run agents run Claude Code with `--permission-prompts none` and send each permission request to Helm. While an approvals-capable client (the IDE) is connected, or for an agent the IDE dispatched, the request waits for an answer there. `helm run` with no IDE connected keeps the M0 behaviour: the request gets no answer and Claude Code denies it at once.
- Shutdown: `helmd` handles Ctrl-C, SIGTERM and SIGHUP (closing its terminal) the same way: it kills running agents, records them as `killed`, and removes `~/.helm/daemon.json`. If it dies uncleanly (for example SIGKILL), the next start marks any agent left unfinished as `failed` with reason "daemon restarted" so `helm tail` terminates.

## Terminal sessions

Helm can also follow and govern Claude Code sessions you start yourself in a terminal. `helm hooks install` registers a small Claude Code plugin (through `claude plugin marketplace add` and `claude plugin install`; Helm never edits Claude settings files) whose hooks call `helm hook`.

```sh
helm hooks install     # register the plugin
helm hooks status      # installed, helm path valid, blocked by managed policy? (--json for tools)
helm hooks uninstall   # remove it
```

- Restart running Claude Code sessions after installing; only new sessions load the plugin.
- Claude Code asks you to trust a folder the first time. Accept that prompt, or hooks never fire there.
- With Claude Code's `auto` permission mode, fewer actions need approval, so fewer reach Helm.
- Approvals go to the IDE first. If nobody answers within 30 s, the normal terminal prompt appears. Answering in the terminal closes the IDE card.
- Stop is a soft stop: it takes effect at the next tool call. End session ends the terminal session. Take over ends it and resumes the conversation as a Helm-run agent.
- If the daemon is down, hooks fail open: Claude Code carries on as if Helm were not installed.
- `blockedByPolicy` in `helm hooks status` reports managed settings (`disableAllHooks`, `allowManagedHooksOnly`, `strictPluginOnlyCustomization`) that stop plugin hooks.

## Subagents

Claude Code subagents show up in Helm as agents of their own, under the session that started them (needs the hooks plugin for terminal sessions; Helm-run agents have it already). For each one you see its state, type, model, tool-call count and what it is doing now; for a background subagent, the session shows `waiting on {n} subagents` while they run.

- **Pause / Resume:** holds one subagent at its next tool call; the session and the other subagents carry on. Pause on a session pauses it and all its subagents. A pause lasts at most about an hour, then Helm resumes the agent itself.
- **Stop:** a soft stop at the subagent's next tool call; it replies with what it has so far. Stop on a session stops everything in it.
- **Result:** when a subagent finishes, its final reply is available to read and copy.
- **Not connected:** Claude Code sessions running in a terminal without the hooks are listed separately (`sessions.unconnected`); restart them to include them.
- **Android Studio / IntelliJ:** the plugin shows the tree, Pause/Resume/Stop, a result view and an *Open as Board* tab. After upgrading from M1, restart the daemon and your running Claude sessions; see the plugin [README](ide/jetbrains/README.md#upgrading-from-m1) for the upgrade steps and the manual smoke test.

Details for client authors (holds, ceiling, stale rule): [docs/protocol-notes.md](docs/protocol-notes.md#subagents).

## RPC methods

JSON-RPC over the daemon's WebSocket (see `daemon/crates/helm-protocol/src/rpc.rs`). Error codes per method, event ordering and approval labels for client authors: [docs/protocol-notes.md](docs/protocol-notes.md).

| Method | Purpose |
|---|---|
| `session.hello` | Handshake: client name, protocol version, whether it answers approvals. |
| `task.dispatch` | Start a Helm-run agent (optionally in its own git worktree, or resuming a session). |
| `agents.list` | List known agents and their state. |
| `agent.kill` | Kill an agent. |
| `agent.inject` | Queue a message for an agent (delivered at the end of its turn for terminal sessions). |
| `agent.stop` | Terminal: soft stop at the next tool call; Helm-run: kill. |
| `agent.endSession` | End a terminal session. |
| `agent.finish` | Close a Helm-run agent's conversation. |
| `agent.takeOver` | End a terminal session and resume it as a Helm-run agent. |
| `agent.pause` / `agent.resume` | Hold or release an agent (a subagent, or a session and all its subagents) at its next tool call. |
| `agent.result` | A finished subagent's final reply. |
| `sessions.unconnected` | Claude Code processes running without a Helm hook connection. |
| `events.subscribe` | Stream events, replaying from a sequence number. |
| `event` | Notification carrying one event. |
| `approvals.list` | List pending approvals. |
| `approval.respond` | Answer an approval; the first answer wins. |
| `worktree.remove` | Remove an agent's worktree. |
| `hook.report` | Used by `helm hook` to report a Claude Code hook event. |
| `hook.wait` | Used by `helm hook` to wait for a held `PreToolUse` to be released. |
| `settings.get` / `settings.set` | Read or change daemon settings. |

## Platform support

macOS and Linux are supported. Windows is experimental and not tested in CI: pass `helmd --claude-bin <path-to-claude.exe>`.

## Development notes

On macOS 27, release builds may fail loading proc-macro dylibs ("mis-aligned LINKEDIT string pool"). Build with `CARGO_PROFILE_RELEASE_STRIP=none`.
