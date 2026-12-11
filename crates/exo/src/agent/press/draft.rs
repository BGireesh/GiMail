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
//!   store, `Not sent: you took it back` when only the user can have taken the hold off,
//!   `Not sent: the draft was discarded` when it was discarded meanwhile, `Failed: …` when
//!   the mail server refused it, and plain `Not sent` when the hold is off and nothing says
//!   who took it off. A draft that is merely gone was not thereby sent: a discarded draft is
//!   gone too. A send of which nothing can be told ends as failed, saying that it may not
//!   have finished, so that the draft can be proposed, sent or discarded again. Such an act
//!   is looked at again whenever the chat's acts are read, and says `Sent` once its mail is
//!   in the store after all ([`settle_left`]). It says `Sent` only when Email itself held
//!   the mail for it, which the act records as its send starts ([`started`]). A draft keeps
//!   the `Message-ID` it was made with, so a mail that the user sent from the composer, with
//!   whatever they changed in it, is found the same way: the act of a send that Email never
//!   held says that instead, and not that what its card shows was sent. So does one whose
//!   hold came off again with the draft still there: the user took the send back, the mail
//!   server refused it, or the hold was never seen. The draft is the user's again from then
//!   on, so the act's record that Email held it is taken back as its watch ends ([`unhold`]).
//!   Of two such acts for one draft only the newest is looked at so, and the older is
//!   `Not sent`.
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
//! A page carries a press out in steps on its own frames, and a page that isn't drawn, as the
//! account's other tab isn't, takes none. So a `Send` may be carried out long after it was
//! pressed, and what was read for it then is stale. Three rules keep that from sending a mail
//! twice, or under a card that says it failed:
//!
//! - A step that would send goes only by a read of the store that is at most [`FRESH`] old,
//!   and reads again otherwise ([`Read`]). It sends only while the proposal still has the
//!   user's yes and nothing written on it, and only until [`YES_STARTS`] after the yes
//!   ([`yes`]).
//! - A proposal with the user's yes and nothing written on it holds its draft for
//!   [`YES_HOLDS`], which is longer, and no page but the one that was pressed ever touches it
//!   in that time: only a send that says `Sending…`, which is written after the mail is held,
//!   is watched from another page ([`resumes`]).
//! - After that it holds its draft no longer and can no longer be sent. If Email quit before
//!   the press was carried out it stays as it is, saying that it may not have finished.
//!
//! Nothing of a draft is logged from here.

use std::time::{Duration, Instant};

use exo_store::{Act, ActId, ActState, SendFailure, Store, StoredDraft, ThreadId};
use jiff::{SignedDuration, Timestamp};
use serde_json::Value;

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
/// What `Send` ends with when its press was carried out too long after it was made.
const TOO_LATE: &str = "Not sent: Email took too long to start. Ask again.";
/// What a proposal's card says once the user took the send back.
const TOOK_BACK: &str = "Not sent: you took it back";
/// What a proposal's card says when its draft was discarded while it was held to be sent.
const SEND_DISCARDED: &str = "Not sent: the draft was discarded";
/// What a proposal's card says when what became of its send can't be told.
const UNFINISHED: &str = "May not have finished. Check Sent and Drafts.";
/// What a proposal's card says once the user said no, and when its send's hold is off and
/// nothing says who took it off.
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
/// draft's row goes. One that is stored later still is found by [`settle_left`].
const GONE_LOOKS: u32 = 240;
/// How many close looks apart the sent mail of a draft that is gone is looked for: every five
/// seconds, as often as the rare looks are. The looks between only read the draft's row.
const SEARCH_EVERY: u32 = 20;

/// How long a proposal that has the user's yes and nothing written on it holds its draft, so
/// that no other proposal sends the draft and nothing discards it. The page that was pressed
/// sends within [`YES_STARTS`] or not at all, so after this nothing is about to send it.
const YES_HOLDS: SignedDuration = SignedDuration::from_secs(120);
/// How long after the user's yes the press may still send the mail. It is shorter than
/// [`YES_HOLDS`] by far more than [`FRESH`], so the mail is never held after the draft was
/// given back.
const YES_STARTS: SignedDuration = SignedDuration::from_secs(90);
/// How old a read of the store may be when a press is carried out by it. A page that wasn't
/// drawn in between reads again.
const FRESH: Duration = Duration::from_secs(2);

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
    /// What `acts`, the acts of the chat of `act`, say at `now` of the draft `written` names.
    /// `act` is the act the press is on: the draft's own, or a proposal to send it.
    fn of(acts: &[Act], act: &Act, written: &Written, now: Timestamp) -> Self {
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
                .any(|other| in_flight(other, now) && other.id != act.id),
            discarded: acts
                .iter()
                .any(|other| other.id.0 == wrote && other.state == ActState::Undone),
        }
    }
}

/// How long ago at `now` the state of `act` last moved: for a proposal with the user's yes
/// and nothing written on it, how long ago the yes was.
fn since_yes(act: &Act, now: Timestamp) -> SignedDuration {
    now.duration_since(act.decided.unwrap_or(act.created))
}

/// Whether the proposal `act` has the user's yes and no end yet at `now`, so that it is
/// sending its draft or about to. One that an earlier Email left approved, saying only that
/// it may not have finished, has ended: it holds nothing, and its draft is free. So has one
/// with nothing written on it whose yes is [`YES_HOLDS`] old: its press was never carried
/// out, and can't be any more ([`yes`]).
fn in_flight(act: &Act, now: Timestamp) -> bool {
    act.state == ActState::Approved
        && match act.note.as_deref() {
            Some(note) => note != UNFINISHED,
            None => since_yes(act, now) < YES_HOLDS,
        }
}

/// Where a proposal stands for the press of its `Send`, at the moment the mail would be held.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Yes {
    /// It has the user's yes, nothing is written on it and it still holds its draft: the mail
    /// is this press's to send.
    Stands,
    /// It is gone, or something else has ended it or written on it. This press sends nothing
    /// and writes nothing.
    Ended,
    /// The yes is too old: the draft is about to be given back, or was. Nothing is sent.
    Late,
}

/// Where the proposal `act` stands at `now`, as the store has it (`None` when it is gone),
/// for the press that would send its mail.
fn yes(act: Option<&Act>, now: Timestamp) -> Yes {
    match act {
        Some(act) if act.state == ActState::Approved && act.note.is_none() => {
            if since_yes(act, now) < YES_STARTS {
                Yes::Stands
            } else {
                Yes::Late
            }
        }
        _ => Yes::Ended,
    }
}

/// Whether the send of the proposal `act` is watched by a page that didn't start it: only
/// one that says `Sending…`, which is written once the mail is held. One with the user's yes
/// and nothing written on it is never watched from elsewhere: the page that was pressed may
/// still be about to send it, and a watch would end it under that page's feet.
fn resumes(act: &Act) -> bool {
    act.state == ActState::Approved && act.note.as_deref() == Some(SENDING)
}

/// Whether the proposal `act` was left at `now` with nothing told of its send, so that its
/// sent mail is looked for once more ([`settle_left`]): one that ended saying that it may not
/// have finished, and one with the user's yes and nothing written on it that holds its draft
/// no longer.
fn left(act: &Act, now: Timestamp) -> bool {
    match (act.state, act.note.as_deref()) {
        (ActState::Failed | ActState::Approved, Some(note)) => note == UNFINISHED,
        (ActState::Approved, None) => since_yes(act, now) >= YES_HOLDS,
        _ => false,
    }
}

