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
//! days later, after its organizer has changed it on another device. So before anything is
//! done the event's day is read again from the calendar's server, off the frame
//! ([`Day::refreshed`]), and the event is found again by its key and compared with what the
//! card shows ([`Day::again`]): its title, times, guests, place, description, organizer,
//! calendar, series and meeting link. One that is gone, or that differs in any of those, is
//! refused with a sentence, and nothing is changed. So is one whose day can't be read from
//! the server: what can't be checked isn't changed. The rules that let the proposal be made
//! (the user is invited, or organizes it, or can write to its calendar) are checked again
//! too, and so is what the card says will happen: who is told, and whose calendar the event
//! leaves. A new event is checked against the account's calendars: the one it was to go on
//! must still be the account's own and one the user can write to.
//!
//! The change is queued with the account's calendar by the same code as a change the user
//! makes in the calendar (`calendar/proposed.rs`), to go at once, and its guests are told as
//! they are then. The calendar's server may still refuse it. The queue reports a refusal as
//! it does for a change made in the calendar, in a notice, and has nothing by which a refusal
//! could be tied back to the act, so the act's note says only what is known: that the change
//! was sent, and where a refusal would show. Nothing of an event is logged from here.

use exo_store::{AccountCalendar, Act};
use jiff::Timestamp;

use super::NOT_YET;
use crate::{
    Mail,
    agent::{
        acts::Press,
        tools::{
            STORE_FAILED,
            act_calendar::{self, CHANGED, Day, Proposal, SENT},
        },
    },
};

/// What an approved proposal is checked against, read off the frame.
enum Read {
    /// The account's calendars as last listed, for a new event.
    Calendars(Vec<AccountCalendar>),
    /// The day of the proposal's event, read again from the calendar's server.
    Day(Day),
}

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
            (Some(proposal), Press::Approve) => self.agent_approve_proposal(act, proposal),
            _ => self.agent_act_ended(&act.id, Err(NOT_YET.to_owned())),
        }
    }

    /// Carries out `proposal`, which is what `act` proposes and which the user has just
    /// approved. What it is checked against is read off the frame first: for a new event the
    /// account's calendars, and for a proposal about an event the event's day, from the
    /// calendar's server. Then the change is made, if it is still what the card shows.
    fn agent_approve_proposal(&mut self, act: Act, proposal: Proposal) {
        let shown = self
            .account
            .settings()
            .calendars_where(|calendar| calendar.show);
        let zone = self.now.time_zone().clone();
        let (store, ui) = (self.account.loader().store, self.ui_sender());
        self.account.runtime().spawn(async move {
            let read = match proposal.at() {
                Some(at) => Day::refreshed(&store, &shown, &zone, at)
                    .await
                    .map(Read::Day),
                // An error may quote what it was reading, so it is dropped.
                None => store
                    .calendars()
                    .await
                    .map(Read::Calendars)
                    .map_err(|_| STORE_FAILED.to_owned()),
            };
            ui.send(move |mail| {
                let result = read.and_then(|read| mail.agent_carry_out(&read, &proposal));
                mail.agent_act_ended(&act.id, result.map(|()| Some(SENT.to_owned())));
            });
        });
    }

    /// Makes the change `proposal` proposes, checked against `read`, or says why it can't be
    /// made: its event is gone or isn't as the proposal's card shows it, the user may no
    /// longer do this with it, it would no longer do what the card says, or a new event's
    /// calendar can no longer take it.
    fn agent_carry_out(&mut self, read: &Read, proposal: &Proposal) -> Result<(), String> {
        let zone = self.now.time_zone().clone();
        let mail = self.account.email().to_owned();
        match (proposal, read) {
            (Proposal::Create(made), Read::Calendars(calendars)) => {
                let new = made.checked(calendars, &mail, &zone)?;
                self.calendar_create_proposed(&new);
            }
            (Proposal::Answer(answer), Read::Day(day)) => {
                let found = day.again(&mail, &zone, &answer.at)?;
                if !answer.still(&found) {
                    return Err(CHANGED.to_owned());
                }
                self.calendar_answer_proposed(&found, answer.status, answer.all);
            }
            (Proposal::Change(edit), Read::Day(day)) => {
                let found = day.again(&mail, &zone, &edit.at)?;
                // What the user may do with it, whether the edit is still one, and whether
                // it tells whom the card says, by the rules it was proposed under.
                let plan = edit.plan(&found, &zone)?;
                self.calendar_change_proposed(&found, &plan);
            }
            (Proposal::Delete(deletion), Read::Day(day)) => {
                let found = day.again(&mail, &zone, &deletion.at)?;
                if !deletion.still(&found) {
                    return Err(CHANGED.to_owned());
                }
                self.calendar_delete_proposed(&found, deletion.all);
            }
            // A proposal is never read against what another kind is checked with.
            _ => return Err(NOT_YET.to_owned()),
        }
        Ok(())
    }
}
