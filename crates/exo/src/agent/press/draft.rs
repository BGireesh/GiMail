//! Presses of the buttons on the cards of drafts the agent wrote and of proposals to send.
//!
//! Nothing is carried out here yet: every press ends as one that isn't available. Wave 1 B of
//! the mail agent stage 2 plan fills in [`Mail::agent_press_draft`] (`Open`, `Edit` and
//! `Discard` for a `draft`, `Approve` for a `send`), keeping its name and its arguments.
//! `press/mod.rs` says when it is called and how it must end, and `press/mail.rs` is the
//! worked example.

use exo_store::Act;
use jiff::Timestamp;

use super::NOT_YET;
use crate::{Mail, agent::acts::Press};

impl Mail {
    /// Carries out `press` on `act`, a draft or a proposal to send, whose state the press has
    /// already moved. Not available yet.
    pub(in crate::agent) fn agent_press_draft(&mut self, act: Act, _press: Press, _now: Timestamp) {
        self.agent_act_ended(&act.id, Err(NOT_YET.to_owned()));
    }
}
