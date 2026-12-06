//! The run controller: one task per run, which writes each step to the store and posts it
//! to the page.
//!
//! This module will hold the pump that owns a run's steps, the page's live state for each
//! running chat, and stopping: dropping a run's handle ends its task and kills its program.
//!
//! Filled in by Task 5 of the mail agent plan
//! (`docs/superpowers/plans/2026-12-06-mail-agent-ask.md`).
