#!/bin/sh
# A stand-in for Claude Code in the integration tests (`support/ai.rs`). It is started with the
# real command lines: `claude auth status`, and
# `claude -p … --output-format json --system-prompt=INSTRUCTIONS [--model=M]` with the text on
# standard input. Its answer is one line of JSON on standard output, whose `result` is the answer.
# Started for a run of the agent (`claude -p … --mcp-config FILE …`), it becomes `claude-agent`,
# the scripted stand-in in the same folder, which says at its own top what it leaves behind.
#
# What it was asked is left in `$HOME`: a line in `started` for each request, the text in `text`,
# and the instructions in `instructions`. A test says how it answers with files there: `hold`
# (wait until the `sleep` whose process number is in `child` ends), `fail` (print it, a line of
# JSON, and exit 1), `answer` (print it, a line of JSON), `sed` (answer with the text it was
# given, changed by that script). With none of them it answers with the text it was given, which
# must have no tab or other control character in it but line ends.

if [ "$1" = "auth" ]; then
  echo '{"loggedIn": true, "authMethod": "claude.ai"}'
  exit 0
fi

# A run of the agent, which is when it is given `--mcp-config`, is played by the scripted
# stand-in the fixture writes beside this one (`mock_servers::agent::CLAUDE_AGENT`).
for arg in "$@"; do
  if [ "$arg" = "--mcp-config" ]; then
    exec "$(dirname "$0")/claude-agent" "$@"
  fi
done

echo $$ >> "$HOME/started"
for arg in "$@"; do
  case "$arg" in
  --system-prompt=*) printf '%s\n' "${arg#--system-prompt=}" > "$HOME/instructions" ;;
  esac
done
cat > "$HOME/text"

if [ -f "$HOME/hold" ]; then
  sleep 300 &
  echo $! > "$HOME/child"
  wait
  rm -f "$HOME/child"
fi

if [ -f "$HOME/fail" ]; then
  cat "$HOME/fail"
  exit 1
fi

if [ -f "$HOME/answer" ]; then
  cat "$HOME/answer"
  exit 0
fi

# The text as a JSON string: `\` and `"` escaped, and its lines joined by `\n`.
if [ -f "$HOME/sed" ]; then
  sed -f "$HOME/sed" "$HOME/text"
else
  cat "$HOME/text"
fi |
  sed -e 's/\\/\\\\/g' -e 's/"/\\"/g' |
  awk '
    BEGIN { printf "{\"is_error\":false,\"result\":\"" }
    NR > 1 { printf "\\n" }
    { printf "%s", $0 }
    END { print "\"}" }
  '
