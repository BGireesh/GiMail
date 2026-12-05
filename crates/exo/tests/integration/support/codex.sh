#!/bin/sh
# A stand-in for Codex in the integration tests (`support/ai.rs`). It is started with the real
# command lines: `codex login status`, and
# `codex exec … -o answer.txt [--model=M] -` with the instructions and the framed text on
# standard input. Its answer is the file `-o` names, in the folder it is started in.
#
# What it was asked is left in `$HOME`: a line in `started` for each request, the text between
# the frame's tags in `text`, and what came before the frame in `instructions`. A test says how
# it answers with files there: `hold` (wait until the `sleep` whose process number is in `child`
# ends), `fail` (print it to standard error and exit 1), `answer` (answer with it), `sed` (answer
# with the text it was given, changed by that script). With none of them it answers with the text
# it was given.

if [ "$1" = "login" ]; then
  echo "Logged in using ChatGPT"
  exit 0
fi

echo $$ >> "$HOME/started"
out=answer.txt
while [ $# -gt 0 ]; do
  if [ "$1" = "-o" ]; then out=$2; fi
  shift
done

# The message ends with the closing tag, and the text is between the tags' lines.
cat > "$HOME/stdin"
tag=$(tail -n 1 "$HOME/stdin" | sed 's/^<\/\(.*\)>$/\1/')
awk -v first="<$tag>" -v last="</$tag>" '
  $0 == last { exit }
  inside { print }
  $0 == first { inside = 1 }
' "$HOME/stdin" > "$HOME/text"
awk -v first="<$tag>" '
  $0 == first { exit }
  { print }
' "$HOME/stdin" | sed '$d' > "$HOME/instructions"

if [ -f "$HOME/hold" ]; then
  sleep 300 &
  echo $! > "$HOME/child"
  wait
  rm -f "$HOME/child"
fi

if [ -f "$HOME/fail" ]; then
  cat "$HOME/fail" >&2
  exit 1
fi

if [ -f "$HOME/answer" ]; then
  cat "$HOME/answer" > "$out"
elif [ -f "$HOME/sed" ]; then
  sed -f "$HOME/sed" "$HOME/text" > "$out"
else
  cat "$HOME/text" > "$out"
fi
