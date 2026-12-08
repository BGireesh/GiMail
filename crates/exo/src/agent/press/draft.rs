//! Presses of the buttons on the cards of drafts the agent wrote and of proposals to send.
//!
//! [`Mail::agent_press_draft`] is called once a press has moved the act's state (`press/mod.rs`
//! says how) and ends, on every path, with [`Mail::agent_act_ended`]. A draft's card has
//! `Open draft` and `Discard draft`. A proposal's has `Send`, `Edit` and `Don't send`.
//!
//! Every press but `Don't send` first reads the draft as the store has it now and the chat's
//! other acts, off the frame, and goes by that and not by what the card showed:
//!
//! - `Send` sends only the draft the card showed. One that is gone, that was asked to be
//!   discarded, that failed to send before, or that differs from what the act recorded (its
//!   seal, [`crate::compose::seal`], and its signature) isn't sent, and the card says why. The
//!   send is the composer's: its checks, the hold for undo and the undo toast. The card says
//!   `Sending…` while the send is held, and the act is then watched ([`watch`]) until the
//!   store shows what became of it: `Sent` once the mail has gone, `Not sent: you took it
//!   back` when the user took it back from the toast, `Failed: …` when the mail server refused
//!   it.
//! - `Open draft` and `Edit` close the Agent view and open the draft in the composer, a reply
//!   in its thread and a new mail in the pane. `3` comes back to the chat.
//! - `Discard draft` discards only a draft that is still as the agent wrote it and that no
//!   proposal is sending. It first claims the draft's act in the store, in one write that only
//!   one press wins, and turns down every proposal to send the draft that is still open, which
//!   is also one write each, so that a `Send` pressed at the same moment either came first, and
//!   the draft is kept, or finds its proposal turned down. Only then is the draft discarded,
//!   as the composer discards one. A draft the user has changed is kept.
//!
//! Nothing of a draft is logged from here.

use std::time::Duration;

use exo_store::{Act, ActId, ActState, SendFailure, Store, StoredDraft};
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
/// What `Send` ends with when the draft's card was asked to discard it.
const WAS_DISCARDED: &str = "The draft was discarded.";
/// What `Send` ends with for a draft that the mail server refused before.
const FAILED_BEFORE: &str =
    "The draft failed to send before. Open it in its thread to send it again.";
/// What a proposal's card says while its send is held for undo.
const SENDING: &str = "Sending…";
/// What a proposal's card says once the mail has gone.
const SENT: &str = "Sent";
/// What a proposal's card says once the user took the send back.
const TOOK_BACK: &str = "Not sent: you took it back";
/// What a proposal's card says when what became of its send can't be told.
const UNFINISHED: &str = "May not have finished. Check Sent and Drafts.";
/// What a proposal's card says once the user said no.
const NOT_SENT: &str = "Not sent";
/// What a draft's card says when the draft was sent meanwhile.
const ALREADY_SENT: &str = "Already sent";
/// What a draft's card says when the draft is gone.
const NOT_THERE: &str = "No longer there";
/// What a draft's card says when the user changed the draft and it was asked to discard it.
const KEPT: &str = "You changed this draft, so it was kept.";
/// What a draft's card says when it was asked to discard a draft that is being sent.
const SENDING_KEPT: &str = "This draft is being sent, so it was kept.";
/// What a draft's card says once it was discarded.
const DISCARDED: &str = "Discarded";
/// What a proposal's card says when its draft was discarded.
const DRAFT_DISCARDED: &str = "The draft was discarded";
/// What a card says when a draft that is being sent or failed to send was asked to open.
const NOT_OPENED: &str = "The draft is being sent, so it can't be opened here.";

/// The states of a draft's act while the draft stands.
const STANDING: &[ActState] = &[ActState::Done, ActState::Doing];

