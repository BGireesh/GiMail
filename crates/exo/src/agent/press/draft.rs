//! Presses of the buttons on the cards of drafts the agent wrote and of proposals to send.
//!
//! [`Mail::agent_press_draft`] is called once a press has moved the act's state (`press/mod.rs`
//! says how) and ends, on every path, with [`Mail::agent_act_ended`]. A draft's card has
//! `Open draft` and `Discard draft`. A proposal's has `Send`, `Edit` and `Don't send`.
//!
//! Every press but `Don't send` first reads the draft as the store has it now, off the frame,
//! and goes by that and not by what the card showed:
//!
//! - `Send` sends only the draft the card showed. One that is gone, or that differs from what
//!   the act recorded (its seal, [`crate::compose::seal`]), isn't sent, and the card says why.
//!   The send is the composer's: its checks, the hold for undo and the undo toast. The card
//!   then says `Sent`, and keeps saying it if the user takes the send back from the toast:
//!   the draft is back in their drafts then, and is theirs.
//! - `Open draft` and `Edit` close the Agent view and open the draft in the composer, a reply
//!   in its thread and a new mail in the pane. `3` comes back to the chat.
//! - `Discard draft` discards only a draft that is still as the agent wrote it, as the
//!   composer discards one, and turns down any proposal to send it that is still open. A
//!   draft the user has changed is kept.
//!
//! Nothing of a draft is logged from here.

use exo_store::{Act, ActState, StoredDraft};
use jiff::Timestamp;

use super::NOT_YET;
use crate::{
    Mail,
    agent::{
        acts::{Kind, Press},
        tools::{
            STORE_FAILED,
            act_draft::{self, Written},
        },
    },
};

/// What `Send` ends with when the draft is gone.
const NO_DRAFT: &str = "The draft is no longer there.";
/// What `Send` ends with when the draft is already held to be sent.
const BEING_SENT: &str = "The draft is already being sent.";
/// What a proposal's card says once the mail was sent.
const SENT: &str = "Sent";
/// What a proposal's card says once the user said no.
const NOT_SENT: &str = "Not sent";
/// What a draft's card says when the draft was sent meanwhile.
const ALREADY_SENT: &str = "Already sent";
/// What a draft's card says when the draft is gone.
const NOT_THERE: &str = "No longer there";
/// What a draft's card says when the user changed the draft and it was asked to discard it.
const KEPT: &str = "You changed this draft, so it was kept.";
/// What a draft's card says once it was discarded.
const DISCARDED: &str = "Discarded";
/// What a proposal's card says when its draft was discarded.
const DRAFT_DISCARDED: &str = "The draft was discarded";
/// What a card says when a draft that is being sent or failed to send was asked to open.
const NOT_OPENED: &str = "The draft is being sent, so it can't be opened here.";

/// The states of a draft's act while the draft stands.
const STANDING: &[ActState] = &[ActState::Done, ActState::Doing];

impl Mail {
    /// Carries out `press` on `act`, a draft or a proposal to send, whose state the press has
    /// already moved.
    pub(in crate::agent) fn agent_press_draft(&mut self, act: Act, press: Press, now: Timestamp) {
        let Some((kind, written)) = act_draft::written(&act) else {
            self.agent_act_ended(&act.id, Err(NOT_YET.to_owned()));
            return;
        };
        match (kind, press) {
            (Kind::Send, Press::Decline) => {
                self.agent_act_ended(&act.id, Ok(Some(NOT_SENT.to_owned())))
            }
            (Kind::Send, Press::Approve | Press::Edit)
            | (Kind::Draft, Press::Open | Press::Discard) => {
                self.agent_read_draft(act, press, written, now);
            }
            _ => self.agent_act_ended(&act.id, Err(NOT_YET.to_owned())),
        }
    }

