//! Claude Code's `stream-json` output, read a line at a time.
//!
//! This module will hold the lines a run cares about (`Line`: the `init` line with the tools the
//! program started with and whether Exo's tool server connected, the assistant's text, and the
//! result) and the reader that tells them apart (`claude`). Every other line is passed over:
//! tool steps come from Exo's own server, not from here.
//!
//! Filled in by Task 2 of the mail agent plan
//! (`docs/superpowers/plans/2026-12-06-mail-agent-ask.md`).
