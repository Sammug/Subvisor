# Subvisor

**See, pause and stop every Claude Code agent and subagent from your JetBrains IDE.**

When Claude Code fans out work to subagents, the terminal shows a wall of interleaved output and gives you one choice: let everything run, or kill the whole session. Subvisor runs a small daemon on your machine that follows your Claude Code sessions and every subagent they start, and shows them in Android Studio, IntelliJ IDEA and the other JetBrains IDEs. There you can watch each one, hold it, stop it, answer its permission requests and read what it found.

> **Status: early.** Tested on macOS with Android Studio and Claude Code 2.1.337. There are no prebuilt downloads yet; you build it from source (a few minutes). Coming from *Helm*, this project's old name? See [Upgrading from Helm](#upgrading-from-helm).

---

## What it does

**For each subagent**, under the session that started it, Subvisor shows:
- its task and type
- the model it runs on
- its state: running, paused, waiting for approval, done, failed or stopped
- the tool it is using now and how many tool calls it has made

**Pause and resume.** You can hold one subagent at its next tool call. The session and the other subagents carry on. **Pause All** holds a session together with its subagents. A pause is released automatically after about an hour.

**Stop.** Stop is soft. The agent stops at its next tool call and replies with what it has so far, so the work isn't lost. Stopping a session stops every subagent in it.

**Results.** When a subagent finishes, you can read its final reply as formatted Markdown, copy it, or open it in an editor tab.

**The board.** *Open as Board* opens an editor tab with one card per agent, grouped by session. It's useful when five or more agents are running at once.

**Approvals in the IDE.** Claude Code's permission prompts appear in the IDE as cards and balloons with Approve and Deny. In a terminal session, the normal terminal prompt still appears if you don't answer in the IDE within 30 seconds (you can change this). Whichever answer comes first wins.

**Send to Subvisor…** Right-click a file, a selection or a problem in the editor to start a new agent with that context: the file, the selected lines, errors and warnings, and the git branch. You can run it in its own git worktree, so it doesn't touch your working copy.

**Terminal sessions too.** Claude Code sessions you start yourself in any terminal are followed once you connect them. Sessions that aren't reporting to Subvisor are listed as "Not connected", so nothing runs unseen.

**Talk to a running agent.** Send it a message, end its session, or **Take over**: end a terminal session and continue the same conversation inside the IDE.

### Why not just the terminal?

| | Claude Code alone | With Subvisor |
|---|---|---|
| See what each subagent is doing | Mixed into one output stream | One row or card per subagent, live |
| Stop one subagent | Not possible; Ctrl-C interrupts everything | Stop just that one; it reports what it has |
| Pause | Not possible | Hold any subagent, or a whole session |
| Read one subagent's result | Scroll back and hunt | Open its result directly |
| Approve tool calls | In the terminal that asked | In the IDE, for every session in one place |

---

## How it works

```
 Android Studio / IntelliJ / other JetBrains IDE
        │  Subvisor plugin (tool window, board, approvals)
        │  WebSocket, 127.0.0.1 only, token-protected
        ▼
 subvisor daemon ──────────── SQLite event log (~/.subvisor)
        ▲            ▲
        │ hooks      │ starts and follows
        │            │
 Claude Code      Claude Code agents
 in your terminal started from the IDE
```

- Subvisor installs a small **Claude Code plugin made only of hooks**. Claude Code calls it at each step: a session starts, a tool is about to run, a subagent starts or stops, a permission is needed. The hook reports the step to the daemon, and the daemon can answer it. Pausing is the daemon holding a subagent's next tool call. Stopping is the daemon refusing that call with an instruction to wrap up.
- Hooks **fail open**: if the daemon isn't running, Claude Code carries on exactly as if Subvisor weren't installed.
- Subvisor uses **your existing Claude Code login**. It needs no API key and never asks for one. Each agent is an ordinary `claude` process under your account.

---

## Requirements

- **Claude Code** installed and signed in: `claude` must work in a terminal. Tested with Claude Code 2.1.337.
- **A JetBrains IDE on build 2025.1 to 2025.3 (251–253).**
  - Tested on Android Studio (build 253) and IntelliJ IDEA Community 2025.1.
  - The plugin uses only the base IntelliJ Platform, so it should also work in PyCharm, WebStorm, GoLand, PhpStorm, RubyMine, CLion, Rider and RustRover on the same builds. These haven't been tested yet.
- **macOS or Linux.**
  - Windows is experimental: start the daemon with `--claude-bin <path to claude.exe>`.
  - The IDE's Start/Stop buttons don't work on Windows.
