//! The agent's toolbox: the tools a run may call, over one account's store.
//!
//! This module will hold `Toolbox` and its `Sources` (the account's store, its address, the time
//! zone, the clock and the calendars to read), each tool's `Class` (stage 1 has Look tools
//! only), `wrap`, the wrapper that labels every result as untrusted content, `step_line`, the
//! line a step is shown as, and the caps on a body and on a whole result. The tools themselves
//! are in `mail`, `calendar`, `people` and `notes`.
//!
//! A toolbox reads one account and nothing else: no function here takes a second one.
//!
//! Filled in by Task 4 of the mail agent plan
//! (`docs/superpowers/plans/2026-12-06-mail-agent-ask.md`).

mod calendar;
mod mail;
mod notes;
mod people;
#[cfg(test)]
mod tests;
