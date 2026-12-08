# Subagent control room: design

- **Date:** 2026-12-08
- **Status:** Draft, for approval
- **Builds on:** M1, the Android Studio orchestration design (`2026-12-02-android-studio-claude-orchestration-design.md`, called "M1 spec" below), and ADR-0003 findings 9 and 9b (subagents, verified on Claude Code 2.1.337).
- **Part A of two.** Part B, teams started from Helm, gets its own design later (§9).

## 1. Intent

The developer asks one Claude Code session to "deploy 5 agents to work on a task, then give me a report". Claude Code starts five **subagents** with its Agent tool, and they all run inside that one `claude` process. Today Helm shows the whole thing as a single agent with a long log of tool calls, so the developer can't see the five agents, read what each one found, or control them one at a time.

They want Helm to orchestrate agents in a way other tools don't:
- see each agent and what it is doing
- read each agent's result
- terminate it
- pause it
- choose a different model

## 2. Goals

**G1. Subagents are agents in Helm.**
- Every subagent started by a session Helm can see appears as an agent of its own, linked to the session that started it.
- This covers terminal sessions and Helm-run agents, and both foreground and background subagents.
- A nested subagent (a subagent that starts its own) is linked to its direct parent.

**G2. See each one.** Each subagent shows:
- its description (the title)
- its type, for example `general-purpose`
- its model
- its state: running, paused, done, stopped, failed or ended
- how many tool calls it has made, and its current tool call
- how long it has been running

Selecting a subagent shows its own activity live. When it finishes, the detail view shows its final reply, the **result**, rendered as Markdown, with *Copy* and *Open in Editor* (a read-only scratch `.md`).

**G3. Pause and Resume.**
- *Pause* holds the subagent at its next tool call until *Resume*. The session and its other subagents keep running.
- While it waits for that next call, the state reads "Pausing…".
- A hold lasts at most 1 hour. After that Helm resumes the subagent itself and shows a notice. Claude Code's hook timeout sets this ceiling.
- *Pause* on a session pauses the session and all of its subagents; *Resume* on the session resumes them all.

**G4. Stop.**
- *Stop* on a subagent is a soft stop. Its next tool call is denied with an instruction to stop and reply with what it has so far. The session receives that partial reply and carries on with the other subagents.
- **Stop on a session stops everything in it** (my call). A terminal session soft-stops the main thread **and** every running subagent, each at its next tool call, as *Pause All* does. A Helm-run session is killed, as in M1, which ends its subagents with it. Without this, the main thread of a session waiting on foreground subagents would make no tool call for minutes, and the subagents would keep spending tokens after the developer pressed Stop.
- End Session and Take Over stay session-only, as in M1.

**G5. Model.**
- A **subagent model** setting has the choices *Inherit* (the default, no change), *Haiku*, *Sonnet* and *Opus*.
- It exists globally (Settings → Tools → Helm) and per session (an action on the session row). The per-session value wins.
- Helm applies it when a subagent starts, by rewriting the `model` field of the Agent tool call. A running subagent can't change model.
- **Which models it replaces** depends on your answer to the open question in §10.
- The builder verifies once that `updatedInput.model` also wins over a `model:` set in a custom agent definition. If it doesn't, those subagents show their own model and no "set by Helm" label.
- A subagent that is done, stopped or failed gets *Re-run with…* and a model choice. This starts a new Helm-run agent with the same task in the same working directory (§5.6).

**G6. Board.**
- The tool window's agent list becomes a tree: sessions, with their subagents nested underneath.
- *Open as Board* opens the same agents in a full editor tab, as cards grouped by session (§5.7).

**G7. Sessions Helm can't see yet.**
- Running `claude` processes that are not reporting to Helm show as greyed rows: "Not connected — restart this session to include it".
- These are typically sessions started before terminal sessions were connected, or started while the hooks were out of date.

## 3. Non-goals (this part)

