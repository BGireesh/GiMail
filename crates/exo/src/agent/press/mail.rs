//! Presses of the buttons on the cards of acts that changed mail.
//!
//! [`Mail::agent_press_mail`] is called once a press has moved the act's state (`press/mod.rs`
//! says how) and ends, on every path, with [`Mail::agent_act_ended`]. It has `Undo` for the
//! acts that set a flag, `star` and `read`. Wave 1 A of the mail agent stage 2 plan adds `Undo`
//! for its other acts (`done`, `label`, `snooze`, `note`) and `Approve` for `trash`, each an
//! arm of the match there.
//!
//! Taking a change back follows one rule, which `Undo` of a flag shows: read what each thread
//! the act changed is like now, and take back only the ones that still show what the act did.
//! A thread the user has changed by hand since is theirs. The card then says how many were
//! taken back when it wasn't all of them. The change itself goes through the account, as one
//! the user makes does, so the list updates at once and the mail server is told.

use exo_store::{Act, ThreadId};
use jiff::Timestamp;

use super::NOT_YET;
use crate::{
    Mail,
    agent::{
        acts::{self, Before, Press},
        tools::act_mail,
    },
};

impl Mail {
    /// Carries out `press` on `act`, an act that changed mail, whose state the press has
    /// already moved.
    pub(in crate::agent) fn agent_press_mail(&mut self, act: Act, press: Press, _now: Timestamp) {
        match (press, act_mail::changed(&act)) {
            (Press::Undo, Some(changed)) => self.agent_unflag(act, changed),
            _ => self.agent_act_ended(&act.id, Err(NOT_YET.to_owned())),
        }
    }

    /// Takes back `act`, which set a flag on the threads `changed`: reads what they are like
    /// now, off the frame, and then changes the ones that are still as the act left them.
    fn agent_unflag(&mut self, act: Act, changed: Vec<ThreadId>) {
        let (store, ui) = (self.account.loader().store, self.ui_sender());
        self.account.runtime().spawn(async move {
            let present = acts::present(&store, &changed).await;
            ui.send(move |mail| mail.agent_unflagged(&act, changed.len(), present));
        });
    }

    /// Takes back the flag `act` set on the threads that still have it, of the `changed` it
    /// set it on, given what they are like now (`present`), and ends the press.
    fn agent_unflagged(&mut self, act: &Act, changed: usize, present: Result<Vec<Before>, String>) {
        let taking = present.and_then(|present| {
            act_mail::taking_back(act, &present).ok_or_else(|| NOT_YET.to_owned())
        });
        let (threads, mutation) = match taking {
            Ok(taking) => taking,
            Err(why) => {
                self.agent_act_ended(&act.id, Err(why));
                return;
            }
        };
        if !threads.is_empty() {
            let ids: Vec<String> = threads
                .iter()
                .map(|thread| thread.as_str().to_owned())
                .collect();
            self.account.apply(&ids, mutation, None);
        }
        let note =
            (threads.len() < changed).then(|| format!("Took back {} of {changed}", threads.len()));
        self.agent_act_ended(&act.id, Ok(note));
    }
}
