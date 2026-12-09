# Recorded subagent sessions (Claude Code 2.1.337, 2026-12-08)

Scrubbed recordings from the spike behind ADR-0003 findings 9, 9b and 9c. Paths are rewritten to `/work` and `/home/dev`. `_t` is seconds since the first hook.

| File | What |
|---|---|
| `hooks-foreground.jsonl` | Hook payloads, one per line, from `claude -p` starting three foreground subagents A, B and C (finding 9). The spike plugin overrode B's model to Sonnet with `updatedInput`, held A's `echo A-2` for 75 s (pause), and denied C's `echo C-2` with a stop reason (soft stop). |
| `stream-foreground.jsonl` | That run's stdout (`--output-format stream-json`). |
| `hooks-background.jsonl` | Hook payloads from a stream-json session starting one background subagent (findings 9b and 9c). Includes the `UserPromptSubmit` handback turn whose prompt starts with `<task-notification>`. |
| `stream-background.jsonl` | That run's stdout (`--input-format stream-json --replay-user-messages`): `system` task lines and a second `result` with no replayed message. |
