# ide/jetbrains — Subvisor plugin for Android Studio / IntelliJ

Kotlin plugin (id `dev.subvisor.jetbrains`) that is a thin client of the local Subvisor daemon (`subvisord`) over its JSON-RPC/WebSocket protocol. Supports builds 251–253.* (IntelliJ 2025.1 through Android Studio 2025.3); compiled against IntelliJ IDEA Community 2025.1.

## Build

Needs JDK 21. Without a system JDK 21, use Android Studio's runtime:

```sh
export JAVA_HOME="/Applications/Android Studio.app/Contents/jbr/Contents/Home"
./gradlew build test verifyPlugin   # compile, unit tests, Plugin Verifier
./gradlew runIde                    # sandbox Android Studio with the plugin
```

- `runIde` starts the local Android Studio (`androidStudioPath` in `gradle.properties`); it falls back to IntelliJ IDEA Community when that path doesn't exist.
- `verifyPlugin` checks IC 2025.1 and the local Android Studio. Without the local one (CI), it downloads the Android Studio release named by `androidStudioVersion`.
- VS Code tasks: `plugin: build` and `plugin: runIde`.

## Install from disk

`./gradlew build` writes `build/distributions/subvisor-jetbrains-*.zip`. In the IDE: Settings | Plugins | gear icon | Install Plugin from Disk..., pick the zip, restart.

## Starting and stopping the daemon

- Start/Stop Subvisor (status bar, Tools | Subvisor) launch `subvisord` through `/bin/sh`, so they are **not supported on Windows**.
- A `subvisord` started from the IDE is not tied to the IDE process, but it shares the IDE's process group; its output goes to `$SUBVISOR_HOME/subvisord.log` (default `~/.subvisor/subvisord.log`).
- Stop signals only a process whose executable is named `subvisord`, so a stale `daemon.json` with a reused pid is ignored; the status bar then reads **Subvisor: Stopped** and Start works.
- The status bar reads **Subvisor: Starting…** while the plugin starts `subvisord` (until it is connected) and **Subvisor: Connecting…** while it connects to a daemon it didn't start, or reconnects. If a running daemon can't be synced with (an older or incompatible `subvisord`), the status-bar tooltip says why, and one notification per distinct error offers **Stop Subvisor**.
- Stopping Subvisor asks for confirmation when Subvisor-run agents are active (it ends them). Terminal sessions don't count: they keep running.

## The agent list and projects

- The list shows this project's agents: those whose `cwd` or repository root is under the project directory, or whose repository root is the project's git repository root (as Git4Idea reports it). **Show agents from all projects** (Settings | Tools | Subvisor) lists every agent.
- Whatever the filter, an agent with a pending approval is listed, and so is any agent opened from an approval balloon's **Review**, after *Send to Subvisor…* or after Take over. Rows outside this project are marked "other project".
- **Clear Finished** hides finished agents in this window only, also ones picked by Review or *Send to Subvisor…*; picking a hidden agent again shows it.

## Worktrees

