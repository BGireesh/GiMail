//! The tools that propose changes to the calendar, and the cards of what they proposed.
//!
//! One of the three domain modules the toolbox reads (`tools/mod.rs` says how they plug in;
//! `act_mail.rs` is the worked example). It has no tools yet. Wave 1 C of the mail agent stage
//! 2 plan puts `propose_rsvp`, `propose_event`, `propose_event_change` and
//! `propose_event_delete` here: a row for each in [`CLASSES`], its listing in [`specs`], an arm
//! in [`run`] and in [`line`], and the cards and the lines for later turns of the `rsvp` and
//! `event_*` kinds of act in [`card`] and [`told`]. Their cards' buttons are carried out in
//! `agent/press/calendar.rs`.

use exo_ai::agent::ToolSpec;
use exo_store::Act;
use serde_json::Value;

use super::{Class, Outcome, Toolbox};
use crate::agent::acts::ActCard;

/// This module's tools and their classes, in the order they are listed. None yet.
pub(super) const CLASSES: &[(&str, Class)] = &[];

/// This module's tools, as a run lists them. None yet.
pub(super) fn specs(_toolbox: &Toolbox) -> Vec<ToolSpec> {
    Vec::new()
}

/// Runs the tool named `name`, or is `None` when it isn't one of this module's, as none is
/// yet.
pub(super) async fn run(_toolbox: &Toolbox, _name: &str, _arguments: &Value) -> Option<Outcome> {
    None
}

/// The line of a call to `tool` among an answer's steps, or `None` when the tool isn't one of
/// this module's, as none is yet.
pub(super) fn line(
    _tool: &str,
    _arguments: &Value,
    _outcome: Option<(bool, &str)>,
) -> Option<String> {
    None
}

/// The card of `act`, when it is one of this module's. None is drawn yet.
pub(crate) fn card(_act: &Act) -> Option<ActCard> {
    None
}

/// The line a later turn is given about `act`, when it is one of this module's. None yet.
pub(crate) fn told(_act: &Act) -> Option<String> {
    None
}