/// Writes on the proposal `act`, of whose send nothing could be told ([`left`]), that its
/// draft's mail went, when `went` says that it is in the store after all: what
/// [`Store::draft_went`] answers for its draft. `Ok(true)` when the act was written. The act
/// is moved only from the state it was read in, in one write, so one that something else has
/// moved since is left alone.
///
/// `held` is whether Email itself held the mail for this proposal ([`Written::held`]). Only
/// then is the mail that went the one the card shows, and the act says `Sent`. Otherwise the
/// user sent the draft from the composer, perhaps after changing who it goes to or what it
/// says, and the act says that ([`act_draft::SENT_BY_HAND`]).
async fn settle(
    store: &Store,
    act: &Act,
    went: Option<bool>,
    held: bool,
    now: Timestamp,
) -> exo_store::Result<bool> {
    if went != Some(true) {
        return Ok(false);
    }
    let note = if held { SENT } else { act_draft::SENT_BY_HAND };
    store
        .move_act(&act.id, &[act.state], ActState::Done, Some(note), now)
        .await
}

/// Whether a newer proposal than `act` to send the draft `draft` was left at `now` with
/// nothing told of its send too ([`left`]), among `acts`, the chat's. The draft was still
/// there to be proposed again after `act` ended, so `act` didn't send it, and whatever
/// became of the draft since is the newer one's to say.
fn superseded(acts: &[Act], act: &Act, draft: &str, now: Timestamp) -> bool {
    acts.iter()
        .any(|other| other.number > act.number && sends(other, draft) && left(other, now))
}

/// Looks once more for the sent mail of the draft `written` names, which the proposal `act`
/// asked to send and of whose send nothing could be told ([`left`]), and writes on the act
/// that it went when the mail is in the store ([`settle`]): a mail whose sent copy reached
/// the store after the watch of its send had given up, or one the user sent themself. It is
/// known by the `Message-ID` the act recorded, and looked for among all the stored mail, so
/// this is for the rare read of a chat's acts and not for a loop.
///
/// An act that a newer one of the same kind stands in for (`superseded`, [`superseded`]) is
/// not looked for: it ends as `Not sent`. `Ok(true)` when the act was written.
async fn settle_left(
    store: &Store,
    act: &Act,
    written: &Written,
    superseded: bool,
    now: Timestamp,
) -> exo_store::Result<bool> {
    if superseded {
        let from = [act.state];
        return store
            .move_act(&act.id, &from, ActState::Undone, Some(NOT_SENT), now)
            .await;
    }
    let Some(rfc822) = written.rfc822.as_deref().filter(|id| !id.is_empty()) else {
        return Ok(false);
    };
    let went = store.draft_went(&written.draft, rfc822, None).await?;
    settle(store, act, went, written.held, now).await
}

/// Records that the send of the proposal `act` has started, now that its mail is held: first
/// that Email itself held it ([`act_draft::held`]), which is what lets the act say `Sent` if
/// the mail is only found later ([`settle`]), and then `Sending…` as its note. The record is
/// taken back if the hold comes off with the draft still there ([`unhold`]).
async fn started(store: &Store, act: &Act, now: Timestamp) {
    let held = act_draft::held(act);
    if store.set_act_payload(&act.id, &held).await.is_err() {
        log::warn!("agent: that a send was held couldn't be written to the store");
    }
    let approved = [ActState::Approved];
    let noted = store
        .move_act(&act.id, &approved, ActState::Approved, Some(SENDING), now)
        .await;
    if noted.is_err() {
        log::warn!("agent: a send that started couldn't be written to the store");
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
        sends(other, draft) && (other.state == ActState::Proposed || in_flight(other, now))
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
        /// Email itself may call its send off: it is to be sent later only `if no reply`, and
        /// a reply takes the hold off as the user's own undo does.
        callable: bool,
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
            callable: stored
                .record
                .send_later
                .as_ref()
                .is_some_and(|later| later.abort_on_reply),
        }
    }
}

/// Where a look at a draft that is gone looks for its sent mail.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Search {
    /// Nowhere: the look only reads the draft's row, which says whether it was discarded.
    Nowhere,
    /// Among the mail of the thread the draft replies in, or among all the stored mail for a
    /// draft that is in no thread.
    Thread,
    /// Among all the stored mail, which no index helps with.
    Everywhere,
}

/// Where the look numbered `looked` looks for the sent mail of a draft that the `gone` looks
/// before it found gone. The mail is fetched a moment after the draft's row goes, and looking
/// for it reads many rows, so it is looked for as rarely as a send that stays held is looked
/// at: every [`SEARCH_EVERY`] close looks, and at each rare one. The last look before nothing
/// is said of the send looks everywhere, in case the mail was filed in another thread.
fn search(looked: u32, gone: u32) -> Search {
    if gone + 1 >= GONE_LOOKS {
        Search::Everywhere
    } else if looked >= CLOSE_LOOKS || gone.is_multiple_of(SEARCH_EVERY) {
        Search::Thread
    } else {
        Search::Nowhere
    }
}

