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
//!   store shows what became of it ([`Became`]): `Sent` only once the sent mail is in the
//!   store, `Not sent: you took it back` when the user took it back from the toast, `Not
//!   sent: the draft was discarded` when it was discarded meanwhile, `Failed: …` when the
//!   mail server refused it, and plain `Not sent` when the hold is off and nothing says why.
//!   A draft that is merely gone was not thereby sent: a discarded draft is gone too. A send
//!   of which nothing can be told ends as failed, saying that it may not have finished, so
//!   that the draft can be proposed, sent or discarded again.
//! - `Open draft` and `Edit` close the Agent view and open the draft in the composer, a reply
//!   in its thread and a new mail in the pane. `3` comes back to the chat.
//! - `Discard draft` discards only a draft that is still as the agent wrote it and that no
//!   proposal is sending. It first claims the draft's act in the store, in one write that only
//!   one press wins, and turns down every proposal to send the draft that is still open, which
//!   is also one write each, so that a `Send` pressed at the same moment either came first, and
//!   the draft is kept, or finds its proposal turned down. Only then is the draft discarded,
//!   as the composer discards one. A draft the user has changed is kept, and so is one
//!   whose act an earlier Email recorded with a seal that can't be compared.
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
/// What a proposal's card says when its draft was discarded while it was held to be sent.
const SEND_DISCARDED: &str = "Not sent: the draft was discarded";
/// What a proposal's card says when what became of its send can't be told.
const UNFINISHED: &str = "May not have finished. Check Sent and Drafts.";
/// What a proposal's card says once the user said no, and when its send's hold is off and
/// nothing says why.
const NOT_SENT: &str = "Not sent";
/// What a draft's card says when the draft was sent meanwhile.
const ALREADY_SENT: &str = "Already sent";
/// What a draft's card says when the draft is gone.
const NOT_THERE: &str = "No longer there";
/// What a draft's card says when the user changed the draft and it was asked to discard it.
const KEPT: &str = "You changed this draft, so it was kept.";
/// What a draft's card says when it was asked to discard a draft whose act an earlier Email
/// recorded: its seal can't be compared, so nothing says whether the user changed the draft.
const NOT_THE_ONE: &str = "This draft isn't the one that was proposed. Ask again.";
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
/// How many looks a draft may be gone for with no sent mail in the store before nothing is
/// said of its send: a minute of close looks. The sent mail is fetched a moment after the
/// draft's row goes.
const GONE_LOOKS: u32 = 240;

/// What the chat's other acts say of the draft a press is about.
#[derive(Clone, Copy, Debug)]
struct Around {
    /// A proposal of this chat to send the draft ended with the mail gone.
    sent: bool,
    /// Another proposal of this chat to send the draft has the user's yes and no end yet
    /// ([`in_flight`]).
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
                .any(|other| in_flight(other) && other.id != act.id),
            discarded: acts
                .iter()
                .any(|other| other.id.0 == wrote && other.state == ActState::Undone),
        }
    }
}

/// Whether the proposal `act` has the user's yes and no end yet, so that it is sending its
/// draft or about to. One that an earlier Email left approved, saying only that it may not
/// have finished, has ended: it holds nothing, and its draft is free.
fn in_flight(act: &Act) -> bool {
    act.state == ActState::Approved && act.note.as_deref() != Some(UNFINISHED)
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
        sends(other, draft) && (other.state == ActState::Proposed || in_flight(other))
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

/// What one look at the store shows of a draft whose send is watched. It holds nothing of the
/// draft's text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Look {
    /// The draft is in the store.
    Draft {
        /// It is held to be sent.
        held: bool,
        /// Why the mail server refused it, when it did.
        failure: Option<SendFailure>,
        /// The store would have written a refusal on it: the mail server has a copy of it, or
        /// a save of it is still to go there. Only a draft whose one save the mail server
        /// refused has a refused send leave no trace but the hold being off.
        marked: bool,
    },
    /// The draft is gone and its sent mail is in the store.
    Sent,
    /// The draft was discarded.
    Discarded,
    /// The draft is gone, and the store doesn't show why.
    Gone,
}