- **Hard-killing a single subagent.** Claude Code has no external control for that. Stop at the next tool call is what's possible.
- **Changing the model of a running subagent.**
- **Teams started from Helm, and slash commands in Helm's message box.** These are Part B.
- **Seeing subagents of sessions that are not connected.** G7 only shows that such sessions exist.
- **Agents other than Claude Code.**

## 4. Anti-goals

- **A pause or stop that leaks to other agents.** Pausing one subagent must never hold the session or another subagent.
- **A subagent left paused forever without the developer knowing.** That includes when the IDE is closed: a pause outlives the IDE, but not the 1-hour ceiling, and the board shows the time remaining.
- **Helm being down breaks Claude Code.** Every new hook path stays fail-open. If the daemon dies during a hold, the hook exits with no output and the tool call proceeds.
- **Helm silently changing what the developer asked Claude for.** A model override shows on the subagent's row ("Sonnet, set by Helm"). With the setting on *Inherit*, Helm never touches the Agent call.
- **Subagent results stored unredacted.** Results and subagent events go through the same redaction as every other event.

## 5. Design

### 5.1 What Claude Code gives us (verified)

From ADR-0003 findings 9 and 9b, on 2.1.337:

- **`SubagentStart`** carries `agent_id` and `agent_type`.
- **`SubagentStop`** carries `agent_id`, `agent_type`, `agent_transcript_path` and `last_assistant_message`, which is the result.
- **Every hook fired inside a subagent** (`PreToolUse`, `PostToolUse`) carries the subagent's `agent_id` and `agent_type`. Hooks fired by the main session carry neither.
- **Helm-run agents' stdout** (`-p --input-format stream-json`; finding 9c) also reports background subagents as `system` lines: `background_tasks_changed`, `task_started`, `task_progress`, `task_updated` and `task_notification`. Each step's progress line, such as "Running Print A-1", is a ready-made "doing now" line for the card.

**Linking a subagent to its Agent tool call:**

| Subagent kind | How the link is made |
|---|---|
| Background | The Agent call's `PostToolUse` returns at once with `tool_response.agentId`, which links it. |
| Foreground | `SubagentStart` follows that Agent call's `PreToolUse` from the same session. Match by order, or confirm with `toolUseId` in `<session transcript dir>/subagents/agent-<id>.meta.json`. That file also holds `description` and `model`. |

**Controls:**

| Control | How |
|---|---|
| Pause | Holding the subagent's `PreToolUse` hook pauses that subagent only. Tested for 75 s while the others ran. |
| Stop | A `PreToolUse` deny with a stop reason ends that subagent. The session continues. |
| Model | A `PreToolUse` on the Agent call returning `updatedInput` with `model` changes the subagent's model. |

**Background subagents end the session's turn** (`Stop` fires) while they keep running. Their results come back as new turns of the session, starting with `UserPromptSubmit`.

### 5.2 Hooks

**New events.** `SubagentStart` and `SubagentStop` are added to the plugin template, so both the installed plugin and the per-launch `--plugin-dir` get them.

**`PreToolUse` changes from "observe only" to "may hold".** Its handler timeout becomes 3600 s.
- `helm hook PreToolUse` waits for the daemon's answer, and the daemon answers at once unless one of these applies:
  - **paused:** hold until resumed, stopped or the ceiling is reached;
  - **stop requested:** deny with the stop reason;
  - **Agent call with a model override:** allow with `updatedInput`.
- Otherwise the M1 behaviour (answer at once, no decision) and the speed budget stay unchanged. This replaces the M1 spec §5.2 rule "PreToolUse never returns a decision". M1's soft stop already broke that rule.

**Ceiling.** The daemon releases a hold itself 60 s before the hook timeout, so Claude Code never times out the hook.

**Fail-open.** If the connection drops while a hook is held, the hook exits 0 with no output.

**Hooks that are out of date.** The plugin template gets a version. `helm hooks status` and the IDE report an installed plugin older than the daemon expects, and offer *Repair Terminal-Session Hooks* (M1), followed by "restart running sessions".

