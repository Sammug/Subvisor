#!/bin/sh
# Synthetic stand-in for the `claude` CLI, driven by FAKE_CLAUDE_* env vars.
if [ "$1" = "--version" ]; then
  echo "9.9.9 (Claude Code)"
  exit 0
fi
if [ -n "$FAKE_CLAUDE_ARGS_OUT" ]; then
  for a in "$@"; do printf '%s\n' "$a" >> "$FAKE_CLAUDE_ARGS_OUT"; done
fi
if [ -n "$FAKE_CLAUDE_ENV_OUT" ]; then
  env > "$FAKE_CLAUDE_ENV_OUT"
fi

print_fixture() {
  if [ -n "$FAKE_CLAUDE_FIXTURE" ]; then
    while IFS= read -r line || [ -n "$line" ]; do
      printf '%s\n' "$line"
      sleep "${FAKE_CLAUDE_DELAY:-0}"
    done < "$FAKE_CLAUDE_FIXTURE"
  fi
}

# Conversation mode: one turn (the fixture) per stdin line; exit 0 on EOF.
if [ -n "$FAKE_CLAUDE_CONVERSATION" ]; then
  while IFS= read -r msg; do
    if [ -n "$FAKE_CLAUDE_STDIN_OUT" ]; then
      printf '%s\n' "$msg" >> "$FAKE_CLAUDE_STDIN_OUT"
    fi
    print_fixture
  done
  exit 0
fi

# One-shot mode: read the first user message (stdin stays open), play the fixture.
IFS= read -r msg
if [ -n "$FAKE_CLAUDE_STDIN_OUT" ]; then
  printf '%s\n' "$msg" > "$FAKE_CLAUDE_STDIN_OUT"
fi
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
