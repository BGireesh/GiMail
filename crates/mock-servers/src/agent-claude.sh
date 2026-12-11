# A stand-in for Claude Code as the agent runs it: the commands of a `#!/bin/sh` script, used as
# what a fake `claude` does when it is asked to run (see `agent.rs` beside this file).
#
# It is started with the real command line, `claude -p --tools "" … --mcp-config mcp.json
# --allowed-tools A,B --system-prompt=…`, with the chat on standard input. It connects to the
# tool server named in the file after `--mcp-config` as Claude Code does, through the relay
# command named there, says what Claude Code 2.1.337 was seen to say first (`server/discover`,
# `initialize`, `notifications/initialized`, `tools/list`), prints the `init` line, and then
# plays `$HOME/agent-script` if there is one.
#
# What it was given is left in `$HOME`: its arguments in `agent-args`, one a line; its standard
# input in `agent-stdin`; the folder it runs in in `agent-folder`; its process number as a line
# in `started`; the reply to `tools/list` in `agent-tools`; and the reply to each call it makes,
# one a line, in `agent-results`.
#
# A line of the script is one of these. `Script` in `agent.rs` writes them, each JSON line whole,
# so nothing here has to understand JSON.
#
#   print LINE        print LINE to standard output, as a line of the stream
#   call REQUEST      send REQUEST to the tool server and wait for one reply
#   call-last REQUEST as `call`, with each "$last:/json/pointer" string in REQUEST replaced by
#                     the value there in the `data` of the last reply in `agent-results`
#                     (`$HOME/agent-last.pl`, which `Script` writes too, does that with perl)
#   hold              wait for a `sleep` whose process number is in `$HOME/child`
#   exit CODE         end with CODE
#   init              print the `init` line here
#   no-init           don't print the `init` line before the script is played
#   init-tools JSON   what the `init` line lists as its tools, instead of the allowed ones
#   exo-status WORD   what the `init` line says of the tool server, instead of the truth

# A tool server that has gone must not end this with a signal.
trap '' PIPE

for arg in "$@"; do printf '%s\n' "$arg"; done > "$HOME/agent-args"
config=
allowed=
previous=
for arg in "$@"; do
  case "$previous" in
  --mcp-config) config=$arg ;;
  --allowed-tools) allowed=$arg ;;
  esac
  previous=$arg
done
cat > "$HOME/agent-stdin"
pwd > "$HOME/agent-folder"
echo $$ >> "$HOME/started"

# The relay command and the socket, from the one line of JSON in the config.
relay=$(sed -n 's/.*"command":"\([^"]*\)".*/\1/p' "$config")
socket=$(sed -n 's/.*"args":\["-U","\([^"]*\)"\].*/\1/p' "$config")

# The relay's standard input and output are two fifos here, held open as 3 and 4.
mkfifo to-exo from-exo
"$relay" -U "$socket" < to-exo > from-exo 2> /dev/null &
relay_pid=$!
trap 'kill "$relay_pid" 2> /dev/null' EXIT
exec 3> to-exo 4< from-exo

# Sends a line to the tool server. Not with the shell's own `printf`: when the server has gone,
# that one keeps what it couldn't write and prints it with the next thing printed.
send() {
  [ -n "$gone" ] || /usr/bin/printf '%s\n' "$1" >&3 2> /dev/null
}

# Sends a request and leaves its reply in `reply`, which is empty once the server has gone.
gone=
ask() {
  reply=
  send "$1"
  [ -n "$gone" ] || IFS= read -r reply <&4
  [ -n "$reply" ] || gone=yes
}

ask '{"jsonrpc":"2.0","id":0,"method":"server/discover","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientInfo":{"name":"claude-code","title":"Claude Code","version":"2.1.337"}}}}'
ask '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{"roots":{"listChanged":true},"elicitation":{"form":{},"url":{}}},"clientInfo":{"name":"claude-code","title":"Claude Code","version":"2.1.337"}}}'
initialized=$reply
send '{"jsonrpc":"2.0","method":"notifications/initialized"}'
ask '{"jsonrpc":"2.0","id":2,"method":"tools/list"}'
printf '%s\n' "$reply" > "$HOME/agent-tools"

status=connected
[ -n "$initialized" ] || status=failed
tools='[]'
if [ -n "$allowed" ]; then
  tools="[\"$(printf '%s' "$allowed" | sed 's/,/","/g')\"]"
fi
script="$HOME/agent-script"
no_init=
if [ -f "$script" ]; then
  claimed=$(sed -n 's/^init-tools //p' "$script")
  [ -z "$claimed" ] || tools=$claimed
  claimed=$(sed -n 's/^exo-status //p' "$script")
  [ -z "$claimed" ] || status=$claimed
  no_init=$(sed -n 's/^no-init$/yes/p' "$script")
fi

# Prints the `init` line: what the program started with.
init_line() {
  printf '{"type":"system","subtype":"init","cwd":"%s","session_id":"00000000-0000-4000-8000-000000000000","tools":%s,"mcp_servers":[{"name":"exo","status":"%s","source":"dynamic"}],"model":"claude-fable-5-2","permissionMode":"default"}\n' "$(pwd)" "$tools" "$status"
}
[ -n "$no_init" ] || init_line

[ -f "$script" ] || exit 0
while IFS= read -r line <&5; do
  op=${line%% *}
  rest=${line#* }
  case "$op" in
  print) printf '%s\n' "$rest" ;;
  init) init_line ;;
  call)
    ask "$rest"
    printf '%s\n' "$reply" >> "$HOME/agent-results"
    ;;
  call-last)
    # Left as it is when nothing could fill it: no perl, no program, no last reply.
    filled=$(printf '%s\n' "$rest" | perl "$HOME/agent-last.pl" "$HOME/agent-results" 2> /dev/null)
    [ -n "$filled" ] || filled=$rest
    ask "$filled"
    printf '%s\n' "$reply" >> "$HOME/agent-results"
    ;;
  hold)
    sleep 300 &
    held=$!
    echo "$held" > "$HOME/child"
    wait "$held"
    rm -f "$HOME/child"
    ;;
  exit) exit "$rest" ;;
  esac
done 5< "$script"