/// Looks at the draft `draft` as the store has it now. `rfc822` is the `Message-ID` it goes
/// out with, which is kept up to date while the draft is there and is how its sent mail is
/// known once it is gone. `thread` is the thread it replies in, and `search` where its sent
/// mail is looked for if it is gone. A draft that reads as discarded ends the watch, so its
/// sent mail is looked for at that look whatever `search` says.
async fn look_at(
    store: &Store,
    draft: &str,
    thread: Option<&ThreadId>,
    rfc822: &mut String,
    search: Search,
) -> exo_store::Result<Look> {
    if let Some(stored) = store.draft(draft).await? {
        rfc822.clone_from(&stored.record.rfc822_id);
        return Ok(Look::of(&stored));
    }
    let thread = thread.filter(|_| search != Search::Everywhere);
    let mut went = if search == Search::Nowhere {
        store.draft_went(draft, "", thread).await?
    } else {
        store.draft_went(draft, rfc822.as_str(), thread).await?
    };
    if went == Some(false) && search == Search::Nowhere {
        went = store.draft_went(draft, rfc822.as_str(), thread).await?;
    }
    Ok(match went {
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
    /// The user took the send back: the draft is in the store again, isn't held, a refusal
    /// by the mail server would have been written on it, and Email calls no send of its kind
    /// off by itself.
    TakenBack,
    /// The hold is off, the mail didn't go, and nothing says who took it off.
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
/// (`marked` of [`Look::Draft`]). It also takes it off a send for later `if no reply` when a
/// reply comes (`callable`), which looks the same in the store, so the user is said to have
/// taken a send back only when the draft is not of that kind.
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
        Look::Draft {
            marked, callable, ..
        } if seen.held => Some(if marked && !callable {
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

/// Takes back the record that Email itself holds the mail of the proposal `id`
/// ([`Written::held`], which [`started`] wrote): the hold is off and the draft is in the store
/// again, where the user may change who it goes to or what it says and send it themself. A
/// mail of this draft that is found sent later ([`settle`]) is then not said to be the one the
/// card shows. Every other field of the act's payload is written back as it was read.
///
/// The record is taken out of the payload and not written as `false`: a payload with no
/// record reads as not held, and it is shorter than the one the store has, so the store,
/// which keeps the payload it had when a new one is over its limit, always takes it.
///
/// `Ok(true)` when the act, as the store has it afterwards, doesn't say that Email holds its
/// mail, or needs no such word: one that is gone, or that something else has ended, whose
/// payload is left alone. `Ok(false)` when the store kept the record all the same.
async fn unhold(store: &Store, id: &ActId) -> exo_store::Result<bool> {
    let Some(act) = store.act(id).await? else {
        return Ok(true);
    };
    if act.state != ActState::Approved {
        return Ok(true);
    }
    let mut payload = act.payload;
    let Some(fields) = payload.as_object_mut() else {
        return Ok(true);
    };
    if fields.get("held").and_then(Value::as_bool) != Some(true) {
        return Ok(true);
    }
    fields.remove("held");
    store.set_act_payload(id, &payload).await?;
    // Read back: the act may have gone, or been written by another page, in between.
    let held = store
        .act(id)
        .await?
        .and_then(|act| act_draft::written(&act))
        .is_some_and(|(_, written)| written.held);
    Ok(!held)
}

/// Ends the proposal `id` whose send became `became`, which the look `look` showed: writes
/// its state and its note ([`outcome`]), only on an act that still has the user's yes and no
/// end. `Ok(true)` when the act was written.
///
/// A send that ends with its draft still in the store has lost its hold, so the act's record
/// that Email held the mail is taken back first ([`unhold`]). For a send of which nothing can
/// be told that must be written before the act is ended, since such an act is looked at again
/// and would say `Sent` of a mail the user changed ([`settle_left`]): when it can't be, the
/// act is left saying `Sending…`, to be watched again when the chat's acts are next read. The
/// other ends are never looked at again, so they are written whether or not the record could
/// be taken back.
async fn end(
    store: &Store,
    id: &ActId,
    look: Look,
    became: Became,
    outlook: bool,
    now: Timestamp,
) -> exo_store::Result<bool> {
    if matches!(look, Look::Draft { .. }) {
        match (unhold(store, id).await, became) {
            (Ok(true), _) => {}
            (Err(why), Became::Unknown) => return Err(why),
            (Ok(false), Became::Unknown) => return Ok(false),
            _ => log::warn!("agent: that a send's hold is off couldn't be written to the store"),
        }
    }
    let (state, note) = outcome(became, outlook);
    store
        .move_act(id, &[ActState::Approved], state, Some(note.as_str()), now)
        .await
}

/// Watches the send of the draft `draft` that the proposal `id` made, until the store shows
/// what became of it, and writes that on the act ([`end`]): its state and its note, and that
/// Email holds its mail no longer when the draft is still there. `thread` is the
/// thread the draft replies in and `rfc822` the `Message-ID` it goes out with, when the act
/// knows them: they are how its sent mail is found. `Ok(true)` when the act was
/// written, `Ok(false)` when there was nothing to write: the send is still held after every
/// look, the act has moved on or is gone, or nothing can be told of the send and that its
/// hold is off couldn't be recorded.
///
/// Only an act that still has the user's yes and no end is written, so this never writes over
/// what something else made of the act.
async fn watch(
    store: &Store,
    id: &ActId,
    draft: &str,
    thread: Option<ThreadId>,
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
        let search = search(looked, seen.gone);
        let Ok(look) = look_at(store, draft, thread.as_ref(), &mut rfc822, search).await else {
            continue;
        };
        if let Some(became) = became(look, &mut seen, looked) {
            return end(store, id, look, became, outlook, now).await;
        }
    }
    Ok(false)
}

/// What a press reads of the store before it is carried out.
struct Read {
    /// The draft as the store has it, `None` when it is gone.
    stored: Option<StoredDraft>,
    /// The act the press is on as the store has it, `None` when it is gone.
    act: Option<Act>,
    /// What the chat's other acts say of the draft.
    around: Around,
    /// When this was read. A page carries a press out by it only while it is [`FRESH`].
    at: Instant,
}

/// Reads for a press on `act` the draft `written` names and the chat's acts as the store has
/// them at `now`. `Err` when the store couldn't be read.
async fn read(store: &Store, act: &Act, written: &Written, now: Timestamp) -> Result<Read, ()> {
    let stored = store.draft(&written.draft).await.map_err(drop)?;
    let acts = store.chat_acts(&act.chat).await.map_err(drop)?;
    Ok(Read {
        stored,
        around: Around::of(&acts, act, written, now),
        act: acts.into_iter().find(|other| other.id == act.id),
        at: Instant::now(),
    })
}

impl Mail {
    /// Watches again the sends among `acts` that say `Sending…` and that this page isn't
    /// watching: those an Email that has since quit started, and those the account's other
    /// tab did ([`resumes`]). Each ends as any send does, with what became of its draft, or
    /// with that it may not have finished.
    ///
    /// A proposal that has the user's yes and nothing written on it is left alone: the page
    /// it was pressed in may still be about to send it. One of whose send nothing could be
    /// told ([`left`]) has its sent mail looked for once more ([`settle_left`]), unless
    /// another proposal to send the same draft is open, under way or sent, which then says
    /// what became of the draft. Of several such for one draft only the newest is looked
    /// for, and the older end as `Not sent` ([`superseded`]).
    pub(super) fn agent_resume_sends(&mut self, acts: &[Act]) {
        let now = self.clock.now().timestamp();
        for act in acts {
            if self.agent.acts.watched.contains(&act.id) {
                continue;
            }
            let Some((Kind::Send, written)) = act_draft::written(act) else {
                continue;
            };
            let id = act.id.clone();
            if resumes(act) {
                self.agent.acts.watched.insert(id.clone());
                let (store, ui) = (self.account.loader().store, self.ui_sender());
                let outlook = self.account.is_outlook();
                self.account.runtime().spawn(async move {
                    let thread = written.thread.as_deref().map(ThreadId::new);
                    let (draft, rfc822) = (written.draft, written.rfc822);
                    let ended = watch(&store, &id, &draft, thread, rfc822, outlook, now).await;
                    if ended.is_err() {
                        log::warn!("agent: how a send ended couldn't be written to the store");
                    }
                    let wrote = ended.unwrap_or(false);
                    ui.send(move |mail| mail.agent_watch_ended(&id, wrote));
                });
                continue;
            }
            let told_elsewhere = |other: &Act| {
                other.id != act.id
                    && sends(other, &written.draft)
                    && (matches!(other.state, ActState::Done | ActState::Proposed)
                        || in_flight(other, now))
            };
            if !left(act, now) || acts.iter().any(told_elsewhere) {
                continue;
            }
            let older = superseded(acts, act, &written.draft, now);
            self.agent.acts.watched.insert(id.clone());
            let (store, ui) = (self.account.loader().store, self.ui_sender());
            let act = act.clone();
            self.account.runtime().spawn(async move {
                let settled = settle_left(&store, &act, &written, older, now).await;
                if settled.is_err() {
                    log::warn!("agent: how a send ended couldn't be written to the store");
                }
                let wrote = settled.unwrap_or(false);
                ui.send(move |mail| mail.agent_watch_ended(&id, wrote));
            });
        }
    }

    /// Takes in that the watch of the send of the proposal `id`, or the look for its sent
    /// mail, is over, so that a later read of the chat's acts may start another. When it
    /// wrote on the act (`wrote`), the chat's acts are read again.
    fn agent_watch_ended(&mut self, id: &ActId, wrote: bool) {
        self.agent.acts.watched.remove(id);
        if wrote {
            self.agent.acts.changed();
            self.agent.stamp += 1;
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

    /// Reads the draft `written` names and the act as the store has them now, off the frame,
    /// and what the chat's other acts say of the draft ([`Read`]), then carries `press` out.
    /// `now` is when the press was made, which is what it writes on the act. What is read is
    /// read by the time it is now: this may be the second read of a press whose first went
    /// stale.
    fn agent_read_draft(&mut self, act: Act, press: Press, written: Written, now: Timestamp) {
        let (store, ui) = (self.account.loader().store, self.ui_sender());
        let at = self.clock.now().timestamp();
        self.account.runtime().spawn(async move {
            let read = read(&store, &act, &written, at).await;
            ui.send(move |mail| mail.agent_draft_read(act, press, written, read, now));
        });
    }

    /// Carries out `press` on `act` given what was read of the store for it (`read`, `Err`
    /// when the store couldn't be read), and ends the press, at once or once what it started
    /// has.
    ///
    /// This runs on one of the page's frames, which may come long after the read: a page
    /// that isn't drawn takes no step. A read that is no longer [`FRESH`] is not gone by:
    /// the store is read again, and the press is carried out by that. And `Send` holds the
    /// mail only while the proposal is still this press's to send ([`yes`]): one that
    /// something else has ended or written on is left as it is, and one whose yes is too old
    /// fails, saying that nothing was sent.
    fn agent_draft_read(
        &mut self,
        act: Act,
        press: Press,
        written: Written,
        read: Result<Read, ()>,
        now: Timestamp,
    ) {
        let Ok(read) = read else {
            self.agent_act_ended(&act.id, Err(STORE_FAILED.to_owned()));
            return;
        };
        if read.at.elapsed() > FRESH {
            self.agent_read_draft(act, press, written, now);
            return;
        }
        if matches!(press, Press::Approve) {
            match yes(read.act.as_ref(), self.clock.now().timestamp()) {
                Yes::Stands => {}
                Yes::Ended => {
                    self.agent_act_ended(&act.id, Ok(None));
                    return;
                }
                Yes::Late => {
                    self.agent_act_ended(&act.id, Err(TOO_LATE.to_owned()));
                    return;
                }
            }
        }
        let (stored, around) = (read.stored, read.around);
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
                        self.agent_send_started(act, stored, now);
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
                    self.agent_claim_draft(act, written, now);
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

    /// Takes in that the proposal `act` has started the send of the draft `stored`, which is
    /// now held for undo: writes that Email held it and `Sending…` on the act ([`started`])
    /// and ends the press, then watches the send ([`watch`]) and has the chat's acts read
    /// again once the act says what became of it.
    ///
    /// `Sending…` is written only now that the mail is held, and not before: it is what lets
    /// another page watch the send ([`resumes`]), and a watch that began before the mail was
    /// held could end the act while this page was still about to send. The note is written
    /// here and not by the press's end, so that this one task is all that writes on the act
    /// from now on, in order.
    fn agent_send_started(&mut self, act: Act, stored: StoredDraft, now: Timestamp) {
        let (store, ui) = (self.account.loader().store, self.ui_sender());
        let outlook = self.account.is_outlook();
        self.agent.acts.watched.insert(act.id.clone());
        self.account.runtime().spawn(async move {
            started(&store, &act, now).await;
            let id = act.id.clone();
            ui.send(move |mail| mail.agent_act_ended(&id, Ok(None)));
            let (draft, thread, rfc822) = (stored.id, stored.thread, stored.record.rfc822_id);
            let ended = watch(&store, &act.id, &draft, thread, Some(rfc822), outlook, now).await;
            if ended.is_err() {
                log::warn!("agent: how a send ended couldn't be written to the store");
            }
            let wrote = ended.unwrap_or(false);
            ui.send(move |mail| mail.agent_watch_ended(&act.id, wrote));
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
        Remote, SendLater,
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
            callable: false,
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
                callable: false,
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

        // A send for later `if no reply`: a reply takes its hold off as the user's own undo
        // does, so nobody is said to have taken it back.
        let mut later = stored(Some("2026-12-11T14:00:00Z"), None);
        later.record.send_later = Some(SendLater {
            at: "2026-12-11T14:00:00Z".parse().expect("a time"),
            abort_on_reply: true,
            current_message_ids: vec!["18c3b07d5e1a9c43".to_owned()],
        });
        let mut seen = Seen::default();
        assert_eq!(became(Look::of(&later), &mut seen, 0), None);
        later.send_at = None;
        assert_eq!(
            became(Look::of(&later), &mut seen, 1),
            Some(Became::NotSent)
        );
        // One for later whatever comes is called off by nobody but the user.
        let mut whatever = stored(Some("2026-12-11T14:00:00Z"), None);
        whatever.record.send_later = Some(SendLater {
            at: "2026-12-11T14:00:00Z".parse().expect("a time"),
            abort_on_reply: false,
            current_message_ids: Vec::new(),
        });
        let mut seen = Seen::default();
        assert_eq!(became(Look::of(&whatever), &mut seen, 0), None);
        whatever.send_at = None;
        assert_eq!(
            became(Look::of(&whatever), &mut seen, 1),
            Some(Became::TakenBack)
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
    fn the_sent_mail_of_a_draft_that_is_gone_is_looked_for_rarely() {
        // At the first look that finds it gone, and then every five seconds.
        assert_eq!(search(7, 0), Search::Thread);
        for gone in 1..SEARCH_EVERY {
            assert_eq!(search(7 + gone, gone), Search::Nowhere, "{gone}");
        }
        assert_eq!(search(7 + SEARCH_EVERY, SEARCH_EVERY), Search::Thread);
        assert_eq!(LOOK * SEARCH_EVERY, RARE_LOOK);
        // In the minute before nothing is said of the send, a dozen times and not 240.
        let searched = (0..GONE_LOOKS)
            .filter(|gone| search(*gone, *gone) != Search::Nowhere)
            .count();
        assert_eq!(searched, 13);
        // The last of them looks at all the stored mail: a reply whose subject changed is
        // filed in a thread of its own.
        assert_eq!(search(300, GONE_LOOKS - 2), Search::Nowhere);
        assert_eq!(search(300, GONE_LOOKS - 1), Search::Everywhere);
        // Each rare look, of a send that stayed held and then went, looks.
        assert_eq!(search(CLOSE_LOOKS, 3), Search::Thread);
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
                watch(
                    &store,
                    &id,
                    DRAFT,
                    None,
                    Some(RFC822.to_owned()),
                    false,
                    noon(),
                )
                .await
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
        assert!(Around::of(&acts, &wrote, &about, noon()).sending);

        let watching = {
            let (store, id) = (store.clone(), send.id.clone());
            tokio::spawn(async move {
                watch(
                    &store,
                    &id,
                    DRAFT,
                    None,
                    Some(RFC822.to_owned()),
                    false,
                    noon(),
                )
                .await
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
        let around = Around::of(&acts, &wrote, &about, noon());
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
        let written = watch(&store, &send.id, DRAFT, None, None, false, noon())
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
        let around = Around::of(&acts, &wrote, &about, noon());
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
        assert!(!Around::of(&acts, &again, &asked, noon()).sending);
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
            let sending = Around::of(&acts, &wrote, &about, noon()).sending;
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

    /// `seconds` after the time the tests' acts are made and moved at.
    fn after(seconds: i64) -> Timestamp {
        noon() + SignedDuration::from_secs(seconds)
    }

    #[tokio::test]
    async fn a_send_pressed_in_one_page_isn_t_ended_or_sent_again_from_another() {
        let (store, dir) = store("two-pages").await;
        let at = chat(&store).await;
        save(&store).await;
        let wrote = act(&store, &at, "draft", None, ActState::Done, None).await;
        let (_, about) = act_draft::written(&wrote).expect("a draft's act");
        // `Send` is pressed in one page: the act has the user's yes and nothing written on
        // it. That page isn't drawn again for a while, so its next step waits.
        let pressed = act(
            &store,
            &at,
            "send",
            Some(&wrote.id),
            ActState::Approved,
            None,
        )
        .await;

        // The account's other page shows the chat five seconds later. It doesn't watch the
        // send, which would find the draft never held, end the act and give the draft back
        // while the first page is still about to send it. Nor does it look for a sent mail.
        assert!(!resumes(&pressed));
        assert!(!left(&pressed, after(5)));
        // The draft is the first page's: no other proposal sends it, and it isn't discarded.
        let acts = store.chat_acts(&at.0).await.expect("the acts are read");
        assert!(Around::of(&acts, &wrote, &about, after(5)).sending);
        let claimed = claim(&store, &wrote, DRAFT, after(5)).await;
        assert!(matches!(claimed, Claim::Kept(why) if why == SENDING_KEPT));
        assert_eq!(
            stands(&store, &wrote.id).await,
            (ActState::Done, Some(SENDING_KEPT.to_owned())),
            "the draft's act is given back"
        );
        assert!(store.draft(DRAFT).await.expect("read").is_some());
        // Back in the first page within a minute and a half, the mail is its to send.
        assert_eq!(yes(Some(&pressed), after(5)), Yes::Stands);
        assert_eq!(yes(Some(&pressed), after(89)), Yes::Stands);

        // Later than that it sends nothing, and only after that is the draft given back: at
        // no time can the first page send while another proposal may.
        assert_eq!(yes(Some(&pressed), after(90)), Yes::Late);
        assert!(in_flight(&pressed, after(119)));
        assert!(!in_flight(&pressed, after(120)));
        let fresh = i64::try_from(FRESH.as_secs()).expect("a few seconds");
        assert!(YES_STARTS.as_secs() + fresh < YES_HOLDS.as_secs());
        let acts = store.chat_acts(&at.0).await.expect("the acts are read");
        assert!(!Around::of(&acts, &wrote, &about, after(120)).sending);
        // From then on its sent mail is looked for, should Email have quit after holding it.
        assert!(left(&pressed, after(120)));

        // The other page proposes the draft again and sends it. When the first page is drawn
        // at last, its act is as it was, and it still sends nothing: the mail goes out once.
        let again = act(
            &store,
            &at,
            "send",
            Some(&wrote.id),
            ActState::Approved,
            Some(SENDING),
        )
        .await;
        assert!(resumes(&again), "a send that says so is watched anywhere");
        let read = store.act(&pressed.id).await.expect("read");
        assert_eq!(yes(read.as_ref(), after(300)), Yes::Late);

        // Whatever else was written on the act, or ended it, meanwhile: the press is over.
        let moved = store
            .move_act(
                &pressed.id,
                &[ActState::Approved],
                ActState::Approved,
                Some(UNFINISHED),
                after(300),
            )
            .await
            .expect("the act is moved");
        assert!(moved);
        let read = store.act(&pressed.id).await.expect("read");
        assert_eq!(yes(read.as_ref(), after(301)), Yes::Ended);
        let moved = store
            .move_act(
                &pressed.id,
                &[ActState::Approved],
                ActState::Failed,
                None,
                after(302),
            )
            .await
            .expect("the act is moved");
        assert!(moved);
        let read = store.act(&pressed.id).await.expect("read");
        assert_eq!(yes(read.as_ref(), after(302)), Yes::Ended);
        assert_eq!(yes(None, after(302)), Yes::Ended);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_send_nothing_could_be_told_of_says_sent_once_its_mail_is_in_the_store() {
        let (store, dir) = store("sent-late").await;
        let at = chat(&store).await;
        save(&store).await;
        let wrote = act(&store, &at, "draft", None, ActState::Done, None).await;
        // `Send` was pressed and Email held the mail. Then the watch gave up after a minute:
        // the sent copy hadn't reached the store.
        let pressed = act(
            &store,
            &at,
            "send",
            Some(&wrote.id),
            ActState::Approved,
            None,
        )
        .await;
        started(&store, &pressed, noon()).await;
        assert_eq!(
            stands(&store, &pressed.id).await,
            (ActState::Approved, Some(SENDING.to_owned()))
        );
        let (state, note) = outcome(Became::Unknown, false);
        let ended = store
            .move_act(
                &pressed.id,
                &[ActState::Approved],
                state,
                Some(note.as_str()),
                noon(),
            )
            .await
            .expect("the act is moved");
        assert!(ended);
        let failed = store.act(&pressed.id).await.expect("read").expect("there");
        assert_eq!(failed.state, ActState::Failed);
        let (_, asked) = act_draft::written(&failed).expect("a proposal");
        assert!(asked.held, "the act says that Email held its mail");
        assert!(left(&failed, noon()));
        let told = act_draft::told(&failed).expect("a line");
        assert!(told.contains("may not have finished"), "{told}");

        // While the store shows no sent mail of it, the act is left as it is.
        let settled = settle_left(&store, &failed, &asked, false, after(600)).await;
        assert!(!settled.expect("the store is read"));
        for went in [None, Some(false)] {
            let settled = settle(&store, &failed, went, asked.held, after(600)).await;
            assert!(!settled.expect("nothing is written"), "{went:?}");
        }
        assert_eq!(
            stands(&store, &failed.id).await,
            (ActState::Failed, Some(UNFINISHED.to_owned()))
        );

        // The sent copy is stored at last: the act says so.
        let settled = settle(&store, &failed, Some(true), asked.held, after(600)).await;
        assert!(settled.expect("the act is written"));
        assert_eq!(
            stands(&store, &failed.id).await,
            (ActState::Done, Some("Sent".to_owned()))
        );
        let sent = store.act(&failed.id).await.expect("read").expect("there");
        let told = act_draft::told(&sent).expect("a line");
        assert!(told.ends_with("(sent)"), "{told}");
        assert!(!left(&sent, after(600)));
        // A page that read the act before that writes nothing over it.
        let settled = settle(&store, &failed, Some(true), asked.held, after(601)).await;
        assert!(!settled.expect("nothing is written"));

        // Which acts are looked at again: only those nothing was told of.
        let stood = async |state: ActState, note: Option<&str>| {
            act(&store, &at, "send", Some(&wrote.id), state, note).await
        };
        assert!(left(
            &stood(ActState::Approved, Some(UNFINISHED)).await,
            noon()
        ));
        let unnoted = stood(ActState::Approved, None).await;
        assert!(!left(&unnoted, after(119)), "its page may still send it");
        assert!(left(&unnoted, after(120)));
        for (state, note) in [
            (ActState::Approved, Some(SENDING)),
            (ActState::Failed, Some("Failed: too large")),
            (ActState::Failed, Some(TOO_LATE)),
            (ActState::Undone, Some(NOT_SENT)),
            (ActState::Declined, Some(NOT_SENT)),
            (ActState::Done, Some(SENT)),
            (ActState::Proposed, None),
        ] {
            assert!(!left(&stood(state, note).await, after(600)), "{state:?}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A store of Maya's account on a mock mail server, with all of the mock's mail, in a
    /// folder of its own named after `name`. Returns it with the mock and the folder.
    async fn synced(name: &str) -> (Store, mock_servers::MockServer, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "exo-agent-press-draft-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let config = mock_servers::Config::default();
        let options = exo_store::Options {
            backoff: Duration::from_millis(5),
            quota: None,
            backfill_now: Some(config.now.timestamp()),
            ..exo_store::Options::default()
        };
        let server = mock_servers::MockServer::start(config)
            .await
            .expect("the mock starts");
        let store = Store::open_with(
            &dir,
            "maya@brightmoor.co",
            Remote::gmail(
                server.endpoints(),
                gmail::StaticToken(mock_servers::DEV_ACCESS_TOKEN.into()),
            ),
            options,
        )
        .await
        .expect("the store opens");
        sync(&store).await;
        (store, server, dir)
    }

    /// Syncs `store` until it has everything its mail server has.
    async fn sync(store: &Store) {
        for _ in 0..50 {
            if !store.sync().await.expect("syncs").backfilling {
                return;
            }
        }
        panic!("the backfill never finished");
    }

    /// Has the mock file the reply to Lena under Sent as it went out, with the `Message-ID`
    /// its draft was made with, to `to` and with `text`, which are what the user may have
    /// changed.
    async fn file_sent(server: &mock_servers::MockServer, to: &str, text: &str) {
        let mail = gmail::mime::Email {
            from: Some(gmail::mime::Mailbox::new(
                "Maya Okafor",
                "maya@brightmoor.co",
            )),
            to: vec![gmail::mime::Mailbox::address(to)],
            subject: "Re: lease renewal".to_owned(),
            text: Some(text.to_owned()),
            message_id: Some(RFC822.to_owned()),
            ..gmail::mime::Email::default()
        };
        let raw = gmail::wire::encode_base64url(&mail.to_rfc822());
        let url = server.url().join("/__mock/deliver").expect("a path");
        let response = reqwest::Client::new()
            .post(url)
            .json(&json!({ "raw": raw, "labelIds": ["SENT"] }))
            .send()
            .await
            .expect("the mock answers");
        assert!(response.status().is_success(), "{}", response.status());
    }

    /// Ends the proposal `act`, which has the user's yes, as a watch that could tell nothing
    /// of its send ends it, and gives it back as the store then has it.
    async fn gave_up(store: &Store, act: &Act) -> Act {
        let (state, note) = outcome(Became::Unknown, false);
        let from = [ActState::Approved];
        let ended = store
            .move_act(&act.id, &from, state, Some(note.as_str()), noon())
            .await
            .expect("the act is moved");
        assert!(ended);
        store.act(&act.id).await.expect("read").expect("there")
    }

    #[tokio::test]
    async fn a_left_send_whose_mail_is_stored_says_sent_only_when_email_held_it() {
        let (store, server, dir) = synced("sent-row").await;
        let late = after(600);
        // Three chats proposed the same reply, and `Send` was pressed in each. In the first,
        // Email held the mail and the watch of it gave up. In the second, the watch gave up
        // on a send that an Email before this one never recorded as held. In the third, the
        // page that was pressed never carried the press out. The draft's row is gone.
        let mut proposals = Vec::new();
        for held in [true, false, false] {
            let at = chat(&store).await;
            let wrote = act(&store, &at, "draft", None, ActState::Done, None).await;
            let pressed = act(
                &store,
                &at,
                "send",
                Some(&wrote.id),
                ActState::Approved,
                None,
            )
            .await;
            if held {
                started(&store, &pressed, noon()).await;
            }
            proposals.push(pressed);
        }
        let held = gave_up(&store, &proposals[0]).await;
        let unrecorded = gave_up(&store, &proposals[1]).await;
        let unsent = proposals[2].clone();
        let all = [&held, &unrecorded, &unsent];
        let recorded: Vec<bool> = all
            .iter()
            .map(|act| act_draft::written(act).expect("a proposal").1.held)
            .collect();
        assert_eq!(recorded, [true, false, false]);

        // No sent mail is stored: nothing is written on any of them.
        for act in all {
            assert!(left(act, late), "{:?}", act.state);
            let (_, asked) = act_draft::written(act).expect("a proposal");
            let settled = settle_left(&store, act, &asked, false, late).await;
            assert!(!settled.expect("the store is read"));
        }
        assert_eq!(
            stands(&store, &held.id).await,
            (ActState::Failed, Some(UNFINISHED.to_owned()))
        );
        assert_eq!(stands(&store, &unsent.id).await, (ActState::Approved, None));

        // The mail server files the mail as sent, and the store fetches it. What went has
        // the draft's `Message-ID` whoever sent it, and here not the text that was proposed.
        let lena = "lena@ortizproperty.com";
        file_sent(&server, lena, "Friday is out. Can we do Monday instead?").await;
        sync(&store).await;
        let went = store.draft_went(DRAFT, RFC822, None).await;
        assert_eq!(went.expect("the store is read"), Some(true));
        for act in all {
            let (_, asked) = act_draft::written(act).expect("a proposal");
            let settled = settle_left(&store, act, &asked, false, late).await;
            assert!(settled.expect("the act is written"));
        }

        // Only the send that Email held is said to have gone as its card shows it.
        assert_eq!(
            stands(&store, &held.id).await,
            (ActState::Done, Some("Sent".to_owned()))
        );
        let sent = store.act(&held.id).await.expect("read").expect("there");
        let told = act_draft::told(&sent).expect("a line");
        assert!(told.ends_with("(sent)"), "{told}");
        // The others say that the draft went, and not that what they show did.
        let by_hand = "The draft was sent from Email, perhaps after changes";
        for act in [&unrecorded, &unsent] {
            assert_eq!(
                stands(&store, &act.id).await,
                (ActState::Done, Some(by_hand.to_owned()))
            );
            let ended = store.act(&act.id).await.expect("read").expect("there");
            assert!(!left(&ended, late));
            let card = act_draft::card(&ended).expect("a card");
            assert_eq!(card.status.as_deref(), Some(by_hand));
            assert!(card.buttons.is_empty());
            let told = act_draft::told(&ended).expect("a line");
            assert!(
                told.ends_with("(the draft was sent by the user, possibly changed)"),
                "{told}"
            );
            assert!(!told.contains("(sent)"), "{told}");
            assert!(!told.contains("Monday"), "nothing of the mail: {told}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// What the cards and the told lines say of a draft that went from the composer.
    const BY_HAND: &str = "The draft was sent from Email, perhaps after changes";

    /// A proposal to send the reply to Lena in a chat of its own, whose `Send` was pressed
    /// and whose mail Email then held ([`started`]), as the store has it.
    async fn held_send(store: &Store) -> Act {
        let at = chat(store).await;
        let wrote = act(store, &at, "draft", None, ActState::Done, None).await;
        let pressed = act(
            store,
            &at,
            "send",
            Some(&wrote.id),
            ActState::Approved,
            None,
        )
        .await;
        started(store, &pressed, noon()).await;
        let sending = store.act(&pressed.id).await.expect("read").expect("there");
        assert_eq!(sending.note.as_deref(), Some(SENDING));
        assert!(says_held(&sending), "the act says that Email held its mail");
        sending
    }

    /// Whether the proposal `act` says that Email itself held its mail.
    fn says_held(act: &Act) -> bool {
        act_draft::written(act).expect("a proposal").1.held
    }

    /// Saves the reply again as the user changed it in the composer: to the property's
    /// office and not to Lena, saying something else, with the `Message-ID` it was made with.
    async fn change(store: &Store) {
        let mut changed = record();
        changed.to = vec![exo_store::Address {
            name: None,
            email: "office@ortizproperty.com".to_owned(),
        }];
        changed.body = "<div>Friday is out. Can we do Monday instead?</div>".to_owned();
        store
            .save_draft(Draft {
                id: DRAFT.to_owned(),
                thread: None,
                adopted: None,
                record: changed,
                raw: format!(
                    "Message-ID: <{RFC822}>\r\nSubject: Re: lease renewal\r\n\r\nFriday is out."
                ),
                complete: true,
                sending: false,
            })
            .await
            .expect("the draft is saved");
    }

    /// Checks that the proposal `id` says its draft went from the composer, and nowhere that
    /// the mail its card shows was sent.
    async fn says_by_hand(store: &Store, id: &ActId) {
        assert_eq!(
            stands(store, id).await,
            (ActState::Done, Some(BY_HAND.to_owned()))
        );
        let ended = store.act(id).await.expect("read").expect("there");
        let card = act_draft::card(&ended).expect("a card");
        assert_eq!(card.status.as_deref(), Some(BY_HAND));
        assert_ne!(card.status.as_deref(), Some("Sent"));
        let told = act_draft::told(&ended).expect("a line");
        assert!(
            told.ends_with("(the draft was sent by the user, possibly changed)"),
            "{told}"
        );
        assert!(!told.contains("(sent)"), "{told}");
        assert!(!told.contains("office@"), "nothing of the mail: {told}");
    }

    #[tokio::test(start_paused = true)]
    async fn a_send_whose_hold_came_off_unseen_no_longer_says_that_email_held_it() {
        let (store, dir) = store("hold-off-unseen").await;
        save(&store).await;
        let send = held_send(&store).await;
        // The hold comes off before the watch has looked once: the draft is in Drafts again.
        let hold = Timestamp::now() + jiff::SignedDuration::from_secs(600);
        store.send_draft(DRAFT, hold).await.expect("held");
        assert!(store.undo_send(DRAFT).await.expect("taken back"));

        let rfc822 = Some(RFC822.to_owned());
        let written = watch(&store, &send.id, DRAFT, None, rfc822, false, noon())
            .await
            .expect("it writes");
        assert!(written);
        // Nothing can be told of the send, as before.
        assert_eq!(
            stands(&store, &send.id).await,
            (ActState::Failed, Some(UNFINISHED.to_owned()))
        );
        let failed = store.act(&send.id).await.expect("read").expect("there");
        let told = act_draft::told(&failed).expect("a line");
        assert!(told.contains("may not have finished"), "{told}");
        // But the draft is the user's again, so the act no longer says that Email holds it,
        // and everything else it recorded is as it was.
        assert!(!says_held(&failed), "the hold is off");
        assert!(failed.payload.get("held").is_none(), "the record is gone");
        let mut before = send.payload.clone();
        before.as_object_mut().expect("an object").remove("held");
        assert_eq!(failed.payload, before);

        // The user changes who the draft goes to and what it says, and sends it from the
        // composer. Its mail has the `Message-ID` the act recorded, so the act is found to
        // have gone, and says that the draft went and not that what its card shows did.
        change(&store).await;
        let late = after(600);
        assert!(left(&failed, late));
        let (_, asked) = act_draft::written(&failed).expect("a proposal");
        let settled = settle(&store, &failed, Some(true), asked.held, late).await;
        assert!(settled.expect("the act is written"));
        says_by_hand(&store, &send.id).await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The most bytes the store keeps of an act's payload written as JSON, as
    /// `exo_store::acts` has it, where it isn't public.
    const PAYLOAD_LIMIT: usize = 256 * 1024;

    /// What a long reply to Lena says, over and over: plain text that JSON writes as it is.
    const LONG_REPLY: &str = "Thanks for sending the renewal over. I have read the clauses on \
        the rent review, the break option and the repairs to the roof, and I would like to go \
        through each of them with you before I sign. ";

    #[tokio::test]
    async fn a_send_whose_record_fills_the_store_s_limit_is_still_taken_back() {
        let (store, dir) = store("hold-at-limit").await;
        save(&store).await;
        let at = chat(&store).await;
        let wrote = act(&store, &at, "draft", None, ActState::Done, None).await;
        let of = Some(&wrote.id);
        let pressed = act(&store, &at, "send", of, ActState::Approved, None).await;
        // The proposal's draft is so long that its payload, once it says that Email held
        // the mail, is exactly as long as the store takes.
        let mut long = pressed.payload.clone();
        long["body"] = json!("");
        long["held"] = json!(true);
        let room = PAYLOAD_LIMIT - long.to_string().len();
        let body: String = LONG_REPLY.chars().cycle().take(room).collect();
        long["body"] = json!(body);
        assert_eq!(long.to_string().len(), PAYLOAD_LIMIT);
        long.as_object_mut().expect("an object").remove("held");
        store
            .set_act_payload(&pressed.id, &long)
            .await
            .expect("the payload is written");
        let pressed = store.act(&pressed.id).await.expect("read").expect("there");
        assert_eq!(pressed.payload, long, "the store took the long draft");

        started(&store, &pressed, noon()).await;
        let sending = store.act(&pressed.id).await.expect("read").expect("there");
        assert!(says_held(&sending), "the act says that Email held its mail");
        assert_eq!(sending.payload.to_string().len(), PAYLOAD_LIMIT);
        // Writing that the mail isn't held, in place of taking the record out, is a byte
        // too long: the store would keep the payload that says it is.
        let mut unheld = sending.payload.clone();
        unheld["held"] = json!(false);
        assert!(unheld.to_string().len() > PAYLOAD_LIMIT);

        assert!(unhold(&store, &sending.id).await.expect("it is written"));
        let back = store.act(&sending.id).await.expect("read").expect("there");
        assert!(!says_held(&back), "the hold is off");
        assert_eq!(back.payload, long, "all else is as it was");
        assert!(back.payload.to_string().len() < PAYLOAD_LIMIT);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_send_the_watch_saw_taken_back_no_longer_says_that_email_held_it() {
        let (store, dir) = store("taken-back-changed").await;
        save(&store).await;
        let send = held_send(&store).await;
        let hold = Timestamp::now() + jiff::SignedDuration::from_secs(600);
        store.send_draft(DRAFT, hold).await.expect("held");
        let watching = {
            let (store, id) = (store.clone(), send.id.clone());
            tokio::spawn(async move {
                let rfc822 = Some(RFC822.to_owned());
                watch(&store, &id, DRAFT, None, rfc822, false, noon()).await
            })
        };
        tokio::time::sleep(LOOK * 2).await;
        // The toast's `Undo`, which the watch sees after it saw the hold.
        assert!(store.undo_send(DRAFT).await.expect("taken back"));
        let written = watching.await.expect("the watch ends").expect("it writes");
        assert!(written);
        assert_eq!(
            stands(&store, &send.id).await,
            (ActState::Undone, Some(TOOK_BACK.to_owned()))
        );
        let back = store.act(&send.id).await.expect("read").expect("there");
        assert!(!says_held(&back), "the hold is off");
        let told = act_draft::told(&back).expect("a line");
        assert!(
            told.ends_with("(not sent: the user took it back)"),
            "{told}"
        );
        // A send that was taken back is never looked at again.
        assert!(!left(&back, after(600)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn every_end_that_leaves_the_draft_there_takes_back_that_email_held_it() {
        let (store, dir) = store("ends").await;
        let there = draft(false, true);
        let refused = Look::of(&stored(None, Some(SendFailure::TooLarge)));
        for (look, became, held) in [
            (there, Became::Unknown, false),
            (there, Became::TakenBack, false),
            (draft(false, false), Became::NotSent, false),
            (refused, Became::Failed(SendFailure::TooLarge), false),
            // The draft is gone: Email held it, and nobody can have changed it since.
            (Look::Gone, Became::Unknown, true),
            (Look::Discarded, Became::Discarded, true),
            (Look::Sent, Became::Sent, true),
        ] {
            let send = held_send(&store).await;
            let ended = end(&store, &send.id, look, became, false, noon()).await;
            assert!(ended.expect("the act is written"), "{became:?}");
            let read = store.act(&send.id).await.expect("read").expect("there");
            assert_eq!(read.state, outcome(became, false).0, "{became:?}");
            assert_eq!(says_held(&read), held, "{look:?} {became:?}");
        }

        // An act that something else has ended is left as it is, payload and all.
        let send = held_send(&store).await;
        let sent = store
            .move_act(
                &send.id,
                &[ActState::Approved],
                ActState::Done,
                Some(SENT),
                noon(),
            )
            .await
            .expect("the act is moved");
        assert!(sent);
        let ended = end(&store, &send.id, there, Became::Unknown, false, noon()).await;
        assert!(!ended.expect("nothing is written"));
        let read = store.act(&send.id).await.expect("read").expect("there");
        assert!(says_held(&read));
        assert_eq!(
            stands(&store, &send.id).await,
            (ActState::Done, Some("Sent".to_owned()))
        );
        // One that is gone has nothing to take back.
        let gone = ActId("0c1d2e3f4a5b6c7d".to_owned());
        assert!(unhold(&store, &gone).await.expect("the store is read"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_left_send_whose_hold_came_off_says_only_that_its_draft_went() {
        let (store, server, dir) = synced("hold-off-sent").await;
        let late = after(600);
        // Email held the mail, the hold came off with the draft still there, and the watch
        // could tell nothing of the send.
        let send = held_send(&store).await;
        let unseen = draft(false, true);
        let ended = end(&store, &send.id, unseen, Became::Unknown, false, noon()).await;
        assert!(ended.expect("the act is written"));
        let failed = store.act(&send.id).await.expect("read").expect("there");
        assert_eq!(
            (failed.state, failed.note.as_deref()),
            (ActState::Failed, Some(UNFINISHED))
        );
        assert!(left(&failed, late));
        let (_, asked) = act_draft::written(&failed).expect("a proposal");
        assert!(!asked.held, "the hold is off");

        // The user then sent the draft from the composer, to the office and not to Lena. The
        // mail server files it as sent with the draft's `Message-ID`, and the store fetches it.
        let office = "office@ortizproperty.com";
        file_sent(&server, office, "Friday is out. Can we do Monday instead?").await;
        sync(&store).await;
        let settled = settle_left(&store, &failed, &asked, false, late).await;
        assert!(settled.expect("the act is written"));
        says_by_hand(&store, &send.id).await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_send_email_held_and_watched_until_its_mail_is_stored_says_sent() {
        let (store, server, dir) = synced("held-sent").await;
        let send = held_send(&store).await;
        // The hold ran out and the mail went as it was proposed: the draft's row is gone and
        // its sent copy is in the store.
        file_sent(&server, "lena@ortizproperty.com", "Friday works for me.").await;
        sync(&store).await;
        let rfc822 = Some(RFC822.to_owned());
        let written = watch(&store, &send.id, DRAFT, None, rfc822, false, noon())
            .await
            .expect("it writes");
        assert!(written);
        assert_eq!(
            stands(&store, &send.id).await,
            (ActState::Done, Some("Sent".to_owned()))
        );
        let sent = store.act(&send.id).await.expect("read").expect("there");
        assert!(says_held(&sent), "Email held it to the end");
        let card = act_draft::card(&sent).expect("a card");
        assert_eq!(card.status.as_deref(), Some("Sent"));
        let told = act_draft::told(&sent).expect("a line");
        assert!(told.ends_with("(sent)"), "{told}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn of_two_left_sends_of_one_draft_only_the_newest_is_looked_for() {
        let (store, dir) = store("two-left").await;
        let at = chat(&store).await;
        save(&store).await;
        let wrote = act(&store, &at, "draft", None, ActState::Done, None).await;
        let proposed = async |state: ActState, note: Option<&str>| {
            act(&store, &at, "send", Some(&wrote.id), state, note).await
        };
        // Nothing could be told of the first send. The draft was still there, so it was
        // proposed again: once turned down, and once with a yes that was never carried out.
        let older = proposed(ActState::Failed, Some(UNFINISHED)).await;
        let declined = proposed(ActState::Declined, Some(NOT_SENT)).await;
        let newer = proposed(ActState::Approved, None).await;
        let acts = store.chat_acts(&at.0).await.expect("the acts are read");
        let late = after(600);
        assert!(left(&older, late) && left(&newer, late));
        assert!(superseded(&acts, &older, DRAFT, late));
        assert!(!superseded(&acts, &newer, DRAFT, late), "the newest");
        assert!(!superseded(&acts, &declined, "0c1d2e3f4a5b6c7d", late));
        // While the newer one's page may still send, it says what becomes of the draft.
        assert!(!superseded(&acts, &older, DRAFT, after(5)));
        // One that was turned down stands in for nothing.
        assert!(!superseded(&acts[..3], &older, DRAFT, late));

        // The older one didn't send the draft, and says so without the store being searched.
        let (_, asked) = act_draft::written(&older).expect("a proposal");
        let ended = settle_left(&store, &older, &asked, true, late).await;
        assert!(ended.expect("the act is written"));
        assert_eq!(
            stands(&store, &older.id).await,
            (ActState::Undone, Some("Not sent".to_owned()))
        );
        let read = store.act(&older.id).await.expect("read").expect("there");
        let told = act_draft::told(&read).expect("a line");
        assert!(told.ends_with("(not sent)"), "{told}");
        // A page that read it before that writes nothing over it.
        let again = settle_left(&store, &older, &asked, true, late).await;
        assert!(!again.expect("nothing is written"));
        // The newest is looked for as any is, and stays as it is while no mail is stored.
        let (_, asked) = act_draft::written(&newer).expect("a proposal");
        let settled = settle_left(&store, &newer, &asked, false, late).await;
        assert!(!settled.expect("the store is read"));
        assert_eq!(stands(&store, &newer.id).await, (ActState::Approved, None));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