**Helm-run agents.** Until now, `helmd` ignored observation hooks for Helm-run agents because the stream already carries those events. From now on it uses `SubagentStart`, `SubagentStop` and `PreToolUse` from Helm-run agents too, but only for subagent tracking and control. Main-session events still come from the stream, as before.

### 5.3 Agents in the daemon

**Subagents are agents.** Each subagent is an agent in the event log and in `agents.list`, with a new id derived from the session's agent id and Claude's `agent_id`. The builder chooses the format; it must be stable, so that replaying the log rebuilds the same tree.

**New fields on `AgentSummary`:**
- `parentAgentId`
- `kind`: `session` or `subagent`
- `subagentType`
- `model`, plus whether Helm set it
- `toolCalls`
- `currentTool`
- `startedAt`
- `background`
- `pauseDeadline`, while paused
- `resultAvailable`

**Subagent states** use the existing `AgentState`:

| When | State |
|---|---|
| Start | `Running` |
| Pause | `Paused` (a "pausing" flag is set until the hold begins) |
| `SubagentStop` | `Completed` |
| Soft-stopped and then `SubagentStop` | `Killed` |
| The session ends while the subagent is still running | `Ended` |
| The Agent call's `PostToolUse` arrives (foreground) or `task_notification` reports a non-`completed` status (Helm-run), and there was no `SubagentStop` | `Failed` |

**Never stuck as running (my call).** If a subagent gets none of the endings above, it is marked `Ended` when:
- its session ends, or
- 30 minutes pass with neither a hook from it nor a hook or stream event from its session.

The builder records once what an Esc interrupt in the terminal produces, and maps it to `Killed` if it is distinguishable. The FSM gains the transitions these rows need, for example `Paused → Ended` when the session ends during a hold.

**Nested subagents (my call: best effort).** A nested subagent's parent is the `agent_id` on the Agent call's `PreToolUse` that started it. If that can't be found, it is attached to the session. Nesting is not part of the manual smoke test unless the builder sees it happen on 2.1.337.

**Pause survives a daemon restart (my call, per PLAN.md §2).** Pause and resume are logged events, and replaying the log rebuilds them. A hold that was cut by the restart fails open: that one tool call proceeds. The subagent pauses again at its next tool call, and the deadline is kept.

**Result.** A new event `subagent.result` carries `last_assistant_message`, redacted on storage. It is served by a new method, because `agents.list` stays small.

**Session state while background subagents run.** The session shows `Idle` with a count of running subagents: "waiting on 2 subagents".

**Handback turns.** The turns in which Claude Code hands a background subagent's result to the session are labelled as subagent results, not as messages from the developer. They are told apart by their prompt text, which carries the subagent's id or a handback marker. The builder confirms the exact shape from a recorded payload.

**Helm-run agents with background subagents.** In Helm's run mode, when a background subagent finishes, Claude Code starts a turn on its own, and its `result` follows no message Helm sent (finding 9c). M1's "turn is over" rule (ADR-0003, 4b) therefore changes:

- **Turn over.** A Helm-run session is idle only when both of these hold:
  - every message Helm wrote has been replayed and its `result` has arrived;
  - the last `background_tasks_changed` listed no tasks.
- **Unprompted turns.** A `result` that arrives with nothing pending closes a handback turn. It is not an error.
- **Waiting.** While background subagents run, the session reads "waiting on N subagents". These all wait, without closing stdin, until the background tasks are done:
  - *Done* (`agent.finish`). The button stays and becomes "Done when subagents finish".
  - The 2-hour idle timeout. It only starts counting once the background tasks are done.
  - `helm run`'s exit after the first result.
- **Kill** still ends everything at once.

**Approvals from subagents.** An approval requested inside a subagent belongs to that subagent's row, and its card names the subagent. A `PermissionRequest` is already linked to the `PreToolUse` that came before it in the same session (ADR-0003 decision 3), and that `PreToolUse` now carries `agent_id`.

### 5.4 Protocol additions

**New methods:**
- `agent.pause {agentId}`
- `agent.resume {agentId}`
- `agent.result {agentId}` → `{text, transcriptPath}`
- `agent.rerun {agentId, model}` → `{newAgentId}`
- `session.setSubagentModel {agentId, model | null}`