- **To build from source** (there are no prebuilt downloads yet):
  - the Rust toolchain; `rustup` picks up the pinned version, 1.96, automatically.
  - JDK 21. Android Studio already includes one, see below.

---

## Install

### 1. Build and install the daemon

```sh
git clone https://github.com/Sammug/Subvisor.git
cd Subvisor/daemon
cargo build --release
```

On macOS 27, if the build fails with "mis-aligned LINKEDIT string pool", run `CARGO_PROFILE_RELEASE_STRIP=none cargo build --release` instead.

Copy the binary to a folder on your `PATH`, for example:

```sh
cp target/release/subvisor ~/.local/bin/
```

The binaries aren't code-signed yet. If macOS blocks one you downloaded or copied from elsewhere, run:

```sh
xattr -d com.apple.quarantine ~/.local/bin/subvisor
```

### 2. Build the IDE plugin

```sh
cd ../ide/jetbrains
# No JDK 21 installed? Use Android Studio's:
export JAVA_HOME="/Applications/Android Studio.app/Contents/jbr/Contents/Home"
./gradlew buildPlugin
```

The plugin zip is written to `ide/jetbrains/build/distributions/`.

### 3. Install the plugin in Android Studio

1. Open **Settings** (**Android Studio → Settings…** on macOS, **File → Settings…** on Linux).
2. Go to **Plugins**, click the **⚙** gear icon, and choose **Install Plugin from Disk…**.
3. Pick the zip from step 2 and restart Android Studio.
4. Click **Subvisor: Stopped** in the status bar and choose **Start Subvisor**. It changes to **Subvisor: Running**.
5. Open the **Subvisor** tool window from the bottom tool-window bar.

If the IDE can't find the binary, set its path in **Settings → Tools → Subvisor → Path to subvisor**. That's needed when you launch Android Studio from the Dock, because it doesn't see the `PATH` your shell sets.

### 4. Install in IntelliJ IDEA, PyCharm, WebStorm and other JetBrains IDEs

Follow the same steps. The menus are identical:

| IDE | Where Settings is |
|---|---|
| macOS, any JetBrains IDE | *IDE name* → **Settings…** (⌘,) |
| Linux / Windows | **File → Settings…** (Ctrl+Alt+S) |

Then go to **Plugins → ⚙ → Install Plugin from Disk…**, restart, and start Subvisor from the status bar.

Use **one daemon for all your IDEs.** Every open IDE window connects to the same daemon and shows the same agents. By default each window lists only the current project's agents; see [Settings](#settings).

### 5. Connect your terminal sessions

To follow Claude Code sessions that you start in a terminal, connect them once. Either:
- in the IDE: **Tools → Subvisor → Connect Terminal Sessions…**, also in the status-bar menu, or
- in a terminal:

```sh
subvisor hooks install     # register the hooks plugin with Claude Code
subvisor hooks status      # check it (add --json for scripts)
```

This runs `claude plugin marketplace add` and `claude plugin install` for you. Subvisor never edits your Claude Code settings files.

Then:
- **Restart your running Claude Code sessions.** Only new sessions load the hooks. Sessions that are still running show as *Not connected* until you restart them.
- **Trust the folder** when Claude Code asks, the first time it runs in a folder. Hooks don't fire in an untrusted folder.

To try it on one session without installing anything permanently:

```sh
claude --plugin-dir ~/.subvisor/claude-plugin
```

The folder exists once the daemon has run at least once.

---

## Using it: a quick tour

1. In a connected terminal session, ask Claude Code something that uses subagents, for example: *"Use 3 subagents in parallel to review the networking, database and UI layers, then give me a combined report."*
2. In the **Subvisor** tool window, the session appears with three subagents under it, each showing what it is doing.
3. Select one and click **Pause**. It holds at its next tool call while the others continue. Click **Resume** to let it carry on.
4. Select another and click **Stop**. It wraps up and reports what it found so far.
5. When a subagent finishes, select it and click **View Result** to read its reply.
6. Click **Open as Board** to see every agent as a card in an editor tab.

To start an agent from the IDE: right-click in the editor and choose **Send to Subvisor…**. Write the task, optionally tick **Isolate in a git worktree**, and click **Send**.

To start one from the command line instead:

```sh
subvisor run "Summarize README.md in one sentence"   # start an agent and follow its output
subvisor tail <agent-id>                             # replay or follow an agent's events
subvisor kill <agent-id>                             # stop it
```

---

## Settings

### In the IDE: Settings → Tools → Subvisor