    /// Reads the draft `written` names as the store has it now, off the frame, and whether a
    /// proposal of this chat to send it was approved, then carries `press` out.
    fn agent_read_draft(&mut self, act: Act, press: Press, written: Written, now: Timestamp) {
        let (store, ui) = (self.account.loader().store, self.ui_sender());
        self.account.runtime().spawn(async move {
            let stored = store.draft(&written.draft).await.map_err(drop);
            let sent = match store.chat_acts(&act.chat).await {
                Ok(acts) => acts.iter().any(|other| {
                    other.state == ActState::Approved
                        && matches!(
                            act_draft::written(other),
                            Some((Kind::Send, asked)) if asked.draft == written.draft
                        )
                }),
                Err(_) => false,
            };
            ui.send(move |mail| mail.agent_draft_read(act, press, &written, stored, sent, now));
        });
    }

    /// Carries out `press` on `act` given the draft as the store has it (`stored`, `Err` when
    /// the store couldn't be read) and whether it was sent from this chat (`sent`), and ends
    /// the press.
    fn agent_draft_read(
        &mut self,
        act: Act,
        press: Press,
        written: &Written,
        stored: Result<Option<StoredDraft>, ()>,
        sent: bool,
        now: Timestamp,
    ) {
        let Ok(stored) = stored else {
            self.agent_act_ended(&act.id, Err(STORE_FAILED.to_owned()));
            return;
        };
        let gone = if sent { ALREADY_SENT } else { NOT_THERE };
        let ended = match (press, stored) {
            (Press::Approve, None) => Err(NO_DRAFT.to_owned()),
            (Press::Approve, Some(stored)) if stored.send_at.is_some() => {
                Err(BEING_SENT.to_owned())
            }
            (Press::Approve, Some(stored)) => self
                .compose_send_stored(&stored, &written.seal)
                .map(|()| Some(SENT.to_owned())),
            (Press::Discard, None) => Ok(Some(gone.to_owned())),
            (Press::Discard, Some(stored)) if stored.send_at.is_some() => {
                Ok(Some(ALREADY_SENT.to_owned()))
            }
            (Press::Discard, Some(stored)) => {
                if self.compose_unchanged(&stored, &written.seal) {
                    self.compose_discard_stored(&stored.id);
                    self.agent_draft_discarded(act, now);
                    return;
                }
                Ok(Some(KEPT.to_owned()))
            }
            // `Open draft` and `Edit`.
            (_, None) => Ok(Some(gone.to_owned())),
            (_, Some(stored)) => {
                if self.compose_open_stored(&stored) {
                    self.agent_close();
                    Ok(None)
                } else {
                    Ok(Some(NOT_OPENED.to_owned()))
                }
            }
        };
        self.agent_act_ended(&act.id, ended);
    }

    /// Writes down that the draft `act` wrote was discarded: the act is moved on, which takes
    /// the buttons off its card, and every proposal to send the draft that is still open is
    /// turned down. Then ends the press.
    fn agent_draft_discarded(&mut self, act: Act, now: Timestamp) {
        let (store, ui) = (self.account.loader().store, self.ui_sender());
        self.account.runtime().spawn(async move {
            let moved = store
                .move_act(&act.id, STANDING, ActState::Undone, Some(DISCARDED), now)
                .await;
            let mut written = moved.is_ok();
            if let Ok(acts) = store.chat_acts(&act.chat).await {
                for other in acts
                    .iter()
                    .filter(|other| act_draft::asks_to_send(other, &act.id))
                {
                    let declined = store
                        .move_act(
                            &other.id,
                            &[ActState::Proposed],
                            ActState::Declined,
                            Some(DRAFT_DISCARDED),
                            now,
                        )
                        .await;
                    written &= declined.is_ok();
                }
            } else {
                written = false;
            }
            if !written {
                log::warn!("agent: a discarded draft's acts couldn't be written to the store");
            }
            ui.send(move |mail| mail.agent_act_ended(&act.id, Ok(None)));
        });
    }
}
