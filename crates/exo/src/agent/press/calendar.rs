//! Presses of the buttons on the cards of proposals to change the calendar.
//!
//! [`Mail::agent_press_calendar`] is called once a press has moved the act's state
//! (`press/mod.rs` says how) and ends, on every path, with [`Mail::agent_act_ended`]. It has:
//!
//! - `Decline` for every proposal, which the move of its state has already carried out;
//! - `Approve` for an `rsvp`, an `event_create`, an `event_change` and an `event_delete`.
//!
//! This is the only place the agent's work reaches the calendar, and it gets here only by the
//! user's press. What to do is read from the act's payload (`tools/act_calendar.rs`), never
//! from anything the model says at the time.
//!
//! A proposal about an event was made from the event as it was then, and the press may come
//! days later. So before anything is done the event is found again by its key on its day, off
//! the frame, and compared with what the card shows: its title, its times, its guests and its
//! place. One that is gone, or that differs in any of those, is refused with a sentence, and
//! nothing is changed. The rules that let the proposal be made (the user is invited, or
//! organizes it, or can write to its calendar) are checked again too.
//!
//! The change is queued with the account's calendar by the same code as a change the user
//! makes in the calendar (`calendar/proposed.rs`), to go at once, and its guests are told as
//! they are then. Nothing of an event is logged from here.

use exo_store::Act;
use jiff::Timestamp;

use super::NOT_YET;
use crate::{
    Mail,
    agent::{
        acts::Press,
        tools::act_calendar::{self, At, Day, Proposal},
    },
    calendar::proposed,
};

/// What a card says of an event that isn't on its day any more.
const GONE: &str = "The event is no longer there.";
/// What a card says of an event that isn't as its card shows it any more.
const CHANGED: &str = "The event changed after this was proposed. Ask again.";
/// The note of a proposal that was carried out.
const SENT: &str = "Sent to the calendar";

impl Mail {
    /// Carries out `press` on `act`, a proposal to change the calendar, whose state the press
    /// has already moved.
    pub(in crate::agent) fn agent_press_calendar(
        &mut self,
        act: Act,
        press: Press,
        _now: Timestamp,
    ) {
        match (act_calendar::proposal(&act), press) {
            // Saying no changes nothing but the act's state, which is moved already.
            (_, Press::Decline) => self.agent_act_ended(&act.id, Ok(None)),
            (Some(Proposal::Create(made)), Press::Approve) => {
                let zone = self.now.time_zone().clone();
                let result = match made.event(&zone) {
                    Some(new) => {
                        self.calendar_create_proposed(&new);
                        Ok(Some(SENT.to_owned()))
                    }
                    None => Err(NOT_YET.to_owned()),
                };
                self.agent_act_ended(&act.id, result);
            }
            (Some(proposal), Press::Approve) => self.agent_approve_event(act, proposal),
            _ => self.agent_act_ended(&act.id, Err(NOT_YET.to_owned())),
        }
    }

    /// Carries out `proposal`, which is what `act` proposes for an event and which the user
    /// has just approved: reads the event's day from the store, off the frame, and then makes
    /// the change if the event is still as the card shows it.
    fn agent_approve_event(&mut self, act: Act, proposal: Proposal) {
        let day = match &proposal {
            Proposal::Answer(answer) => answer.at.day,
            Proposal::Change(edit) => edit.at.day,
            Proposal::Delete(deletion) => deletion.at.day,
            // A new event has no event to find, and is made without coming here.
            Proposal::Create(_) => {
                self.agent_act_ended(&act.id, Err(NOT_YET.to_owned()));
                return;
            }
        };
        let shown = self
            .account
            .settings()
            .calendars_where(|calendar| calendar.show);
        let zone = self.now.time_zone().clone();
        let (store, ui) = (self.account.loader().store, self.ui_sender());
        self.account.runtime().spawn(async move {
            let read = Day::read(&store, &shown, day, &zone).await;
            ui.send(move |mail| {
                let result = read.and_then(|day| mail.agent_change_event(&day, &proposal));
                mail.agent_act_ended(&act.id, result.map(|()| Some(SENT.to_owned())));
            });
        });
    }

    /// Makes the change `proposal` proposes to its event, found again in `day`, or says why it
    /// can't be made: the event is gone, or it isn't as the proposal's card shows it, or the
    /// user may no longer do this with it.
    fn agent_change_event(&mut self, day: &Day, proposal: &Proposal) -> Result<(), String> {
        let zone = self.now.time_zone().clone();
        let mail = self.account.email().to_owned();
        let find = |at: &At| {
            let found = day.find(&mail, &zone, &at.key).ok_or(GONE)?;
            if found.stored.unsynced {
                return Err(proposed::NOT_SAVED_YET);
            }
            if at.still(&found) {
                Ok(found)
            } else {
                Err(CHANGED)
            }
        };
        match proposal {
            Proposal::Answer(answer) => {
                let found = find(&answer.at)?;
                if !found.can_answer() || (answer.all && !found.repeats()) {
                    return Err(CHANGED.to_owned());
                }
                self.calendar_answer_proposed(&found, answer.status, answer.all);
            }
            Proposal::Change(edit) => {
                let found = find(&edit.at)?;
                let changes = edit.changes(&zone).ok_or(NOT_YET)?;
                // What the user may do with it, and whether the edit is still one, by the
                // rules it was proposed under.
                let plan = proposed::plan(&found, &changes, edit.all).map_err(|_| CHANGED)?;
                self.calendar_change_proposed(&found, &plan);
            }
            Proposal::Delete(deletion) => {
                let found = find(&deletion.at)?;
                if !found.can_delete() || (deletion.all && !found.repeats()) {
                    return Err(CHANGED.to_owned());
                }
                self.calendar_delete_proposed(&found, deletion.all);
            }
            Proposal::Create(_) => return Err(NOT_YET.to_owned()),
        }
        Ok(())
    }
}