/// How long a send is looked at again after, while it is watched.
const LOOK: Duration = Duration::from_millis(250);
/// How many looks are that close together: two minutes of them, which outlasts the hold for
/// undo. After that a send that is still held, as one made offline is, is looked at more
/// rarely.
const CLOSE_LOOKS: u32 = 480;
/// How long a send is looked at again after, once the close looks are over.
const RARE_LOOK: Duration = Duration::from_secs(5);
/// How many looks a send gets in all, about six hours of them. One still held after that
/// keeps saying `Sending…`.
const LOOKS: u32 = CLOSE_LOOKS + 4320;
/// How many looks a draft that was sent may show as not held before it is taken as never
/// having been held: five seconds, where the account holds it within the moment.
const UNHELD_LOOKS: u32 = 20;

/// What the chat's other acts say of the draft a press is about.
#[derive(Clone, Copy, Debug)]
struct Around {
    /// A proposal of this chat to send the draft ended with the mail gone.
    sent: bool,
    /// Another proposal of this chat to send the draft has the user's yes and no end yet.
    sending: bool,
    /// The draft's own act says it was discarded, or is being.
    discarded: bool,
}

impl Around {
    /// What `acts`, the acts of the chat of `act`, say of the draft `written` names. `act` is
    /// the act the press is on: the draft's own, or a proposal to send it.
    fn of(acts: &[Act], act: &Act, written: &Written) -> Self {
        let of_draft = |other: &&Act| sends(other, &written.draft);
        // The act that wrote the draft: this one, or the one a proposal names.
        let wrote = written.of.as_deref().unwrap_or(act.id.0.as_str());
        Self {
            sent: acts
                .iter()
                .filter(of_draft)
                .any(|other| other.state == ActState::Done),
            sending: acts
                .iter()
                .filter(of_draft)
                .any(|other| other.state == ActState::Approved && other.id != act.id),
            discarded: acts
                .iter()
                .any(|other| other.id.0 == wrote && other.state == ActState::Undone),
        }
    }
}

/// Whether `act` is a proposal to send the draft with the id `draft`, in whatever state.
fn sends(act: &Act, draft: &str) -> bool {
    matches!(
        act_draft::written(act),
        Some((Kind::Send, asked)) if asked.draft == draft
    )
}

/// How claiming a draft, to discard it, went ([`claim`]).
enum Claim {
    /// Another press claimed it first, or the act is gone. There is nothing to do.
    Lost,
    /// The draft is this press's to discard: its act says `Discarded` and no proposal can
    /// send it any more. With the draft as the store has it now, `None` when it is gone.
    Won(Option<Box<StoredDraft>>),
    /// A proposal is sending the draft, or the store couldn't be read, so the draft is kept
    /// and its act was given back. With what its card says.
    Kept(&'static str),
}

/// Claims the draft that `act` wrote, for the one press that discards it, before anything is
/// deleted.
///
/// The act is moved from standing to undone in one write, which only one of two presses wins.
/// Then every proposal to send the draft that is still open is turned down, each in one write
/// that a `Send` pressed at the same moment either beats or loses to. If one beat it, or a
/// proposal couldn't be turned down, the draft is being sent or may be: the act is given back
/// ([`give_back`]) and the draft is kept.
async fn claim(store: &Store, act: &Act, draft: &str, now: Timestamp) -> Claim {
    match store
        .move_act(&act.id, STANDING, ActState::Undone, Some(DISCARDED), now)
        .await
    {
        Ok(true) => {}
        Ok(false) => return Claim::Lost,
        Err(_) => return Claim::Kept(STORE_FAILED),
    }
    let Ok(acts) = store.chat_acts(&act.chat).await else {
        give_back(store, &act.id, STORE_FAILED, now).await;
        return Claim::Kept(STORE_FAILED);
    };
    for other in acts
        .iter()
        .filter(|other| act_draft::asks_to_send(other, &act.id))
    {
        // Whether it moved is read below, from the acts as they then are.
        let _ = store
            .move_act(
                &other.id,
                &[ActState::Proposed],
                ActState::Declined,
                Some(DRAFT_DISCARDED),
                now,
            )
            .await;
    }
    // Read again: no proposal may be left that can send the draft, or that is sending it.
    let open = |other: &Act| {
        sends(other, draft) && matches!(other.state, ActState::Proposed | ActState::Approved)
    };
    let safe = match store.chat_acts(&act.chat).await {
        Ok(acts) => !acts.iter().any(open),
        Err(_) => false,
    };
    if !safe {
        give_back(store, &act.id, SENDING_KEPT, now).await;
        return Claim::Kept(SENDING_KEPT);
    }
    match store.draft(draft).await {
        Ok(stored) => Claim::Won(stored.map(Box::new)),
        Err(_) => {
            give_back(store, &act.id, STORE_FAILED, now).await;
            Claim::Kept(STORE_FAILED)
        }
    }
}

/// Gives back a claim on the draft that the act `id` wrote ([`claim`]): the draft is kept, so
/// its act stands again, with `note` on its card and its buttons back.
async fn give_back(store: &Store, id: &ActId, note: &str, now: Timestamp) {
    let back = store
        .move_act(id, &[ActState::Undone], ActState::Done, Some(note), now)
        .await;
    if back.is_err() {
        log::warn!("agent: a kept draft's act couldn't be written to the store");
    }
}

/// What became of a send that a proposal's `Send` made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Became {
    /// The mail has gone: the draft is no longer in the store.
    Sent,
    /// The user took the send back: the draft is in the store again and isn't held.
    TakenBack,
    /// The mail server refused the mail.
    Failed(SendFailure),
    /// The draft was never seen held to be sent, so nothing can be said of the send.
    Unknown,
}