impl Look {
    /// What `stored`, a draft that is in the store, shows.
    fn of(stored: &StoredDraft) -> Self {
        Self::Draft {
            held: stored.send_at.is_some(),
            failure: stored.failure,
            marked: stored.message_id.is_some() || !stored.synced,
        }
    }
}

/// Looks at the draft `draft` as the store has it now. `rfc822` is the `Message-ID` it goes
/// out with, which is kept up to date while the draft is there and is how its sent mail is
/// known once it is gone.
async fn look_at(store: &Store, draft: &str, rfc822: &mut String) -> exo_store::Result<Look> {
    if let Some(stored) = store.draft(draft).await? {
        rfc822.clone_from(&stored.record.rfc822_id);
        return Ok(Look::of(&stored));
    }
    Ok(match store.draft_went(draft, rfc822).await? {
        Some(true) => Look::Sent,
        Some(false) => Look::Discarded,
        None => Look::Gone,
    })
}

/// What a send has shown so far, over the looks at it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Seen {
    /// The draft has been seen held to be sent.
    held: bool,
    /// How many looks in a row found the draft gone with nothing to say why.
    gone: u32,
}

/// What became of a send that a proposal's `Send` made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Became {
    /// The mail has gone: its sent copy is in the store.
    Sent,
    /// The draft was discarded before it was sent.
    Discarded,
    /// The user took the send back: the draft is in the store again, isn't held, and a
    /// refusal by the mail server would have been written on it.
    TakenBack,
    /// The hold is off, the mail didn't go, and nothing says why.
    NotSent,
    /// The mail server refused the mail.
    Failed(SendFailure),
    /// Nothing can be said of the send: the draft was never seen held, or it is gone and no
    /// sent mail has shown up.
    Unknown,
}

/// What became of the send of a draft, from what a look at the store shows now (`look`), or
/// `None` while that can't be told yet. `seen` is what the looks before showed, which this
/// keeps up to date, and `looked` is how many times the draft has been looked at.
///
/// The store drops a draft's row once the mail server has sent it, and fetches the sent mail
/// a moment later. It also drops the row of a draft that was discarded, once the mail server
/// has deleted its copy. So a row that is gone says nothing by itself: the mail went only
/// when its sent copy is there. The store takes the hold off a draft the user takes back,
/// and off one the mail server refused, on which it writes why whenever it has a copy to show
/// (`marked` of [`Look::Draft`]).
fn became(look: Look, seen: &mut Seen, looked: u32) -> Option<Became> {
    match look {
        Look::Sent => Some(Became::Sent),
        Look::Discarded => Some(Became::Discarded),
        Look::Gone => {
            seen.gone += 1;
            (seen.gone >= GONE_LOOKS).then_some(Became::Unknown)
        }
        Look::Draft {
            failure: Some(why), ..
        } => Some(Became::Failed(why)),
        Look::Draft { held: true, .. } => {
            seen.held = true;
            seen.gone = 0;
            None
        }
        Look::Draft { marked, .. } if seen.held => Some(if marked {
            Became::TakenBack
        } else {
            Became::NotSent
        }),
        // Not held yet: the account takes a moment to hold it.
        Look::Draft { .. } => (looked >= UNHELD_LOOKS).then_some(Became::Unknown),
    }
}

/// The state and the note of a proposal whose send became `became`, on an Outlook account
/// when `outlook`.
///
/// A send of which nothing can be told ends as failed, with a note that says it may not have
/// finished: an act left approved would count as sending for good, and its draft could then
/// never be proposed, sent or discarded again.
fn outcome(became: Became, outlook: bool) -> (ActState, String) {
    match became {
        Became::Sent => (ActState::Done, SENT.to_owned()),
        Became::Discarded => (ActState::Undone, SEND_DISCARDED.to_owned()),
        Became::TakenBack => (ActState::Undone, TOOK_BACK.to_owned()),
        Became::NotSent => (ActState::Undone, NOT_SENT.to_owned()),
        Became::Failed(why) => {
            // Email's own words for why, as a failed draft's header says them.
            let title = crate::format::failure::information(why, outlook).title;
            let why = title
                .strip_prefix("Send failed: ")
                .unwrap_or("the mail couldn't be sent");
            (ActState::Failed, format!("Failed: {why}"))
        }
        Became::Unknown => (ActState::Failed, UNFINISHED.to_owned()),
    }
}