| Setting | Default | What it does |
|---|---|---|
| **Path to subvisor** | empty: look it up on `PATH` | The daemon binary the IDE starts. Set this if Start can't find it. |
| **Start Subvisor automatically when a project opens** | off | Starts the daemon with the IDE instead of waiting for you to click Start. |
| **Default model** | empty: Claude Code's default | The model for agents started with *Send to Subvisor…*, for example `sonnet` or `opus`. |
| **Show agents from all projects** | off | Off: each IDE window lists only agents working inside its project, plus any agent with a pending approval. On: every window lists every agent. |
| **Wait for an IDE answer before showing the terminal prompt** | 30 seconds | For terminal sessions: how long a permission request waits for an answer in the IDE before Claude Code's own terminal prompt appears. `0` shows the terminal prompt at once. This setting is stored by the daemon, so it applies to every IDE, and it can only be changed while the daemon is running. |

The IDE-side settings are stored in `subvisor.xml` in the IDE's config folder. They aren't synced between machines.

### In the tool window

- **Clear Finished** hides finished agents in that window and on the board. Nothing is deleted.
- **Pause All / Resume All** on a session row act on that session and its subagents only, not on other sessions.

### Daemon command-line options

`subvisor serve` runs the daemon in the foreground; this is what the IDE runs for you.

| Option | Default | What it does |
|---|---|---|
| `--port <n>` | `0`: pick a free port | The local port to listen on. Clients find it through `~/.subvisor/daemon.json`, so you rarely need this. |
| `--claude-bin <path>` | `claude` on `PATH`, then `~/.local/bin/claude` and `~/.claude/local/claude` | The Claude Code binary to run. |

### Environment variables

| Variable | What it does |
|---|---|
| `SUBVISOR_HOME` | Where Subvisor keeps its data. The default is `~/.subvisor`. Set it to run a separate, isolated instance, for example for testing. |
| `SUBVISOR_CLAUDE_BIN` | The path to the `claude` binary. It takes precedence over `PATH`. |
| `SUBVISOR_HOOK_DEBUG=1` | Hooks print why they did nothing to stderr. By default they stay silent so they never get in Claude Code's way. |
| `RUST_LOG` | How much the daemon logs: `info` by default, or `debug` / `warn`. |

### Files and folders

| Path | What it is |
|---|---|
| `~/.subvisor/` | Subvisor's data folder. Only your user can read it (permissions `0700`). |
| `~/.subvisor/daemon.json` | The running daemon's port, process id and access token (`0600`). It's removed when the daemon stops. |
| `~/.subvisor/subvisor.db` | The event log, a SQLite database: agents, their output, approvals and state. It is kept across restarts. |
| `~/.subvisor/daemon.log` | The daemon's log, when the IDE started it. |
| `~/.subvisor/claude-plugin/` | The hooks plugin that Claude Code loads. It's rewritten each time the daemon starts. |
| `<repo>/.subvisor/worktrees/<agent-id>` | The git worktree of an agent started with *Isolate in a git worktree*, on branch `subvisor/<agent-id>`. `.subvisor/` is added to `.git/info/exclude`, not to `.gitignore`, and the IDE doesn't index it. Remove one with **Remove Worktree…**; the branch is kept. |

---

## Upgrading

1. Install the new plugin zip and restart the IDE.
2. Restart the daemon: **Stop Subvisor**, then **Start Subvisor**. The new daemon rewrites the hooks plugin.
3. Restart your Claude Code terminal sessions so they load the new hooks. Sessions you don't restart keep working with the features of their old hooks. For example, a session from before subagent support shows no subagents, and Pause does nothing on it.

### Upgrading from Helm

Subvisor was called *Helm* up to version 0.2. Nothing carries over automatically: the new version has its own binary, data folder and IDE plugin id. To switch:

1. **Stop the old daemon.** In the IDE, choose **Stop Helm**, or end the `helmd` process.
2. **Swap the IDE plugin.**
   1. In **Settings → Plugins**, uninstall **Helm**.
   2. Install the Subvisor zip and restart the IDE.
   3. Set your preferences again in **Settings → Tools → Subvisor**, including the approval wait time. The old settings aren't read.
