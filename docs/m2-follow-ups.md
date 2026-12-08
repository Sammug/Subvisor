# M2a follow-ups

## Live check

Run on 2026-12-08 against Claude Code 2.1.337 (macOS, debug build of `helmd` and `helm` from branch `m2-subagents`). The run was isolated from any real Helm: a temp `HELM_HOME`, `helmd` started with it, and `--setting-sources project,local` so an installed hooks plugin could not fire into another daemon. `helm hook` inherits `HELM_HOME` through Claude Code's environment. No `--bare`, no permission-bypass flag.

```sh
cd daemon && cargo build -p helmd -p helm
export HELM_HOME=$(mktemp -d)
HELM_HOME=$HELM_HOME ./target/debug/helmd &        # writes $HELM_HOME/daemon.json and $HELM_HOME/claude-plugin
cd "$(mktemp -d)"                                  # scratch dir, not a git repository
HELM_HOME=$HELM_HOME env -u CLAUDECODE -u CLAUDE_PID -u CLAUDE_CODE_ENTRYPOINT \
  -u CLAUDE_CODE_SESSION_ID -u CLAUDE_CODE_EXECPATH -u CLAUDE_AGENT_SDK_VERSION \
  -u CLAUDE_EFFORT -u CLAUDE_CODE_SESSION_ATTENDED \
  claude -p --model haiku --setting-sources project,local \
    --plugin-dir "$HELM_HOME/claude-plugin" \
    --allowedTools "Bash(echo *)" "Bash(sleep *)" Agent \
    --output-format stream-json --verbose \
    "Start three foreground subagents A, B and C in parallel, each running 'echo X-1', 'sleep 20', 'echo X-2' and replying 'done X'."
```

A throwaway client (not committed) built on `helm-client` sent `session.hello {approvals: true}` and one request per call.

| Step | Result |
|---|---|
| `agents.list` about 20 s in | One `term_*` session (`running`) and three `sub_*` subagents (`kind: subagent`, `general-purpose`, `running`, current tool `Bash sleep 20`). |
| `agent.pause` on subagent A | Returned `{state: running}` with `pausing: true`. After its `sleep` ended it became `paused` with `pauseDeadline` about 1 h ahead, and was still `paused` 15 s later. The session and the other subagents were unaffected. |
| `agent.resume` on A | `pause.released {reason: "resumed"}`; A ran `echo A-2` and `completed`. |
| `agent.stop` on subagent B | B ended `killed`. Its `echo B-2` was denied with the stop reason (`permission_denials` in the CLI output) and the session carried on. |
| `agent.result` | A: `{status: completed, text: "done A"}`. C: `completed`, `done C`. B: `{status: stopped, text: "Stopped before finishing. ..."}`. On the session: error -32016 `NOT_SUPPORTED_FOR_KIND`. |
| Events | `subagent.started` x3, `pause.requested`, `pause.released {resumed}`, `subagent.result` x3. |
| Background run | A second run with one `run_in_background: true` subagent: the session went `idle` with `runningSubagents: 1` and the subagent was `running` with `background: true` while the launching turn was over. When the subagent finished, the session ran a handback turn (`running`, then `ended` when `claude` exited). The `message.user` event for that turn carried `handback: sub_<id>`, and `agent.result` returned the text. |

Everything matched ADR-0003 findings 9, 9b and 9c; no new finding was added. `helmd` was stopped and the temp `HELM_HOME` removed afterwards.

## Deferred

