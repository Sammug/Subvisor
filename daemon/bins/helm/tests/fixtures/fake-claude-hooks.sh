#!/bin/sh
# Stand-in for `claude plugin ...`: logs one argv line per call to $FAKE_CLAUDE_LOG.
# FAKE_CLAUDE_FAIL_ON: exit 1 (message on stderr) when the argv line contains this text.
# FAKE_CLAUDE_LIST: what `claude plugin list` prints.
line="$*"
[ -n "$FAKE_CLAUDE_LOG" ] && printf '%s\n' "$line" >> "$FAKE_CLAUDE_LOG"
if [ -n "$FAKE_CLAUDE_FAIL_ON" ]; then
  case "$line" in
    *"$FAKE_CLAUDE_FAIL_ON"*) echo "${FAKE_CLAUDE_FAIL_MSG:-boom}" >&2; exit 1 ;;
  esac
fi
if [ "$line" = "plugin list" ]; then
  printf '%s\n' "$FAKE_CLAUDE_LIST"
fi
exit 0
