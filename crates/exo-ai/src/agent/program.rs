//! A run's command line and standard input.
//!
//! This module will hold the program a run starts (`claude`: Claude Code with no tools of its
//! own, Exo's tool server from `mcp.json`, and the fixed instructions as the only words on the
//! command line) and what is written to its standard input (`conversation`: the run's context
//! and the chat's turns, each between the run's tags).
//!
//! Filled in by Task 2 of the mail agent plan
//! (`docs/superpowers/plans/2026-12-06-mail-agent-ask.md`).
