# Helm

Local control plane for running, steering and governing AI agents — cloud APIs (Anthropic, OpenAI, Gemini) and CLI coding agents (Claude Code, Gemini CLI, Codex CLI) — with JetBrains/Android Studio and VS Code as the context and approval surface.

**Status:** M0 complete — manual smoke test passed on 2026-11-27 with Claude Code 2.1.332. See [PLAN.md](PLAN.md).

## Layout

| Path | What | State |
|---|---|---|
| `daemon/` | Rust cargo workspace: `helmd` daemon, `helm` CLI, `helm-*` crates | Daemon, CLI and Claude Code adapter implemented (M0) |
| `protocol/` | Generated JSON Schemas + golden fixtures | Generated from `helm-protocol` |
| `ide/jetbrains/` | Kotlin plugin (Phase 1) | Not started |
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

Notes:

- Binaries are not codesigned or notarized yet. macOS may quarantine downloaded binaries: `xattr -d com.apple.quarantine helmd helm`.
- Safety default: Claude Code runs with `--permission-prompts none`, so actions that need approval are denied until Helm approvals land.
- Shutdown: `helmd` handles Ctrl-C, SIGTERM and SIGHUP (closing its terminal) the same way: it kills running agents, records them as `killed`, and removes `~/.helm/daemon.json`. If it dies uncleanly (for example SIGKILL), the next start marks any agent left unfinished as `failed` with reason "daemon restarted" so `helm tail` terminates.

## Platform support

macOS and Linux are supported. Windows is experimental and not tested in CI: pass `helmd --claude-bin <path-to-claude.exe>`.

## Development notes

On macOS 27, release builds may fail loading proc-macro dylibs ("mis-aligned LINKEDIT string pool"). Build with `CARGO_PROFILE_RELEASE_STRIP=none`.
