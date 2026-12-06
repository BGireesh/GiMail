//! The run's tool server: MCP over a Unix socket in the run's private folder.
//!
//! Claude Code wants a command to launch for a tool server, so it is given `/usr/bin/nc -U
//! <socket>`, which relays its standard input and output to the socket byte for byte. This
//! module will hold the server (`Server`, its `Called` reports of each tool call and the step
//! limit), the JSON-RPC answers (`answer`: `initialize`, `ping`, `tools/list`, `tools/call`, and
//! an error for everything else), the relay command (`relay`) and the `mcp.json` that names it
//! (`config`).
//!
//! Filled in by Task 2 of the mail agent plan
//! (`docs/superpowers/plans/2026-12-06-mail-agent-ask.md`).