3. **Swap the binaries.**
   1. Install `subvisor` as in [step 1 of Install](#1-build-and-install-the-daemon).
   2. Delete the old `helmd` and `helm` binaries **that you installed for this project**. If you also use Kubernetes, your `helm` on `PATH` may be the Kubernetes one; leave that alone.
4. **Reconnect terminal sessions.** Run **Connect Terminal Sessions…** or `subvisor hooks install`. This also removes the old `helm@helm-local` hooks plugin from Claude Code. Then restart your Claude Code sessions.
5. **Optional: clean up.**
   - `~/.helm` holds only the old history. Delete it with `rm -rf ~/.helm` when you no longer need it.
   - Old worktrees in `<repo>/.helm/worktrees` stay until you remove them with `git worktree remove`. Their branches are named `helm/<id>`.

## Uninstall

```sh
subvisor hooks uninstall        # remove the hooks plugin from Claude Code
rm ~/.local/bin/subvisor        # or wherever you put it
rm -rf ~/.subvisor              # deletes the event log and settings
```

In the IDE, go to **Settings → Plugins**, find Subvisor, and uninstall it. Worktrees under `<repo>/.subvisor/worktrees` and their `subvisor/*` branches are left in place; remove them with `git worktree remove` and `git branch -D`.

---

## Privacy and security

- **Everything stays on your machine.** Subvisor itself makes no network connections except to its own daemon on `127.0.0.1`. Claude Code talks to Anthropic exactly as it does without Subvisor.
- **The daemon is local and locked down.**
  - It listens only on `127.0.0.1`.
  - Every connection needs the token in `~/.subvisor/daemon.json`, which only your user can read.
  - Requests with a foreign `Host` or `Origin` header are refused, so web pages in your browser can't talk to it.
- **The event log holds what your agents saw and said.** That includes prompts, agent output, tool inputs (file paths, commands, file edits) and results, so it can contain source code and any data your agents read.
  - Anthropic API keys and `Bearer` tokens are masked before anything is written to it.
  - Nothing else is masked.
  - Treat `~/.subvisor/subvisor.db` like your shell history. Delete it to clear the history.
- **No permission bypass.** Subvisor never starts Claude Code with flags that skip permissions. Approvals still go through Claude Code's normal permission system, and Subvisor only answers them when you click Approve or Deny.
- **Company policy is respected.** If your organization's managed Claude Code settings block plugin hooks (`disableAllHooks`, `allowManagedHooksOnly`, `strictPluginOnlyCustomization`), Subvisor detects it. `subvisor hooks status` reports it, and the IDE disables Connect Terminal Sessions with an explanation.

---

## Troubleshooting

| Symptom | Fix |
|---|---|
| The tool window says no agents, but Claude Code is running | Those sessions started before the hooks were installed. Restart them. Check that `subvisor hooks status` reports the hooks as installed. |
| A session shows as **Not connected** | Same as above: restart that Claude Code session. |
| **Subvisor: Stopped**, and Start does nothing | Set **Path to subvisor** in settings. Then check `~/.subvisor/daemon.log`. |
| The status bar says the plugin can't sync | The daemon is older than the plugin. Stop it from the notification, then Start again. |
| Approvals never reach the IDE | Claude Code's `auto` permission mode approves many actions itself, so fewer requests reach Subvisor. This is expected. Also make sure you trusted the folder in Claude Code. |
| Pause seems to do nothing | Pause takes effect at the agent's **next tool call**. An agent that is thinking, or in the middle of a long command such as a build, holds when that step ends. |
| Hooks act strangely | Run the session with `SUBVISOR_HOOK_DEBUG=1` set to see what the hooks are doing. |

## Known limitations

- **Pause and Stop act at the next tool call.** Neither can interrupt a long-running command that's already started. **End Session** can, but it ends the whole terminal session.
- **A pause lasts at most about an hour.** After that the daemon resumes the agent itself, because Claude Code limits how long a hook may wait.
- **Choosing a model per subagent, re-running a subagent, and starting agent teams from the IDE** are planned but not built yet.
- **There's no VS Code extension yet.**
- **Claude Code updates itself often.** Subvisor relies on its hook behaviour, which was checked against version 2.1.337. If something stops working after a Claude Code update, please open an issue.

---

## Project layout and development

| Path | What |
|---|---|
| `daemon/` | Rust workspace: the daemon and CLI, the Claude Code adapter, storage, and the protocol types |
| `ide/jetbrains/` | The Kotlin plugin. Its [README](ide/jetbrains/README.md) covers building, `runIde` and a manual test checklist. |
| `protocol/` | JSON Schemas and Kotlin/TypeScript types generated from the Rust protocol crate |
| `docs/` | Design specs, architecture decisions (`docs/adr/`) and [protocol notes for client authors](docs/protocol-notes.md) |

```sh
cd daemon && cargo test --workspace && cargo clippy --workspace --all-targets -- -D warnings
cd ide/jetbrains && ./gradlew build test verifyPlugin
```

## License

Not chosen yet. Until a license is added, all rights are reserved.

Subvisor isn't affiliated with or endorsed by Anthropic. Claude and Claude Code are trademarks of Anthropic.