/// What became of the send of a draft, from the draft as the store has it now (`stored`), or
/// `None` while that can't be told yet. `held` is whether the draft has been seen held to be
/// sent, which this keeps up to date, and `look` is how many times it has been looked at.
///
/// The store drops a draft's row once the mail server has sent it, takes the hold off one the
/// user takes back, and writes on one the mail server refused why.
fn became(stored: Option<&StoredDraft>, held: &mut bool, look: u32) -> Option<Became> {
    let Some(stored) = stored else {
        return Some(Became::Sent);
    };
    if let Some(why) = stored.failure {
        return Some(Became::Failed(why));
    }
    if stored.send_at.is_some() {
        *held = true;
        return None;
    }
    if *held {
        return Some(Became::TakenBack);
    }
    // Not held yet: the account takes a moment to hold it.
    (look >= UNHELD_LOOKS).then_some(Became::Unknown)
}

/// The state and the note of a proposal whose send became `became`, on an Outlook account
/// when `outlook`.
fn outcome(became: Became, outlook: bool) -> (ActState, String) {
    match became {
        Became::Sent => (ActState::Done, SENT.to_owned()),
        Became::TakenBack => (ActState::Undone, TOOK_BACK.to_owned()),
        Became::Failed(why) => {
            // Email's own words for why, as a failed draft's header says them.
            let title = crate::format::failure::information(why, outlook).title;
            let why = title
                .strip_prefix("Send failed: ")
                .unwrap_or("the mail couldn't be sent");
            (ActState::Failed, format!("Failed: {why}"))
        }
        Became::Unknown => (ActState::Approved, UNFINISHED.to_owned()),
    }
}

/// Watches the send of the draft `draft` that the proposal `id` made, until the store shows
/// what became of it, and writes that on the act: its state and its note. `Ok(true)` when the
/// act was written, `Ok(false)` when there was nothing to write: the send is still held after
/// every look, or the act has moved on or is gone.
///
/// Only an act that still has the user's yes and no end is written, so this never writes over
/// what something else made of the act.
async fn watch(
    store: &Store,
    id: &ActId,
    draft: &str,
    outlook: bool,
    now: Timestamp,
) -> exo_store::Result<bool> {
    let mut held = false;
    for look in 0..LOOKS {
        let wait = if look < CLOSE_LOOKS { LOOK } else { RARE_LOOK };
        tokio::time::sleep(wait).await;
        // A read that fails is tried again at the next look.
        let Ok(stored) = store.draft(draft).await else {
            continue;
        };
        if let Some(became) = became(stored.as_ref(), &mut held, look) {
            let (state, note) = outcome(became, outlook);
            return store
                .move_act(id, &[ActState::Approved], state, Some(note.as_str()), now)
                .await;
        }
    }
    Ok(false)
}