- *Send to Subvisor…* with **Isolate in a git worktree** makes the daemon create `<repo>/.subvisor/worktrees/<agentId>` on a branch `subvisor/<agentId>` (`.subvisor/` is added to the repository's `.git/info/exclude`, not to `.gitignore`).
- The plugin excludes `<repo>/.subvisor/worktrees` from indexing (a `directoryIndexExcludePolicy`), so worktrees don't double the indexes and search results. Only that directory: `.subvisor/` is also another tool's name (werf keeps its chart in `.subvisor/`), so the rest of it stays indexed. The repository is the nearest directory with `.git` at or above the project directory.
- **Projects in a subdirectory of the repository** (for example the repository root is `~/src/mono` and the Android Studio project is `~/src/mono/app`): the dispatch `cwd` is the project directory, and the daemon runs a worktree agent at the same place inside its worktree (`<repo>/.subvisor/worktrees/<agentId>/app`). The context's `File:` path is relative to the dispatch `cwd`, so it names the worktree's copy of the file. Such agents are listed through the repository-root match above, since their `cwd` is outside the project directory.
- Remove a finished agent's worktree with **Remove Worktree…** (its branch is kept).

## Connecting terminal sessions

Subvisor can also follow and govern Claude Code sessions you start in a terminal. Use **Connect Terminal Sessions…** (status bar popup or Tools | Subvisor; also a link in the empty tool window). It explains what it does, then runs `subvisor hooks install`, which registers a small Claude Code plugin (`claude plugin marketplace add` + `claude plugin install`). **Disconnect Terminal Sessions** runs `subvisor hooks uninstall`.

- `subvisor` is looked up next to the configured `subvisord` (Settings | Tools | Subvisor), then on `PATH`.
- If the install fails, the dialog shows the manual commands, with a Copy button.
- If the `subvisor` binary moved since the install, the entry reads **Repair Terminal-Session Hooks**. If your organization's Claude Code policy blocks plugin hooks, it is disabled and the tooltip names the setting (`subvisor hooks status --json`, `blockedByPolicy`).
- Restart running Claude Code sessions after connecting; only new sessions load the plugin.
- The connection status (`subvisor hooks status`, which runs `claude plugin list`) is refreshed when the Subvisor tool window is shown, when the Subvisor menu opens (at most every 5 minutes) and after connecting or disconnecting; never on a timer.
- Without installing anything permanently, one session can load the plugin directly: `claude --plugin-dir ~/.subvisor/claude-plugin` (the directory exists after a first `subvisor hooks install`).

## Subagents

Claude Code subagents are agents of their own in the tool window: a tree of sessions, each with its subagents underneath (state, type, tool-call count, what it is doing now). A session with background subagents reads `waiting on {n} subagents`. Needs the terminal-session hooks (above); Subvisor-run agents already have them.

- **Pause / Resume** (toolbar and context menu) hold the selected subagent at its next tool call. **Pause All / Resume All**, offered on a session row, pause or resume that session and all its subagents. They do not act on other sessions. A pause lasts at most about an hour, then the daemon resumes the agent itself.
- **Stop** on a subagent is soft (next tool call); the subagent replies with what it has. **Stop** on a session (in the detail pane; the tree's Stop button is for subagents only) stops the session and all its subagents.
- **Detail pane:** live output for the selected agent. For a finished subagent, **View Result** shows its final reply as Markdown, with **Copy** and **Open in Editor**.
- **Open as Board** (toolbar) opens an editor tab with one card per agent, grouped by session. The tab shares **Clear Finished** with the tool window; selecting a card shows its detail pane, including approval cards.
- **Not connected:** Claude Code sessions running without the hooks appear as greyed rows. Restart them to connect.

### Upgrading from M1

1. Install the new zip and restart the IDE.
2. Restart the Subvisor daemon (**Stop Subvisor**, then **Start Subvisor**), so the new `subvisord` runs and rewrites `~/.subvisor/claude-plugin`.
3. Restart running Claude Code terminal sessions. Only new sessions load the new hooks (`SubagentStart`/`SubagentStop` and the longer `PreToolUse` timeout). Sessions started before the upgrade keep working as in M1 until they are restarted: they show no subagents, and Pause has no effect on them.

### Manual smoke test (needs a real IDE and Claude Code)

In a terminal session, ask Claude Code to start three subagents (for example, each running `sleep 20`), then:

1. Pause one subagent and resume it; the others and the session carry on.
2. Stop another; it ends with what it had so far.
3. Open a finished subagent's result and read it; try Copy and Open in Editor.
4. Check that a Claude session started before the hooks were installed shows as "Not connected".

Checks that unit tests can't cover:

5. **Open as Board** twice reuses one tab, and the tab shows no "unknown file type" banner.
6. Board cards lay out in rows and wrap when the tab is narrowed.
7. Approval cards work in the board's detail pane (Approve and Deny answer, and the card clears).
8. Result text is readable in a dark theme (and a light one).
9. Toolbar buttons show icons or labels, not blank squares.

## Known limitations

- Start/Stop Subvisor is **not supported on Windows** (see above).
- Approvals go to the IDE first. If nobody answers within the timeout (Settings | Tools | Subvisor, default 30 s, 0 = off), the normal terminal prompt appears and the card reads "No longer pending — answer in the terminal" for a few seconds; answering in the terminal closes the IDE card. If `subvisord` is not running, hooks fail open and the terminal prompt appears at once. Each card says which applies: a Subvisor-run agent waits for your answer; a terminal session falls back to its prompt.
- Approval balloons are sticky (they stay until the approval is settled or you close them). **Approve** is offered in the balloon only once the card could approve too (not while it shows the masked input).
- When the daemon reports that approvals are unavailable (no hooks plugin for Subvisor-run agents), the tool window shows a banner: actions that need approval are refused. The daemon doesn't report why.
- Approving an edit saves the file's unsaved changes first, and *Send to Subvisor…* saves the target file before collecting its context: the agent works on the file on disk.
- With Claude Code's `auto` permission mode fewer actions need approval, so fewer reach Subvisor.
- Stop on a terminal session is soft (takes effect at its next tool call).
- Claude Code asks you to trust a folder the first time; accept it or hooks never fire there.

## Versions

| Tool | Version | Why |
|---|---|---|
| IntelliJ Platform Gradle Plugin | 2.20.1 | Newest 2.x when this project was created |
| Gradle (wrapper) | 9.9.3 | The version 2.20.1 itself is built and tested with |
| Kotlin | 2.2.21, `apiVersion`/`languageVersion` 2.1 | Kotlin of the 253 platform; API level 2.1 because 251 bundles the Kotlin 2.1 stdlib |
| JDK | 21 | Required by 2024.2+ platforms |

## Protocol types

The wire types are `protocol/generated/kotlin/SubvisorProtocol.kt` (package `dev.subvisor.protocol`). The build adds that directory as a source dir. Never copy or edit it; change the Rust types in `daemon/crates/subvisor-protocol` and regenerate (`protocol/README.md`).

Every type has the Rust type's name, and nested fields use the shared type (`AgentsListResult.agents: List<AgentSummary>`, `DispatchParams.context: DispatchContext`). Earlier, quicktype emitted structural copies such as `AgentElement` and `ContextClass`. The cause was that `export-schema` wrote one schema file per type, and each file carried its own copy of the types it used. Now it writes a single bundle (`protocol/schemas/subvisor-protocol.schema.json`) with every type in `$defs` and `$ref`s between them. `gen.sh` passes each `$defs` entry to quicktype as a top-level type, and fails if the generated names don't match the `$defs` names.

Decode and encode everything with `dev.subvisor.jetbrains.rpc.SubvisorJson.json`:

- `ignoreUnknownKeys`: newer daemons may add fields.
- `explicitNulls = false`: optional fields that are absent decode as `null` and are not written back as `null`.
- `coerceInputValues`: an unknown enum value in an optional field decodes as absent.

Events stored by older daemons can still lack fields that are now required. For example, `approval.requested` payloads written before `af3a704` have no `agentId` or `requestedAt`. Decoding such a payload into its typed class throws, so the caller must handle that failure instead of letting it break the event stream.

### kotlinx-serialization is not bundled

The platform ships kotlinx-serialization-json, and plugins can see it, so the plugin doesn't bundle its own copy. This was checked once, on 2026-12-04:

- **IC 2025.1:** version 1.7.3, merged into `lib/util-8.jar` on the core classpath.
- **Android Studio 2025.3 (AI-253.32098.37):** version 1.8.1, the embedded content module `intellij.libraries.kotlinx.serialization.json`. It is declared `visibility="internal"`, but it is loaded by the core class loader. A temporary listener in `runIde` encoded a `HelloParams` with `SubvisorJson`, and `Json` resolved from `com.intellij.util.lang.PathClassLoader` without errors.
- **Plugin Verifier:** reports both IDEs Compatible.

The build declares `kotlinx-serialization-json:1.7.3` as `compileOnly`, for two reasons. First, the serialization compiler plugin needs a versioned jar to check, and `util-8.jar` has no manifest, which fails compilation. Second, 1.7.3 is the oldest runtime the plugin will meet. On 253 the verifier reports deprecated `GeneratedSerializer.DefaultImpls.typeParametersSerializers` calls. They come from compiling against 1.7.3, and they still resolve in 1.8.1, which keeps `DefaultImpls` for binary compatibility.

**Forward risk.** On 253 and later, the plugin reaches kotlinx-serialization only because the platform doesn't enforce the module's `internal` visibility for embedded modules. If a later IDE enforces it, the plugin will fail to load `Json`. The fix then is either to declare `<dependencies><module name="intellij.libraries.kotlinx.serialization.json"/></dependencies>` in `plugin.xml`, or to bundle a copy (`implementation` instead of `compileOnly`). Re-check `runIde` and `verifyPlugin` whenever a new IDE major is added to the supported range.

The Kotlin stdlib and kotlinx-coroutines are never bundled either (`kotlin.stdlib.default.dependency=false`).

## Markdown in the subagent result view

The platform's bundled JetBrains markdown library (`org.intellij.markdown`: `MarkdownParser`, `GFMFlavourDescriptor`, `HtmlGenerator`) is visible to plugins, so it is not bundled and a subagent's result is rendered as HTML in a `JEditorPane`. Checked once, on 2026-12-08:

- **IC 2025.1:** the classes load in the plugin's test classloader, and the plugin compiles against them with no extra dependency.
- **Plugin Verifier:** reports IC-251 and Android Studio 253 Compatible. In 253 the library is the `intellij.libraries.markdown` module.

Model-produced Markdown is untrusted: raw HTML (blocks and inline tags) and images are rendered as escaped text by overriding the generator's providers, so no remote resource can be requested, and the HTML kit used (`noLoadHtmlKit()`, IntelliJ's theme-aware word-wrapping kit) creates no views for image/object/applet/frame/input tags as a second layer. Links are not clickable. If the library can't be loaded (a `LinkageError`, thrown inside `MarkdownHtml.render` or by the JVM when it links `MarkdownHtml` at `ResultView.show`, which catches it), the result is shown as monospace plain text.
