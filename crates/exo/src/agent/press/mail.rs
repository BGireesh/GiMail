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
//! store as it is now, off the frame. This file makes the changes it is told to, through the
//! account, as a change the user makes is: the list updates at once and the mail server is
//! told.
//!
//! Taking a change back follows one rule: read what each thread the act changed is like now,
//! and take back only the ones that still show what the act did. A thread the user has
//! changed by hand since is theirs. The card then says how many were taken back when it
//! wasn't all of them.

use exo_store::{Act, Mutation, ThreadId};
use jiff::Timestamp;

use super::NOT_YET;
use crate::{
    Mail,
    agent::{
        acts::{self, Before, Kind, Press},
        tools::act_mail::{self, Approval},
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
            (Some(_), Press::Approve) => self.agent_approve_mail(act),
            (Some(_), Press::Undo) => match act_mail::changed(&act) {
                Some(changed) => self.agent_take_back(act, changed),
                None => self.agent_act_ended(&act.id, Err(NOT_YET.to_owned())),
            },
            _ => self.agent_act_ended(&act.id, Err(NOT_YET.to_owned())),
        }
    }

    /// Makes `mutation` to `threads` through the account, unless there are none.
    fn agent_apply(&self, threads: &[ThreadId], mutation: Mutation) {
        if threads.is_empty() {
            return;
        }
        let ids: Vec<String> = threads
            .iter()
            .map(|thread| thread.as_str().to_owned())
            .collect();
        self.account.apply(&ids, mutation, None);
    }

    /// Takes back `act`, which changed the threads `changed`: reads what they are like now,
    /// off the frame, and then changes the ones that are still as the act left them.
    fn agent_take_back(&mut self, act: Act, changed: Vec<ThreadId>) {
        let (store, ui) = (self.account.loader().store, self.ui_sender());
        self.account.runtime().spawn(async move {
            let present = acts::present(&store, &changed).await;
            ui.send(move |mail| mail.agent_taken_back(&act, changed.len(), present));
        });
    }

    /// Takes back what `act` did to the threads that still show it, of the `changed` it
    /// changed, given what they are like now (`present`), and ends the press.
    fn agent_taken_back(
        &mut self,
        act: &Act,
        changed: usize,
        present: Result<Vec<Before>, String>,
    ) {
        let undoing = present
            .and_then(|present| act_mail::undoing(act, &present).ok_or_else(|| NOT_YET.to_owned()));
        let undoing = match undoing {
            Ok(undoing) => undoing,
            Err(why) => {
                self.agent_act_ended(&act.id, Err(why));
                return;
            }
        };
        for (threads, mutation) in undoing.steps {
            self.agent_apply(&threads, mutation);
        }
        let note =
            (undoing.taken < changed).then(|| format!("Took back {} of {changed}", undoing.taken));
        self.agent_act_ended(&act.id, Ok(note));
    }

    /// Carries out `act`, a proposal the user has just approved: has it checked against the
    /// store as it is now, off the frame, and then makes its change.
    fn agent_approve_mail(&mut self, act: Act) {
        let (store, ui) = (self.account.loader().store, self.ui_sender());
        self.account.runtime().spawn(async move {
            let approval = act_mail::approve(&store, &act).await;
            ui.send(move |mail| mail.agent_approved_mail(&act, approval));
        });
    }

    /// Makes the change that approving `act` comes to, or says why it can't be made, and ends
    /// the press.
    fn agent_approved_mail(&mut self, act: &Act, approval: Result<Approval, String>) {
        match approval {
            Ok(approval) => {
                self.agent_apply(&approval.threads, approval.mutation);
                self.agent_act_ended(&act.id, Ok(approval.note));
            }
            Err(why) => self.agent_act_ended(&act.id, Err(why)),
        }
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
