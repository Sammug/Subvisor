#!/bin/sh
# Synthetic stand-in for the `claude` CLI, driven by FAKE_CLAUDE_* env vars.
if [ "$1" = "--version" ]; then
  echo "9.9.9 (Claude Code)"
  exit 0
fi
if [ -n "$FAKE_CLAUDE_ARGS_OUT" ]; then
  for a in "$@"; do printf '%s\n' "$a" >> "$FAKE_CLAUDE_ARGS_OUT"; done
fi
if [ -n "$FAKE_CLAUDE_PWD_OUT" ]; then
  pwd -P > "$FAKE_CLAUDE_PWD_OUT"
fi
if [ -n "$FAKE_CLAUDE_ENV_OUT" ]; then
  env > "$FAKE_CLAUDE_ENV_OUT"
fi

# `--replay-user-messages`: echo each consumed stdin message with `isReplay`
# (FAKE_CLAUDE_NO_REPLAY=1 ignores the flag).
replay=
for a in "$@"; do
  if [ "$a" = "--replay-user-messages" ] && [ -z "$FAKE_CLAUDE_NO_REPLAY" ]; then replay=1; fi
done

# Record a consumed stdin message and (with --replay-user-messages) echo it.
consume() {
  if [ -n "$FAKE_CLAUDE_STDIN_OUT" ]; then
    printf '%s\n' "$1" >> "$FAKE_CLAUDE_STDIN_OUT"
  fi
  if [ -n "$replay" ]; then
    printf '%s,"isReplay":true,"parent_tool_use_id":null}\n' "${1%\}}"
  fi
}

# print_fixture [body|result]: the whole fixture, or only its non-`result`
# lines, or only its `result` lines.
print_fixture() {
  if [ -n "$FAKE_CLAUDE_FIXTURE" ]; then
    while IFS= read -r line || [ -n "$line" ]; do
      case "$line" in
        '{"type":"result"'*) if [ "${1:-all}" = body ]; then continue; fi ;;
        *) if [ "${1:-all}" = result ]; then continue; fi ;;
      esac
      printf '%s\n' "$line"
      sleep "${FAKE_CLAUDE_DELAY:-0}"
    done < "$FAKE_CLAUDE_FIXTURE"
  fi
}

# Conversation mode: one turn (the fixture) per stdin line; exit 0 on EOF.
# FAKE_CLAUDE_EXIT_AFTER_TURNS=N: die after N turns with stdin still open
# (stderr FAKE_CLAUDE_STDERR, status FAKE_CLAUDE_EXIT).
# FAKE_CLAUDE_MERGE=1: the first turn also consumes the next message, sent
# mid-turn: it plays the fixture without its `result`, waits for that message
# (echoing its replay), then emits a single `result` for both (Claude Code
# 2.1.336, ADR-0003 finding 4b). Later turns are one per message.
if [ -n "$FAKE_CLAUDE_CONVERSATION" ]; then
  turns=0
  while IFS= read -r msg; do
    consume "$msg"
    if [ -n "$FAKE_CLAUDE_MERGE" ] && [ "$turns" -eq 0 ]; then
      print_fixture body
      if IFS= read -r msg; then
        consume "$msg"
      fi
      print_fixture result
    else
      print_fixture
    fi
    turns=$((turns + 1))
    if [ -n "$FAKE_CLAUDE_EXIT_AFTER_TURNS" ] && [ "$turns" -ge "$FAKE_CLAUDE_EXIT_AFTER_TURNS" ]; then
      if [ -n "$FAKE_CLAUDE_STDERR" ]; then
        printf '%s\n' "$FAKE_CLAUDE_STDERR" >&2
      fi
      exit "${FAKE_CLAUDE_EXIT:-0}"
    fi
  done
  exit 0
fi

# One-shot mode: read the first user message (stdin stays open), play the fixture.
IFS= read -r msg
if [ -n "$FAKE_CLAUDE_STDIN_OUT" ]; then
  : > "$FAKE_CLAUDE_STDIN_OUT"
fi
consume "$msg"
if [ -n "$FAKE_CLAUDE_SPAWN_CHILD" ]; then
  sleep 300 &
  echo $! > "$FAKE_CLAUDE_CHILD_PID_OUT"
fi
print_fixture
if [ -n "$FAKE_CLAUDE_STDERR" ]; then
  printf '%s\n' "$FAKE_CLAUDE_STDERR" >&2
fi
if [ -n "$FAKE_CLAUDE_HANG" ]; then
  sleep 300
fi
exit "${FAKE_CLAUDE_EXIT:-0}"
