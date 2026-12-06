//! The chat model: a chat's stored messages as the blocks the view draws.
//!
//! This module will hold `Shown` (the user's text, the steps line, an answer's text, thread and
//! event cards, `Open all`, notes and buttons), `shown`, which builds them from the store's
//! messages and the cards the store could draw, the four suggested prompts, and `title_of`, a
//! chat's title from its first question.
//!
//! Filled in by Task 5 of the mail agent plan
//! (`docs/superpowers/plans/2026-12-06-mail-agent-ask.md`).