impl Mail {
    /// Watches again the sends among `acts` that say `Sending…` and that nothing is watching:
    /// those an Email that has since quit started. Each ends as any send does, with what
    /// became of its draft, or with that it may not have finished.
    pub(super) fn agent_resume_sends(&mut self, acts: &[Act]) {
        for act in acts {
            let sending = act.state == ActState::Approved && act.note.as_deref() == Some(SENDING);
            if !sending || self.agent.acts.watched.contains(&act.id) {
                continue;
            }
            let Some((Kind::Send, written)) = act_draft::written(act) else {
                continue;
            };
            self.agent.acts.watched.insert(act.id.clone());
            let (store, ui) = (self.account.loader().store, self.ui_sender());
            let outlook = self.account.is_outlook();
            let now = self.clock.now().timestamp();
            let id = act.id.clone();
            self.account.runtime().spawn(async move {
                match watch(&store, &id, &written.draft, outlook, now).await {
                    Ok(true) => ui.send(|mail| {
                        mail.agent.acts.changed();
                        mail.agent.stamp += 1;
                    }),
                    Ok(false) => {}
                    Err(_) => {
                        log::warn!("agent: how a send ended couldn't be written to the store");
                    }
                }
            });
        }
    }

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

    /// Reads the draft `written` names as the store has it now, off the frame, and what the
    /// chat's other acts say of it ([`Around`]), then carries `press` out.
    fn agent_read_draft(&mut self, act: Act, press: Press, written: Written, now: Timestamp) {
        let (store, ui) = (self.account.loader().store, self.ui_sender());
        self.account.runtime().spawn(async move {
            let stored = store.draft(&written.draft).await.map_err(drop);
            let around = store
                .chat_acts(&act.chat)
                .await
                .map(|acts| Around::of(&acts, &act, &written))
                .map_err(drop);
            let read = stored.and_then(|stored| around.map(|around| (stored, around)));
            ui.send(move |mail| mail.agent_draft_read(act, press, &written, read, now));
        });
    }

