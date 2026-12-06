//! Citations: the `[[thread:ID]]` and `[[event:DAY:KEY]]` marks in an answer.
//!
//! This module will hold `Cite`, `Piece` and `split`, which cuts an answer into its text and its
//! citations. A citation that is malformed is removed, so no raw `[[…]]` is ever shown.
//!
//! Filled in by Task 5 of the mail agent plan
//! (`docs/superpowers/plans/2026-12-06-mail-agent-ask.md`).