**Settings.** `settings.get/set` gains the global `subagentModel`.

**Error codes.** One is added for "not supported for this kind", for example *Take Over* on a subagent. The existing `NOT_SUPPORTED_FOR_ORIGIN` pattern is reused where it fits.

**Types.** As always, types are generated from Rust, never hand-written.

**Existing methods on subagents:**

| Method | On a subagent |
|---|---|
| `agent.stop` | Soft stop |
| `agent.inject` | Not supported: there's no way to message a running subagent |
| `agent.endSession`, `agent.takeOver` | Not supported |

**Unchanged.** Session agents behave as in M1.

### 5.5 Not-connected sessions (G7)

The daemon scans the developer's processes every 10 s, while an IDE is connected, for:
- processes named `claude` and owned by the same user,
- excluding those already reporting through hooks, Helm's own children, and Claude Code's helper processes.

For each one it reports pid, cwd and start time in a light list, `sessions.unconnected`, not as agents. The builder picks how a VS Code extension session is shown (its cwd is the workspace).

### 5.6 Re-run with another model

*Re-run with…* dispatches a new Helm-run agent:
- **cwd:** the subagent's working directory;
- **first message:** the subagent's original prompt, taken from the Agent call's `prompt`, kept unredacted in memory for the session's lifetime, or else read from its transcript;
- **model:** the chosen model.

The new agent is a top-level Helm agent titled "Re-run of <description> (<model>)", linked back to the original for display. Its result does not flow back into the original session; the developer reads it in Helm.

### 5.7 The IDE: tree and board

**Tool window.** The flat list becomes a tree:
- **session rows:** title, origin, state, model, and "N subagents (k running)";
- **subagent rows:** an icon for the state, the description, the model, the current tool or the elapsed time, and the number of tool calls.

The detail pane shows the selected agent: live activity, then the result once it's done. Per-row actions come from a toolbar and a right-click menu:

| Row | Actions |
|---|---|
| Subagent | *Pause/Resume*, *Stop*, *View Result*, *Re-run with…* |
| Session | adds *Subagent Model…* and *Pause All/Resume All* |

**Board** (*Open as Board*, from the tool window toolbar and Find Action). The board opens in an editor tab, one per project; it shows every agent when "Show agents from all projects" is on.

```
┌ Wallantly · bug hunt (Terminal, Opus) ── Idle · waiting on 3 of 5 ─── [Subagent model: Inherit ▾] [Pause all] ┐
│ ┌──────────────────────────┐ ┌──────────────────────────┐ ┌──────────────────────────┐                        │
│ │ ● Bug hunt: app module    │ │ ⏸ Bug hunt: pos UI        │ │ ✓ Backend auth & security │                        │
│ │ Opus · 4m12s · 23 tools   │ │ Sonnet (Helm) · paused 58m│ │ Opus · 6m40s · 31 tools   │                        │
│ │ ▸ Bash grep -rn "lookup…" │ │ ▸ held before: Read …     │ │ Found 7 issues: 2 high …  │                        │
│ │ [Pause] [Stop] [Open]     │ │ [Resume] [Stop] [Open]    │ │ [Result] [Re-run ▾]       │                        │
│ └──────────────────────────┘ └──────────────────────────┘ └──────────────────────────┘                        │
└───────────────────────────────────────────────────────────────────────────────────────────────────────────────┘
  Not connected: claude in ~/StudioProjects/Zed Payments (since 1 Dec) — restart to include
```

**Cards.** Each card shows the state, the description, the model (marked when Helm set it), the elapsed time, the tool-call count, and one line of what the agent is doing now: the current tool call, the held call, or the first line of its result.

*Open* puts the agent in a detail pane at the right of the board, which uses the same component as the tool window. Approvals waiting on a subagent show as a badge on its card, and the card opens to the existing approval card.

**Finished sessions.** These collapse to one line. *Clear Finished* works as in M1.

### 5.8 Security and data handling