    /// Carries out `press` on `act` given the draft as the store has it and what the chat's
    /// other acts say of it (`read`, `Err` when the store couldn't be read), and ends the
    /// press, at once or once what it started has.
    fn agent_draft_read(
        &mut self,
        act: Act,
        press: Press,
        written: &Written,
        read: Result<(Option<StoredDraft>, Around), ()>,
        now: Timestamp,
    ) {
        let Ok((stored, around)) = read else {
            self.agent_act_ended(&act.id, Err(STORE_FAILED.to_owned()));
            return;
        };
        let gone = if around.sent { ALREADY_SENT } else { NOT_THERE };
        let ended = match (press, stored) {
            (Press::Approve, _) if around.discarded => Err(WAS_DISCARDED.to_owned()),
            (Press::Approve, None) => Err(NO_DRAFT.to_owned()),
            (Press::Approve, Some(stored)) if stored.send_at.is_some() || around.sending => {
                Err(BEING_SENT.to_owned())
            }
            (Press::Approve, Some(stored)) if stored.failure.is_some() => {
                Err(FAILED_BEFORE.to_owned())
            }
            (Press::Approve, Some(stored)) => {
                let sent =
                    self.compose_send_stored(&stored, &written.seal, written.signature.as_deref());
                match sent {
                    Ok(()) => {
                        self.agent_send_started(act, stored.id, now);
                        return;
                    }
                    Err(why) => Err(why),
                }
            }
            (Press::Discard, None) => Ok(Some(gone.to_owned())),
            (Press::Discard, Some(stored)) if stored.send_at.is_some() || around.sending => {
                Ok(Some(SENDING_KEPT.to_owned()))
            }
            (Press::Discard, Some(stored)) => {
                if self.compose_unchanged(&stored, &written.seal) {
                    self.agent_claim_draft(act, written.clone(), now);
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

    /// Takes in that the proposal `act` has started the send of the draft `draft`, which is
    /// now held for undo: writes `Sending…` on the act and ends the press, then watches the
    /// send ([`watch`]) and has the chat's acts read again once the act says what became of
    /// it.
    ///
    /// The note is written here and not by the press's end, so that this one task is all that
    /// writes on the act from now on, in order.
    fn agent_send_started(&mut self, act: Act, draft: String, now: Timestamp) {
        let (store, ui) = (self.account.loader().store, self.ui_sender());
        let outlook = self.account.is_outlook();
        self.agent.acts.watched.insert(act.id.clone());
        self.account.runtime().spawn(async move {
            let held = [ActState::Approved];
            let noted = store
                .move_act(&act.id, &held, ActState::Approved, Some(SENDING), now)
                .await;
            if noted.is_err() {
                log::warn!("agent: a send that started couldn't be written to the store");
            }
            let id = act.id.clone();
            ui.send(move |mail| mail.agent_act_ended(&id, Ok(None)));
            match watch(&store, &act.id, &draft, outlook, now).await {
                Ok(true) => ui.send(|mail| {
                    mail.agent.acts.changed();
                    mail.agent.stamp += 1;
                }),
                Ok(false) => {}
                Err(_) => log::warn!("agent: how a send ended couldn't be written to the store"),
            }
        });
    }

    /// Claims the draft that `act` wrote ([`claim`]), off the frame, and then discards it.
    fn agent_claim_draft(&mut self, act: Act, written: Written, now: Timestamp) {
        let (store, ui) = (self.account.loader().store, self.ui_sender());
        self.account.runtime().spawn(async move {
            let claimed = claim(&store, &act, &written.draft, now).await;
            ui.send(move |mail| mail.agent_draft_claimed(act, &written, claimed, now));
        });
    }

    /// Discards the draft that `act` wrote, now that the press has claimed it (`claimed`), and
    /// ends the press. The draft is looked at once more, as the store has it since the claim
    /// and as compose has it open: one that is held to be sent, or that the user has changed
    /// in the meantime, is kept and its act given back.
    fn agent_draft_claimed(&mut self, act: Act, written: &Written, claimed: Claim, now: Timestamp) {
        let stored = match claimed {
            // The other press says how it went. A draft that is gone is discarded already.
            Claim::Lost | Claim::Won(None) => {
                self.agent_act_ended(&act.id, Ok(None));
                return;
            }
            Claim::Kept(why) => {
                self.agent_act_ended(&act.id, Ok(Some(why.to_owned())));
                return;
            }
            Claim::Won(Some(stored)) => stored,
        };
        let kept = if stored.send_at.is_some() {
            Some(SENDING_KEPT)
        } else if self.compose_unchanged(&stored, &written.seal) {
            None
        } else {
            Some(KEPT)
        };
        let Some(why) = kept else {
            self.compose_discard_stored(&stored.id);
            self.agent_act_ended(&act.id, Ok(None));
            return;
        };
        let (store, ui) = (self.account.loader().store, self.ui_sender());
        self.account.runtime().spawn(async move {
            give_back(&store, &act.id, why, now).await;
            ui.send(move |mail| mail.agent_act_ended(&act.id, Ok(None)));
        });
    }
}

#[cfg(test)]
mod tests {
    use exo_store::{DraftAction, DraftRecord};

    use super::*;

    /// The agent's reply to Lena Ortiz as the store has it, held to be sent at `send_at` and
    /// refused by the mail server for `failure`.
    fn stored(send_at: Option<&str>, failure: Option<SendFailure>) -> StoredDraft {
        StoredDraft {
            id: "5f2c9a1be07d4c38".to_owned(),
            thread: Some(exo_store::ThreadId::new("18c3b07d5e1a9c42")),
            draft_id: Some("r-7731904412".to_owned()),
            message_id: Some("18c3b07d5e1a9c77".to_owned()),
            record: DraftRecord {
                action: DraftAction::Reply,
                from: None,
                to: vec![exo_store::Address {
                    name: None,
                    email: "lena@ortizproperty.com".to_owned(),
                }],
                cc: Vec::new(),
                bcc: Vec::new(),
                subject: "Re: lease renewal".to_owned(),
                body: "<div>Friday works for me.</div>".to_owned(),
                quoted_content: None,
                quoted_inlined: false,
                in_reply_to: Some("18c3b07d5e1a9c43".to_owned()),
                in_reply_to_rfc822: Some("lease-2@ortizproperty.com".to_owned()),
                references: Vec::new(),
                rfc822_id: "m4k2c9.1a@brightmoor.co".to_owned(),
                fingerprint: String::new(),
                attachments: Vec::new(),
                send_later: None,
                reminder: None,
            },
            raw: String::new(),
            send_at: send_at.map(|at| at.parse().expect("a time")),
            synced: true,
            complete: true,
            failure,
        }
    }

    #[test]
    fn a_send_is_sent_once_the_draft_is_gone_and_taken_back_when_it_is_a_draft_again() {
        let held_draft = stored(Some("2026-12-08T15:00:20Z"), None);
        let unheld = stored(None, None);

        // Held for undo, then gone: the mail server has it.
        let mut held = false;
        assert_eq!(became(Some(&unheld), &mut held, 0), None, "not held yet");
        assert_eq!(became(Some(&held_draft), &mut held, 1), None);
        assert!(held);
        assert_eq!(became(Some(&held_draft), &mut held, 80), None, "still held");
        assert_eq!(became(None, &mut held, 81), Some(Became::Sent));

        // Held, then a draft again with no hold: the user took it back.
        let mut held = false;
        assert_eq!(became(Some(&held_draft), &mut held, 0), None);
        assert_eq!(became(Some(&unheld), &mut held, 1), Some(Became::TakenBack));

        // Refused by the mail server after the hold.
        let refused = stored(None, Some(SendFailure::TooLarge));
        let mut held = true;
        assert_eq!(
            became(Some(&refused), &mut held, 90),
            Some(Became::Failed(SendFailure::TooLarge))
        );

        // Never seen held: nothing is said of it until the account has had its time, and
        // then not that it was sent or taken back.
        let mut held = false;
        assert_eq!(became(Some(&unheld), &mut held, UNHELD_LOOKS - 1), None);
        assert_eq!(
            became(Some(&unheld), &mut held, UNHELD_LOOKS),
            Some(Became::Unknown)
        );
    }

    #[test]
    fn what_became_of_a_send_is_the_act_s_state_and_note() {
        assert_eq!(
            outcome(Became::Sent, false),
            (ActState::Done, "Sent".to_owned())
        );
        assert_eq!(
            outcome(Became::TakenBack, false),
            (ActState::Undone, "Not sent: you took it back".to_owned())
        );
        assert_eq!(
            outcome(Became::Failed(SendFailure::TooLarge), false),
            (ActState::Failed, "Failed: too large".to_owned())
        );
        // What can't be told leaves the act where the user's yes put it, and says so.
        assert_eq!(
            outcome(Became::Unknown, false),
            (
                ActState::Approved,
                "May not have finished. Check Sent and Drafts.".to_owned()
            )
        );
        // Every reason has words of its own after `Failed: `.
        for why in [
            SendFailure::LoggedOut,
            SendFailure::QuotaExceeded,
            SendFailure::TooLarge,
            SendFailure::InvalidRecipients,
            SendFailure::RateLimited,
            SendFailure::Temporary,
            SendFailure::Other,
        ] {
            for outlook in [false, true] {
                let (state, note) = outcome(Became::Failed(why), outlook);
                assert_eq!(state, ActState::Failed);
                let said = note.strip_prefix("Failed: ").expect("how it starts");
                assert!(!said.trim().is_empty(), "{why:?}");
            }
        }
    }
}
