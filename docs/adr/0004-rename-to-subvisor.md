# 0004 — Rename Helm to Subvisor

- **Status:** Accepted
- **Date:** 2026-12-09

## Context

The project was called Helm. That name clashes with Helm, the Kubernetes package manager, whose command is also `helm`: a developer with Kubernetes tools installed would have two `helm` commands, and whichever comes first on `PATH` wins. The project may be published, so it needs a name that is free and says what it does.

Agent Deck, Agent Tower, Pit Wall, Switchboard, Marshal and Hivekeep were checked on 2026-12-09 and are all used by tools for running or watching AI coding agents. "Subvisor" (**sub**agent super**visor**) turned up only an inactive 2020 repository with no description. That check covered public software only. It did not cover trademarks, domains or the JetBrains Marketplace.

## Decision

The project is **Subvisor** from 0.3.0.

| Before (≤ 0.2) | From 0.3.0 |
|---|---|
| `helmd` (daemon) and `helm` (CLI, hooks) | one binary, `subvisor`: `subvisor serve` runs the daemon |
| `~/.helm`, `HELM_HOME` | `~/.subvisor`, `SUBVISOR_HOME` |
| `HELM_*` variables | `SUBVISOR_*` |
| `helm.db`, `helmd.lock`, `helmd.log` | `subvisor.db`, `daemon.lock`, `daemon.log` |
| Claude Code plugin `helm@helm-local` | `subvisor@subvisor-local` |
| `<repo>/.helm/worktrees`, branches `helm/<id>` | `<repo>/.subvisor/worktrees`, branches `subvisor/<id>` |
| crates `helm-*` | `subvisor-*` |
| IDE plugin `dev.helm.jetbrains`, settings `helm.xml` | `dev.subvisor.jetbrains`, `subvisor.xml` |
| protocol types `HelmProtocol.kt`, `helm-protocol.ts` | `SubvisorProtocol.kt`, `subvisor-protocol.ts` |

The daemon became a subcommand rather than a `subvisord` binary, because `subvisord` is one letter away from `supervisord`, a common process manager.

Historical records keep the old name: design specs, plans, ADRs 0001 to 0003, milestone follow-ups and `PLAN.md`.

## Consequences

- **No automatic migration.** The new daemon starts with an empty `~/.subvisor` and doesn't read `~/.helm`. The old folder holds only the old event history and can be deleted.
- **`subvisor hooks install` removes the old `helm@helm-local` plugin** when Claude Code lists it, so the old hooks don't fire as well.
- **The IDE plugin has a new id,** so the old *Helm* plugin isn't replaced automatically and has to be uninstalled by hand.
- **The wire format changed in names only** (for example `subvisorAgentId`, origin `subvisor`). A 0.2 IDE plugin can't talk to a 0.3 daemon, and a 0.3 plugin can't talk to a 0.2 daemon.
- **Before the name is published,** someone still has to check trademarks, domains and the JetBrains Marketplace.