- **Redaction.** Subagent prompts and results can contain code and secrets. They are stored redacted, like every other event.
- **Re-run.** It uses the unredacted prompt only from memory. Otherwise it reads the developer's own transcript file under `~/.claude/projects/`, which the daemon reads as the same user. Nothing new leaves the machine.
- **`sessions.unconnected`.** Only processes of the same user are listed, and only pid, cwd and start time; command lines are not exposed. It needs the same authentication as every other method.
- **Paths from hook payloads.** `agent_transcript_path` comes from a hook payload. The daemon only reads it after checking that it resolves inside `~/.claude/projects/`.

### 5.9 Part B, for later

Teams started from Helm: the developer gives a task and a team size, and Helm runs each agent as its own Claude process. That gives:
- an immediate kill;
- a model per agent;
- a worktree per agent;
- a combined report.

The message box autocompletes the slash commands that the session's `init` message lists (90 on this machine, including skills and plugin commands). It hides the ones that only work in a terminal, after testing which ones do nothing in headless mode.

Part B reuses Part A's tree, board, pause, stop and result views.

### 5.10 Testing

**Daemon.**
- Recorded and scrubbed hook sequences for foreground and background subagents, nested subagents, a stop, a pause and resume, and a model override. These are replayed through `helm hook` against a real `helmd`.
- The fake CLI is extended to emit the same sequences for Helm-run agents.
- Hold tests:
  - pause, then resume;
  - pause, then stop;
  - pause until the ceiling (with the ceiling shortened in the test);
  - the daemon is killed during a hold, and the hook exits 0 with no output within 500 ms.
- Replay determinism: restart `helmd`, and the tree rebuilt from the log is the same.

**Plugin.**
- Tree model tests: grouping, ordering, counts, collapse of finished sessions.
- Board rendering of each card state.
- Action enablement by kind and state.

**Manual smoke test, with real Claude Code.** In a terminal session, ask for three subagents, then:
1. Pause one and resume it.
2. Stop another.
3. Set the session's subagent model to Haiku before asking for more.
4. Read a result.
5. Re-run one with Sonnet.
6. Confirm that a session started before the hooks shows as "Not connected".

## 6. Constraints

- Everything from M1 spec §6 still applies, as do the verified behaviours in ADR-0003.
- Claude Code updates itself. The subagent hook fields are verified on 2.1.337 only.
- Helm records `cli_version` and degrades gracefully when the fields are missing: subagents are then not shown separately, as in M1, and nothing breaks.
- The installed plugin must be repaired once after this ships, because the hooks template changes. Sessions started before the repair don't report subagents.

## 7. Left to the builder

- The subagent id format.
- How to label handback turns, after recording one.
- How to show VS Code extension sessions in the not-connected list.
- Icons and spacing.
- Card width and how the board wraps.
- How the board updates efficiently.
- Whether the board's detail pane is a splitter or a popup.
- Exact wording, except the strings given in this document.

## 8. Approaches considered

| Approach | Trade-off | Outcome |
|---|---|---|
| **1. Subagents become real agents in the daemon** | Every view and control works per subagent, and Part B reuses it. It costs protocol and daemon work up front. | **Picked by the developer.** |
| 2. Subagents as a display layer in the plugin | Events are grouped under the session, and controls go through the session. It is quicker, but Part B would need its own model, so the work gets done twice. | Rejected. |
| 3. Read Claude's transcript files only | Rich, and needs no new hooks, but there is no live control (pause, stop, model) and it polls the disk. | Used only for the result, the prompt and the metadata where hooks lack them. |

**Layout.** The developer chose the tree in the tool window **plus** the *Open as Board* editor tab, over the tree alone, because the bottom panel is too cramped for five or more agents.

## 10. Open question for the developer

- **Model override when a model was already chosen.** The Agent call may already name a model, chosen by Claude or by the developer's own wording ("use Haiku for these"). A custom agent definition may also set one. Should Helm's *Haiku/Sonnet/Opus* setting replace those, or only fill in when no model was named?
