//! The mail tools: `search_mail`, `read_thread`, `list_labels`, `waiting_on_me` and
//! `waiting_on_them`.
//!
//! Each reads the account's stored mail and returns small JSON with a ready `cite` for every
//! thread. A body is text without its quoted reply and signature, cut to the cap with a flag
//! that says so.
//!
//! Filled in by Task 4 of the mail agent plan
//! (`docs/superpowers/plans/2026-12-06-mail-agent-ask.md`).
