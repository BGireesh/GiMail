//! Presses of the buttons on the cards of acts that changed mail.
//!
//! [`Mail::agent_press_mail`] is called once a press has moved the act's state (`press/mod.rs`
//! says how) and ends, on every path, with [`Mail::agent_act_ended`]. It has:
//!
//! - `Undo` for every act that changed threads (`star`, `read`, `done`, `label`, `snooze`, and
//!   `trash` once it was approved);
//! - `Approve` for a proposal: `trash`, and any of the others that named too many threads to
//!   be done without asking;
//! - `Decline` for a proposal, which the move of its state has already carried out;
//! - `Delete note` for `note`.
//!
//! What each press should do is worked out in `tools/act_mail.rs`, from the act and from the
//! store as it is now, and its change to threads is made there too, in the store, off the
//! frame, as the agent's tools make theirs. This file starts that, wakes the loop that sends
//! the store's changes to the mail server, and ends the press with how the change really
//! went: a press is never ended as done before its change is made, and one whose change
//! couldn't be made ends with the sentence that says so, which fails an approval and leaves a
//! change that couldn't be taken back as it was.
//!
//! An approval says in the act's payload that its change is applied (`act_mail::applied`)
//! just before the change is made, and `Undo` is for an approved act from then on. So a change
//! never stands without an `Undo`, whatever fails or quits after it is made; an `Undo` of a
//! change that didn't land takes back nothing. While the approval's own press is in flight
//! this page shows the card no buttons, and an `Undo` from another window that gets in before
//! the change is caught up with when the change is made (`act_mail::carry_out`): the change
//! is taken back and the act says `Undone`, or, when it can't be taken back, the act is
//! approved again, so that a change that stands always has its `Undo`.
//!
//! Taking a change back follows one rule: read what each thread the act changed is like now,
//! and take back only the ones that still show what the act did. A thread the user has
//! changed by hand since is theirs. The card then says how many were taken back when it
//! wasn't all of them, or that they were already as they were when none showed the change.

use exo_store::Act;
use jiff::Timestamp;

use super::NOT_YET;
use crate::{
    Mail,
    agent::{
        acts::{Kind, Press},
        tools::act_mail,
    },
};

impl Mail {
    /// Carries out `press` on `act`, an act that changed mail, whose state the press has
    /// already moved.
    pub(in crate::agent) fn agent_press_mail(&mut self, act: Act, press: Press, now: Timestamp) {
        match (Kind::parse(&act.kind), press) {
            // Saying no changes nothing but the act's state, which is moved already.
            (_, Press::Decline) => self.agent_act_ended(&act.id, Ok(None)),
            (Some(Kind::Note), Press::Discard | Press::Undo) => {
                self.agent_delete_note(act, press, now);
            }
            (Some(_), Press::Approve) => self.agent_approve_mail(act, now),
            (Some(_), Press::Undo) if act_mail::changed(&act).is_some() => {
                self.agent_take_back(act);
            }
            _ => self.agent_act_ended(&act.id, Err(NOT_YET.to_owned())),
        }
    }

    /// Takes back `act`, which changed threads, off the frame: the threads that still show
    /// what it did are changed back in the store, and the press ends once they are, with how
    /// it went.
    fn agent_take_back(&mut self, act: Act) {
        let (store, ui) = (self.account.loader().store, self.ui_sender());
        let flush = self.account.flush_wake();
        self.account.runtime().spawn(async move {
            let taken = act_mail::take_back(&store, &act).await;
            // Also after a failure: the steps before the one that failed were made.
            flush.wake();
            ui.send(move |mail| mail.agent_act_ended(&act.id, taken));
        });
    }

    /// Carries out `act`, a proposal the user has just approved, off the frame: it is checked
    /// against the store as it is now, its payload is made to say the change is applied, the
    /// change is made in the store, and only then does the press end as done. When the check
    /// refuses it or the change can't be made, the press ends with why, which fails the act.
    /// `now` is when the button was pressed, which is the time on whatever the carrying out
    /// writes to the act itself.
    fn agent_approve_mail(&mut self, act: Act, now: Timestamp) {
        let (store, ui) = (self.account.loader().store, self.ui_sender());
        let flush = self.account.flush_wake();
        self.account.runtime().spawn(async move {
            let carried = match act_mail::approve(&store, &act).await {
                Ok(approval) => act_mail::carry_out(&store, &act.id, approval, now).await,
                Err(why) => Err(why),
            };
            if carried.is_ok() {
                flush.wake();
            }
            ui.send(move |mail| mail.agent_act_ended(&act.id, carried));
        });
    }

    /// Deletes the note `act` added, if it is still what the agent wrote, and ends the press.
    /// `Delete note` moves no state by itself, so the act is moved to undone here, by the one
    /// press that gets there first; `Undo` has moved it already.
    fn agent_delete_note(&mut self, act: Act, press: Press, now: Timestamp) {
        let claim = press == Press::Discard;
        let (store, ui) = (self.account.loader().store, self.ui_sender());
        self.account.runtime().spawn(async move {
            let deleting = act_mail::discarding(&store, &act, claim, now).await;
            ui.send(move |mail| match deleting {
                Ok(note) => {
                    if let Some(note) = note {
                        mail.account.delete_note(note);
                    }
                    mail.agent_act_ended(&act.id, Ok(None));
                }
                Err(why) => mail.agent_act_ended(&act.id, Err(why)),
            });
        });
    }
}

/// The two steps of a press that the page takes around an act's domain (`press/mod.rs`), on a
/// store and with no page, for the tests of what the domain does between them
/// (`tools/tests/act_mail.rs`): two windows that press at once are then two calls in the order
/// the test puts them in.
#[cfg(test)]
impl Mail {
    /// Moves act `id` in `store` as a press of `press` does before the act's domain carries
    /// it out: from a state the press applies to, to the state and note the press leaves it
    /// with. Returns the state it was in, and the act as the press left it, or `None` when
    /// the press didn't apply to it or it couldn't be read.
    pub(in crate::agent) async fn agent_press_moved(
        store: &exo_store::Store,
        id: &exo_store::ActId,
        press: Press,
        now: Timestamp,
    ) -> (Option<exo_store::ActState>, Option<Act>) {
        let Ok(Some(before)) = store.act(id).await else {
            return (None, None);
        };
        let domain = Kind::parse(&before.kind).map(Kind::domain);
        let applied =
            domain == Some(crate::agent::acts::Domain::Mail) && act_mail::applied(&before);
        let moved = match super::moves(press, domain, applied) {
            Some((from, to, note)) => store
                .move_act(id, from, to, note, now)
                .await
                .unwrap_or(false),
            None => true,
        };
        let act = if moved {
            store.act(id).await.ok().flatten()
        } else {
            None
        };
        (Some(before.state), act)
    }

    /// Writes to `store` how the press `press` of act `id` ended, which found the act in
    /// `was`, as the page does once the act's domain says how it went.
    pub(in crate::agent) async fn agent_press_ended(
        store: &exo_store::Store,
        id: &exo_store::ActId,
        press: Press,
        was: Option<exo_store::ActState>,
        result: Result<Option<String>, String>,
        now: Timestamp,
    ) -> exo_store::Result<()> {
        super::end(store, id, Some(press), was, result, now).await
    }
}
