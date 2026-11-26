# Helm

Local control plane for running, steering and governing AI agents — cloud APIs (Anthropic, OpenAI, Gemini) and CLI coding agents (Claude Code, Gemini CLI, Codex CLI) — with JetBrains/Android Studio and VS Code as the context and approval surface.

**Status:** repo scaffolded; M0 (walking skeleton) not started. See [PLAN.md](PLAN.md).

## Layout

| Path | What | State |
|---|---|---|
| `daemon/` | Rust cargo workspace: `helmd` daemon, `helm` CLI, `helm-*` crates | Compiles; protocol types real, rest stubs |
| `protocol/` | Generated JSON Schemas + golden fixtures | Generated from `helm-protocol` |
| `ide/jetbrains/` | Kotlin plugin (Phase 1) | Not started |
| `ide/vscode/` | TS extension (Phase 4) | Not started |
| `web/` | React Command Center (Phase 3) | Not started |
| `skills/` | Sample Skill + SOP packages | Not started |
| `docs/adr/` | Architecture decision records | Template only |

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