/// Watches the send of the draft `draft` that the proposal `id` made, until the store shows
/// what became of it, and writes that on the act: its state and its note. `rfc822` is the
/// `Message-ID` the draft goes out with, when the act knows it. `Ok(true)` when the act was
/// written, `Ok(false)` when there was nothing to write: the send is still held after every
/// look, or the act has moved on or is gone.
///
/// Only an act that still has the user's yes and no end is written, so this never writes over
/// what something else made of the act.
async fn watch(
    store: &Store,
    id: &ActId,
    draft: &str,
    rfc822: Option<String>,
    outlook: bool,
    now: Timestamp,
) -> exo_store::Result<bool> {
    let mut seen = Seen::default();
    let mut rfc822 = rfc822.unwrap_or_default();
    for looked in 0..LOOKS {
        let wait = if looked < CLOSE_LOOKS {
            LOOK
        } else {
            RARE_LOOK
        };
        tokio::time::sleep(wait).await;
        // A read that fails is tried again at the next look.
        let Ok(look) = look_at(store, draft, &mut rfc822).await else {
            continue;
        };
        if let Some(became) = became(look, &mut seen, looked) {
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
    /// became of its draft, or with that it may not have finished. A proposal that has the
    /// user's yes, no note and no press under way here is one Email quit on before the send
    /// was noted, and is watched too, so that it ends and gives its draft back.
    pub(super) fn agent_resume_sends(&mut self, acts: &[Act]) {
        for act in acts {
            let sending = act.state == ActState::Approved
                && match act.note.as_deref() {
                    Some(note) => note == SENDING,
                    None => !self.agent.acts.pressing(&act.id),
                };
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
                let (draft, rfc822) = (written.draft, written.rfc822);
                match watch(&store, &id, &draft, rfc822, outlook, now).await {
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
                        self.agent_send_started(act, stored.id, stored.record.rfc822_id, now);
                        return;
                    }
                    Err(why) => Err(why),
                }
            }
            (Press::Discard, None) => Ok(Some(gone.to_owned())),
            (Press::Discard, Some(stored)) if stored.send_at.is_some() || around.sending => {
                Ok(Some(SENDING_KEPT.to_owned()))
            }
            // Nothing says whether the user changed it, so it is kept and nobody is blamed.
            (Press::Discard, Some(_)) if !Mail::compose_comparable(&written.seal) => {
                Ok(Some(NOT_THE_ONE.to_owned()))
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
    /// now held for undo and goes out with the `Message-ID` `rfc822`: writes `Sending…` on the
    /// act and ends the press, then watches the send ([`watch`]) and has the chat's acts read
    /// again once the act says what became of it.
    ///
    /// The note is written here and not by the press's end, so that this one task is all that
    /// writes on the act from now on, in order.
    fn agent_send_started(&mut self, act: Act, draft: String, rfc822: String, now: Timestamp) {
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
            match watch(&store, &act.id, &draft, Some(rfc822), outlook, now).await {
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
    use exo_store::{
        ChatId, ChatRole, ChatState, Draft, DraftAction, DraftRecord, NewAct, NewChatMessage,
        Remote,
    };
    use serde_json::json;

    use super::*;

    /// The id of the agent's reply to Lena Ortiz in the store.
    const DRAFT: &str = "5f2c9a1be07d4c38";
    /// The `Message-ID` that reply goes out with.
    const RFC822: &str = "m4k2c9.1a@brightmoor.co";

    /// The agent's reply to Lena Ortiz as compose wrote it.
    fn record() -> DraftRecord {
        DraftRecord {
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
            rfc822_id: RFC822.to_owned(),
            fingerprint: String::new(),
            attachments: Vec::new(),
            send_later: None,
            reminder: None,
        }
    }

    /// That reply as the store has it, on the mail server's drafts too, held to be sent at
    /// `send_at` and refused by the mail server for `failure`.
    fn stored(send_at: Option<&str>, failure: Option<SendFailure>) -> StoredDraft {
        StoredDraft {
            id: DRAFT.to_owned(),
            thread: Some(exo_store::ThreadId::new("18c3b07d5e1a9c42")),
            draft_id: Some("r-7731904412".to_owned()),
            message_id: Some("18c3b07d5e1a9c77".to_owned()),
            record: record(),
            raw: String::new(),
            send_at: send_at.map(|at| at.parse().expect("a time")),
            synced: true,
            complete: true,
            failure,
        }
    }

    /// What a look shows of a draft that is there with no failure: held or not, and with a
    /// copy the store would write a refusal on or not.
    fn draft(held: bool, marked: bool) -> Look {
        Look::Draft {
            held,
            failure: None,
            marked,
        }
    }

    #[test]
    fn a_look_at_a_stored_draft_shows_its_hold_its_failure_and_whether_a_refusal_would_show() {
        // On the mail server's drafts, held for undo.
        assert_eq!(
            Look::of(&stored(Some("2026-12-08T15:00:20Z"), None)),
            draft(true, true)
        );
        assert_eq!(Look::of(&stored(None, None)), draft(false, true));
        assert_eq!(
            Look::of(&stored(None, Some(SendFailure::TooLarge))),
            Look::Draft {
                held: false,
                failure: Some(SendFailure::TooLarge),
                marked: true,
            }
        );
        // Not on the mail server yet, with a save still to go there: a refusal would show.
        let mut unsaved = stored(None, None);
        (unsaved.draft_id, unsaved.message_id, unsaved.synced) = (None, None, false);
        assert_eq!(Look::of(&unsaved), draft(false, true));
        // The mail server refused its one save: a refused send leaves it a plain draft.
        let mut refused = stored(None, None);
        (refused.draft_id, refused.message_id, refused.synced) = (None, None, true);
        assert_eq!(Look::of(&refused), draft(false, false));
    }

    #[test]
    fn a_send_is_sent_only_when_the_sent_mail_is_there_and_not_because_the_draft_is_gone() {
        // Held for undo, then gone: nothing says it went until its sent copy is stored.
        let mut seen = Seen::default();
        assert_eq!(
            became(draft(false, true), &mut seen, 0),
            None,
            "not held yet"
        );
        assert_eq!(became(draft(true, true), &mut seen, 1), None);
        assert!(seen.held);
        assert_eq!(became(draft(true, true), &mut seen, 80), None, "still held");
        assert_eq!(
            became(Look::Gone, &mut seen, 81),
            None,
            "a draft that is gone isn't thereby sent"
        );
        assert_eq!(became(Look::Sent, &mut seen, 82), Some(Became::Sent));

        // Held, then discarded: the store reads a discarded draft as gone too.
        let mut seen = Seen::default();
        assert_eq!(became(draft(true, true), &mut seen, 0), None);
        assert_eq!(
            became(Look::Discarded, &mut seen, 1),
            Some(Became::Discarded)
        );

        // Gone, and no sent mail ever shows up: nothing is said of it, and never `Sent`.
        let mut seen = Seen::default();
        assert_eq!(became(draft(true, true), &mut seen, 0), None);
        for looked in 1..GONE_LOOKS {
            assert_eq!(became(Look::Gone, &mut seen, looked), None, "{looked}");
        }
        assert_eq!(
            became(Look::Gone, &mut seen, GONE_LOOKS),
            Some(Became::Unknown)
        );
        // A draft seen again in between starts the count of gone looks anew.
        let mut seen = Seen::default();
        for looked in 0..GONE_LOOKS - 1 {
            assert_eq!(became(Look::Gone, &mut seen, looked), None);
        }
        assert_eq!(became(draft(true, true), &mut seen, GONE_LOOKS), None);
        assert_eq!(became(Look::Gone, &mut seen, GONE_LOOKS + 1), None);
    }

    #[test]
    fn a_hold_that_is_off_is_the_user_s_doing_only_when_a_refusal_would_have_shown() {
        // Held, then a draft again with no hold, where a refusal would be written on it: the
        // user took it back.
        let mut seen = Seen::default();
        assert_eq!(became(draft(true, true), &mut seen, 0), None);
        assert_eq!(
            became(draft(false, true), &mut seen, 1),
            Some(Became::TakenBack)
        );

        // The same on a draft whose one save the mail server refused: the store clears the
        // hold and writes no failure when it refuses the send too, so nobody is said to have
        // taken it back.
        let mut seen = Seen::default();
        assert_eq!(became(draft(true, false), &mut seen, 0), None);
        assert_eq!(
            became(draft(false, false), &mut seen, 1),
            Some(Became::NotSent)
        );

        // Refused by the mail server after the hold, with a copy to show it on.
        let refused = Look::of(&stored(None, Some(SendFailure::TooLarge)));
        let mut seen = Seen {
            held: true,
            gone: 0,
        };
        assert_eq!(
            became(refused, &mut seen, 90),
            Some(Became::Failed(SendFailure::TooLarge))
        );

        // Never seen held: nothing is said of it until the account has had its time, and
        // then not that it was sent or taken back.
        let mut seen = Seen::default();
        assert_eq!(
            became(draft(false, true), &mut seen, UNHELD_LOOKS - 1),
            None
        );
        assert_eq!(
            became(draft(false, true), &mut seen, UNHELD_LOOKS),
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
            outcome(Became::Discarded, false),
            (
                ActState::Undone,
                "Not sent: the draft was discarded".to_owned()
            )
        );
        assert_eq!(
            outcome(Became::NotSent, false),
            (ActState::Undone, "Not sent".to_owned())
        );
        assert_eq!(
            outcome(Became::Failed(SendFailure::TooLarge), false),
            (ActState::Failed, "Failed: too large".to_owned())
        );
        // What can't be told ends the act, so that it holds its draft no longer, and says so.
        assert_eq!(
            outcome(Became::Unknown, false),
            (
                ActState::Failed,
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
        // No end leaves the act approved, which would hold its draft for good.
        for became in [
            Became::Sent,
            Became::Discarded,
            Became::TakenBack,
            Became::NotSent,
            Became::Failed(SendFailure::Other),
            Became::Unknown,
        ] {
            assert_ne!(outcome(became, false).0, ActState::Approved, "{became:?}");
        }
    }

    /// A store of Maya's account in a folder of its own named after `name`, which never
    /// reaches a mail server, and the folder.
    async fn store(name: &str) -> (Store, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "exo-agent-press-draft-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let store = Store::open(
            &dir,
            "maya@brightmoor.co",
            Remote::gmail(
                gmail::Endpoints::google(),
                gmail::StaticToken("unused".into()),
            ),
        )
        .await
        .expect("the store opens");
        (store, dir)
    }

    /// The time the tests' chat is made at.
    fn noon() -> Timestamp {
        "2026-12-08T15:00:00Z".parse().expect("a time")
    }

    /// A chat that asks for the reply to Lena, with the answer its acts hang on. Returns the
    /// chat's id and the answer's.
    async fn chat(store: &Store) -> (ChatId, String) {
        let chat = store
            .create_chat("reply to Lena that Friday works", noon())
            .await
            .expect("the chat is written")
            .id;
        let answer = NewChatMessage {
            role: ChatRole::Assistant,
            text: String::new(),
            context: Vec::new(),
            state: ChatState::Running,
        };
        let answer = store
            .add_chat_message(&chat, answer, noon())
            .await
            .expect("the answer is written")
            .expect("the chat is there");
        (chat, answer.id)
    }

    /// Records an act of `kind` about the reply to Lena in the chat `at`, in `state` and with
    /// `note`, as the draft tools record one. `of` is the act that wrote the draft, for a
    /// proposal to send it.
    async fn act(
        store: &Store,
        at: &(ChatId, String),
        kind: &str,
        of: Option<&ActId>,
        state: ActState,
        note: Option<&str>,
    ) -> Act {
        let payload = json!({
            "draft": DRAFT,
            "thread": "18c3b07d5e1a9c42",
            "of": of.map(|of| of.0.clone()),
            "from": "maya@brightmoor.co",
            "to": ["lena@ortizproperty.com"],
            "cc": [],
            "bcc": [],
            "new": [],
            "subject": "Re: lease renewal",
            "body": "Friday works for me.",
            "signature": null,
            "quotes": null,
            "attachments": 0,
            "seal": crate::compose::seal(&record()),
            "rfc822": RFC822,
        });
        // Recorded as the tools record one, then moved to where the test wants it.
        let first = if kind == "send" {
            ActState::Proposed
        } else {
            ActState::Doing
        };
        let new = NewAct {
            chat: at.0.clone(),
            message: at.1.clone(),
            kind: kind.to_owned(),
            state: first,
            payload,
        };
        let recorded = store
            .add_act(new, noon())
            .await
            .expect("the act is written")
            .expect("the chat is there");
        if state != first || note.is_some() {
            let moved = store
                .move_act(&recorded.id, &[first], state, note, noon())
                .await
                .expect("the act is moved");
            assert!(moved);
        }
        store
            .act(&recorded.id)
            .await
            .expect("the act is read")
            .expect("the act is there")
    }

    /// Saves the reply to Lena in `store`, as `create_draft` does.
    async fn save(store: &Store) {
        store
            .save_draft(Draft {
                id: DRAFT.to_owned(),
                thread: None,
                adopted: None,
                record: record(),
                raw: format!(
                    "Message-ID: <{RFC822}>\r\nSubject: Re: lease renewal\r\n\r\nFriday works for me."
                ),
                complete: true,
                sending: false,
            })
            .await
            .expect("the draft is saved");
    }

    /// The state and the note of the act `id` as the store has it.
    async fn stands(store: &Store, id: &ActId) -> (ActState, Option<String>) {
        let act = store
            .act(id)
            .await
            .expect("the act is read")
            .expect("the act is there");
        (act.state, act.note)
    }

    #[tokio::test]
    async fn a_send_whose_draft_is_discarded_is_not_said_to_be_sent() {
        let (store, dir) = store("discarded").await;
        let at = chat(&store).await;
        save(&store).await;
        let wrote = act(&store, &at, "draft", None, ActState::Done, None).await;
        let send = act(
            &store,
            &at,
            "send",
            Some(&wrote.id),
            ActState::Approved,
            Some(SENDING),
        )
        .await;
        // Held for undo, as `Send` leaves it, and then discarded before the hold is over.
        let hold = Timestamp::now() + jiff::SignedDuration::from_secs(600);
        store.send_draft(DRAFT, hold).await.expect("held");
        let watching = {
            let (store, id) = (store.clone(), send.id.clone());
            tokio::spawn(async move {
                watch(&store, &id, DRAFT, Some(RFC822.to_owned()), false, noon()).await
            })
        };
        tokio::time::sleep(LOOK * 2).await;
        store.discard_draft(DRAFT).await.expect("discarded");
        assert_eq!(
            store.draft(DRAFT).await.expect("the draft is read"),
            None,
            "the store reads it as gone, as it does a draft that was sent"
        );

        let written = watching.await.expect("the watch ends").expect("it writes");
        assert!(written);
        assert_eq!(
            stands(&store, &send.id).await,
            (
                ActState::Undone,
                Some("Not sent: the draft was discarded".to_owned())
            )
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_send_the_user_takes_back_says_so_and_frees_the_draft() {
        let (store, dir) = store("taken-back").await;
        let at = chat(&store).await;
        save(&store).await;
        let wrote = act(&store, &at, "draft", None, ActState::Done, None).await;
        let send = act(
            &store,
            &at,
            "send",
            Some(&wrote.id),
            ActState::Approved,
            Some(SENDING),
        )
        .await;
        let hold = Timestamp::now() + jiff::SignedDuration::from_secs(600);
        store.send_draft(DRAFT, hold).await.expect("held");
        // While it is held, the proposal counts as sending the draft.
        let acts = store.chat_acts(&at.0).await.expect("the acts are read");
        let (_, about) = act_draft::written(&wrote).expect("a draft's act");
        assert!(Around::of(&acts, &wrote, &about).sending);

        let watching = {
            let (store, id) = (store.clone(), send.id.clone());
            tokio::spawn(async move {
                watch(&store, &id, DRAFT, Some(RFC822.to_owned()), false, noon()).await
            })
        };
        tokio::time::sleep(LOOK * 2).await;
        // The toast's `Undo`. The draft has a save still to go to the mail server, so a
        // refusal would have been written on it.
        assert!(store.undo_send(DRAFT).await.expect("taken back"));
        let written = watching.await.expect("the watch ends").expect("it writes");
        assert!(written);
        assert_eq!(
            stands(&store, &send.id).await,
            (
                ActState::Undone,
                Some("Not sent: you took it back".to_owned())
            )
        );
        let acts = store.chat_acts(&at.0).await.expect("the acts are read");
        let around = Around::of(&acts, &wrote, &about);
        assert!(!around.sending && !around.sent && !around.discarded);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test(start_paused = true)]
    async fn a_send_nothing_can_be_told_of_ends_and_gives_its_draft_back() {
        let (store, dir) = store("unknown").await;
        let at = chat(&store).await;
        save(&store).await;
        let wrote = act(&store, &at, "draft", None, ActState::Done, None).await;
        let send = act(
            &store,
            &at,
            "send",
            Some(&wrote.id),
            ActState::Approved,
            Some(SENDING),
        )
        .await;
        let (_, about) = act_draft::written(&wrote).expect("a draft's act");

        // The draft is never held: Email quit before the account took the send.
        let written = watch(&store, &send.id, DRAFT, None, false, noon())
            .await
            .expect("it writes");
        assert!(written);
        assert_eq!(
            stands(&store, &send.id).await,
            (
                ActState::Failed,
                Some("May not have finished. Check Sent and Drafts.".to_owned())
            )
        );
        // The draft is free again: nothing counts as sending it, so `Send` on a new proposal
        // isn't answered with "already being sent", and `Discard draft` can claim it.
        let acts = store.chat_acts(&at.0).await.expect("the acts are read");
        let around = Around::of(&acts, &wrote, &about);
        assert!(!around.sending && !around.sent && !around.discarded);
        let again = act(
            &store,
            &at,
            "send",
            Some(&wrote.id),
            ActState::Proposed,
            None,
        )
        .await;
        let acts = store.chat_acts(&at.0).await.expect("the acts are read");
        let (_, asked) = act_draft::written(&again).expect("a proposal");
        assert!(!Around::of(&acts, &again, &asked).sending);
        let claimed = claim(&store, &wrote, DRAFT, noon()).await;
        assert!(
            matches!(claimed, Claim::Won(Some(_))),
            "the draft can be discarded"
        );
        assert_eq!(
            stands(&store, &again.id).await.0,
            ActState::Declined,
            "and its open proposal is turned down"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_proposal_an_earlier_email_left_unfinished_holds_its_draft_no_longer() {
        let (store, dir) = store("left-unfinished").await;
        let at = chat(&store).await;
        save(&store).await;
        let wrote = act(&store, &at, "draft", None, ActState::Done, None).await;
        let (_, about) = act_draft::written(&wrote).expect("a draft's act");
        let sending = async |note: Option<&str>| {
            let left = act(
                &store,
                &at,
                "send",
                Some(&wrote.id),
                ActState::Approved,
                note,
            )
            .await;
            let acts = store.chat_acts(&at.0).await.expect("the acts are read");
            let sending = Around::of(&acts, &wrote, &about).sending;
            // Out of the way of the next one.
            let moved = store
                .move_act(
                    &left.id,
                    &[ActState::Approved],
                    ActState::Declined,
                    None,
                    noon(),
                )
                .await
                .expect("the act is moved");
            assert!(moved);
            sending
        };
        // Approved a moment ago, and held for undo: both are sending the draft.
        assert!(sending(None).await);
        assert!(sending(Some(SENDING)).await);
        // What an earlier Email wrote on a send it couldn't tell the end of, leaving it
        // approved: it ended then.
        assert!(!sending(Some(UNFINISHED)).await);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
