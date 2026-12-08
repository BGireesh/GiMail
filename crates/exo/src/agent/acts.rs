//! Acts: what the agent did to this account's mail or calendar, and what it proposed.
//!
//! Every change the agent makes, and every change it asks the user to make, is an act: a row
//! in the account's store ([`exo_store::Act`]), tied to the chat and to the answer that made it.
//! A tool records one ([`record`]) and, for a change that can be taken back, makes the change
//! at once ([`apply`]). The chat draws a card for each act from the row alone ([`card`]), so
//! nothing on a card is the model's to write, move or hide, and a later turn is told what was
//! done in one line ([`told`]). A button on a card is a [`Press`], which the page carries out
//! (`press`).
//!
//! This file is what every kind of act shares. What differs by kind is in three domain
//! modules, and each plugs in the same way:
//!
//! - **Its tools** are in `tools/act_mail.rs`, `tools/act_draft.rs` or `tools/act_calendar.rs`:
//!   the table of their names and classes (`CLASSES`), how a run lists them (`specs`), the
//!   dispatch (`run`) and a step's line (`line`). The toolbox reads all four, so a new tool is
//!   added in its own module and nowhere else.
//! - **Its card and its line for later turns** are `card` and `told` in the same module, which
//!   [`card`] and [`told`] here call by the act's [`Kind`].
//! - **Its buttons** are carried out in `press/mail.rs`, `press/draft.rs` or
//!   `press/calendar.rs`, which the page calls once the press has moved the act's state.
//!
//! A tool that changes threads does it in this order: read what the threads are like now
//! ([`before`]), record the act as [`ActState::Doing`] with that in its payload, make the change
//! ([`apply`]), and move the act on ([`settle`]). `star_threads` in `tools/act_mail.rs` is the
//! worked example.
//!
//! Nothing of an act is logged: its payload is the user's mail and what the agent wrote.

use std::sync::{Arc, OnceLock};

use exo_store::{
    Act, ActId, ActState, ChatId, MessageDetail, Mutation, NewAct, ReminderStatus, Store,
    ThreadDetail, ThreadId, labels,
};
use jiff::Timestamp;
use serde_json::Value;

use super::tools::{self, Toolbox, act_calendar, act_draft, act_mail};

/// The most threads one act changes.
pub(crate) const MAX_THREADS: usize = 500;

/// What a tool is answered with when its run has no chat to record an act in.
const NO_RUN: &str = "Email couldn't record that, so nothing was changed. Try again.";
/// What a tool is answered with when the store took no act: the chat was deleted meanwhile, or
/// the act was too large to keep.
const NOT_RECORDED: &str =
    "Email couldn't record that, so nothing was changed. The chat may have been deleted.";
/// What a tool is answered with when the change itself couldn't be made.
const NOT_APPLIED: &str = "Email couldn't make that change just now. Try again.";
/// What a tool is answered with when a thread went away between its being read and changed.
const WENT_AWAY: &str =
    "One of those threads isn't stored any more, so nothing was changed. Search again.";

/// What an act does. Stored as a word ([`Kind::as_str`]), so an act made by a later Email that
/// this one doesn't know reads as no kind at all and draws no card.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    /// Starred threads, or unstarred them.
    Star,
    /// Marked threads read, or unread.
    Read,
    /// Marked threads done, or not done.
    Done,
    /// Put a label on threads, or took one off.
    Label,
    /// Snoozed threads.
    Snooze,
    /// Added a note to a thread.
    Note,
    /// Wrote a draft.
    Draft,
    /// Proposed sending a draft.
    Send,
    /// Proposed moving threads to Trash.
    Trash,
    /// Proposed answering an invitation.
    Rsvp,
    /// Proposed a new event.
    EventCreate,
    /// Proposed changing an event.
    EventChange,
    /// Proposed deleting an event.
    EventDelete,
}

/// Which of the three domain modules a kind of act belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Domain {
    /// `tools/act_mail.rs` and `press/mail.rs`: changes to threads, notes and Trash.
    Mail,
    /// `tools/act_draft.rs` and `press/draft.rs`: drafts and sending them.
    Draft,
    /// `tools/act_calendar.rs` and `press/calendar.rs`: events and invitations.
    Calendar,
}

impl Kind {
    /// How it is stored.
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Star => "star",
            Self::Read => "read",
            Self::Done => "done",
            Self::Label => "label",
            Self::Snooze => "snooze",
            Self::Note => "note",
            Self::Draft => "draft",
            Self::Send => "send",
            Self::Trash => "trash",
            Self::Rsvp => "rsvp",
            Self::EventCreate => "event_create",
            Self::EventChange => "event_change",
            Self::EventDelete => "event_delete",
        }
    }

    /// The kind stored as `stored`, if this Email knows it.
    pub(crate) fn parse(stored: &str) -> Option<Self> {
        Some(match stored {
            "star" => Self::Star,
            "read" => Self::Read,
            "done" => Self::Done,
            "label" => Self::Label,
            "snooze" => Self::Snooze,
            "note" => Self::Note,
            "draft" => Self::Draft,
            "send" => Self::Send,
            "trash" => Self::Trash,
            "rsvp" => Self::Rsvp,
            "event_create" => Self::EventCreate,
            "event_change" => Self::EventChange,
            "event_delete" => Self::EventDelete,
            _ => return None,
        })
    }

    /// The domain module that has its tools, its card and its buttons.
    pub(crate) fn domain(self) -> Domain {
        match self {
            Self::Star | Self::Read | Self::Done | Self::Label | Self::Snooze | Self::Note => {
                Domain::Mail
            }
            Self::Trash => Domain::Mail,
            Self::Draft | Self::Send => Domain::Draft,
            Self::Rsvp | Self::EventCreate | Self::EventChange | Self::EventDelete => {
                Domain::Calendar
            }
        }
    }
}

/// A button on an act's card.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Press {
    /// Take back a change that was made.
    Undo,
    /// Say yes to a proposal, which carries it out.
    Approve,
    /// Say no to a proposal.
    Decline,
    /// Open what a proposal would send or change, to edit it first.
    Edit,
    /// Open what an act made.
    Open,
    /// Throw away what an act made.
    Discard,
}

impl Press {
    /// Its name among the view's buttons, as in `act-0-undo`.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Undo => "undo",
            Self::Approve => "approve",
            Self::Decline => "decline",
            Self::Edit => "edit",
            Self::Open => "open",
            Self::Discard => "discard",
        }
    }
}

/// How a card's button is drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Tone {
    /// A small secondary button, as `Try again` is.
    Plain,
    /// Filled with the accent: the button that carries a proposal out.
    Primary,
    /// In the destructive colour: a button that can't be taken back.
    Danger,
}

/// One button of an act's card.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ActButton {
    /// What pressing it does.
    pub press: Press,
    /// What it says. Email's own words, never the model's.
    pub label: String,
    /// How it is drawn.
    pub tone: Tone,
}

/// An act's card, as the chat draws it. Every word on it is Email's own or read from the act's
/// payload: the model can't write on one.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct ActCard {
    /// The act.
    pub id: ActId,
    /// What was done or is proposed, like `Starred 3 threads` or `Send this reply?`.
    pub title: String,
    /// Details under the title, one to a line: subjects, recipients, an event's time. On a
    /// card that asks for a yes ([`ActCard::asks`]) each is drawn whole, wrapped over as many
    /// rows as it needs, so such a card has one item to a line and cuts none. On any other
    /// card each is cut to one row where it is drawn.
    pub lines: Vec<String>,
    /// A preview in plain text, such as a mail's whole body. Drawn in a box of its own, never
    /// as markdown and never with links.
    pub body: Option<String>,
    /// Where the act stands, when that isn't plain from its title: `Undone`, `Sent`,
    /// `Failed: …`, `May not have finished`.
    pub status: Option<String>,
    /// Its buttons, left to right.
    pub buttons: Vec<ActButton>,
}

impl ActCard {
    /// Whether the card asks for a yes: it has the button that carries a proposal out. Such a
    /// card shows its title, its lines and its preview whole, since the user decides on
    /// exactly what it shows. Its buttons aren't drawn while the chat's run is still under
    /// way (`chat::hold`), and it is one that asks all the same.
    pub(crate) fn asks(&self) -> bool {
        self.buttons
            .iter()
            .any(|button| button.press == Press::Approve)
    }
}

/// Shows how long each part is and which buttons it has, and none of its words: a card's lines
/// and body are the user's mail.
impl std::fmt::Debug for ActCard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let buttons: Vec<&str> = self
            .buttons
            .iter()
            .map(|button| button.press.name())
            .collect();
        f.debug_struct("ActCard")
            .field("title", &self.title.chars().count())
            .field("lines", &self.lines.len())
            .field("body", &self.body.as_ref().map(|body| body.chars().count()))
            .field("status", &self.status.is_some())
            .field("buttons", &buttons)
            .finish_non_exhaustive()
    }
}

/// Which chat and which answer a run's acts belong to. The toolbox is made before either
/// exists, so the run's task fills this in once they are in the store and before the run
/// starts ([`RunRef::set`]). Cloning it gives the same one.
#[derive(Clone, Default)]
pub(crate) struct RunRef(Arc<OnceLock<(ChatId, String)>>);

impl RunRef {
    /// Says that the run is in `chat` and writes the answer with the id `message`. The first
    /// call is kept: a run has one answer.
    pub(crate) fn set(&self, chat: ChatId, message: String) {
        let _ = self.0.set((chat, message));
    }

    /// The run's chat and its answer's id, once the run has them.
    pub(crate) fn get(&self) -> Option<&(ChatId, String)> {
        self.0.get()
    }
}

/// What one thread is like, read from the store: what a change records before it is made, and
/// what taking a change back compares the thread with.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Before {
    /// The thread.
    pub thread: ThreadId,
    /// Every label id on its messages.
    pub labels: Vec<String>,
    /// Whether it is done: out of the inbox.
    pub done: bool,
    /// Whether one of its messages is starred.
    pub starred: bool,
    /// Whether it shows as unread: one of its messages is, or a reminder brought it back and
    /// it hasn't been read since.
    pub unread: bool,
    /// Whether it is in Trash, which means every one of its messages is.
    pub trashed: bool,
    /// Whether it is muted.
    pub muted: bool,
    /// Its reminder, when it has one.
    pub reminder: Option<ReminderStatus>,
}

/// Shows the thread's flags and how many labels it has, and neither their names nor who a
/// reminder is about.
impl std::fmt::Debug for Before {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Before")
            .field("thread", &self.thread.as_str().len())
            .field("labels", &self.labels.len())
            .field("done", &self.done)
            .field("starred", &self.starred)
            .field("unread", &self.unread)
            .field("trashed", &self.trashed)
            .field("muted", &self.muted)
            .field("reminder", &self.reminder.is_some())
            .finish()
    }
}

impl Before {
    /// What the thread the store has as `detail` is like.
    ///
    /// The store gives no thread's row by its id, so whether a thread is done or in Trash is
    /// worked out here from its messages' labels, by the store's own rules (`exo-store`'s
    /// `ThreadView::is_trashed` and `is_done`). Two things the store knows can't be told from
    /// here, and both err the same way in a rare case: a draft written in another mail program
    /// counts as one of the thread's messages, and a failed draft counts however old it is.
    fn of(detail: &ThreadDetail) -> Self {
        let has = |label: &str| detail.labels.iter().any(|id| id == label);
        let returned_unread = matches!(
            detail.reminder,
            Some(ReminderStatus::Returned { unread: true, .. })
        );
        Self {
            thread: detail.id.clone(),
            labels: detail.labels.clone(),
            done: is_done(detail),
            starred: has(labels::STARRED),
            unread: has(labels::UNREAD) || returned_unread,
            trashed: all_in(detail, labels::TRASH),
            muted: detail.muted,
            reminder: detail.reminder.clone(),
        }
    }
}

/// Whether `detail` has messages and every one of them has `label`.
fn all_in(detail: &ThreadDetail, label: &str) -> bool {
    !detail.messages.is_empty()
        && detail
            .messages
            .iter()
            .all(|message| message.has_label(label))
}

/// Whether the thread is done, which is to say not in the inbox. A thread wholly in Spam or
/// Trash is only there, and a muted one is out of the inbox whatever its labels say. A thread
/// that is only a draft being written, and one with a draft that failed to send, are shown in
/// the inbox though no message of theirs has its label.
fn is_done(detail: &ThreadDetail) -> bool {
    if detail.messages.is_empty() {
        return false;
    }
    if all_in(detail, labels::SPAM) || all_in(detail, labels::TRASH) || detail.muted {
        return true;
    }
    let draft_only = detail.messages.iter().all(MessageDetail::is_draft);
    let sending = detail
        .messages
        .first()
        .is_some_and(|message| message.scheduled.is_some());
    let failed = detail
        .messages
        .iter()
        .any(|message| message.failure.is_some());
    if (draft_only && !sending) || failed {
        return false;
    }
    !detail.labels.iter().any(|id| id == labels::INBOX)
}

/// What the thread `thread` is like now, or `None` when the store doesn't have it.
async fn one(store: &Store, thread: &ThreadId) -> Result<Option<Before>, String> {
    match store.thread_headers(thread).await {
        Ok(detail) => Ok(detail.as_ref().map(Before::of)),
        // The error may quote what it was reading, so it is dropped.
        Err(_) => Err(tools::STORE_FAILED.to_owned()),
    }
}

/// What each of `threads` is like, in their order, before a change is made to them. It fails
/// with a sentence when the store can't be read, and when it doesn't have one of them, which
/// the sentence names.
pub(crate) async fn before(store: &Store, threads: &[ThreadId]) -> Result<Vec<Before>, String> {
    let mut read = Vec::with_capacity(threads.len());
    for thread in threads {
        match one(store, thread).await? {
            Some(found) => read.push(found),
            None => return Err(tools::not_stored(thread.as_str())),
        }
    }
    Ok(read)
}

/// What each of `threads` that the store still has is like now, in their order: what taking a
/// change back compares with what the change did. A thread that is gone is left out, since
/// nothing can be taken back on it.
pub(crate) async fn present(store: &Store, threads: &[ThreadId]) -> Result<Vec<Before>, String> {
    let mut read = Vec::with_capacity(threads.len());
    for thread in threads {
        read.extend(one(store, thread).await?);
    }
    Ok(read)
}

/// Makes `mutation` to `threads` in the account's store, and wakes the loop that sends the
/// store's changes to the mail server, as a change the user makes does.
///
/// The change runs in a task of its own, which this waits for. A tool call can be dropped at
/// any await, by `Stop` or by its time limit, and a change that is one write must not be cut
/// short by that: once started it finishes and is sent, whether or not anyone is still waiting
/// to hear so.
pub(crate) async fn apply(
    toolbox: &Toolbox,
    threads: &[ThreadId],
    mutation: Mutation,
) -> Result<(), String> {
    if threads.is_empty() {
        return Ok(());
    }
    let (toolbox, threads) = (toolbox.clone(), threads.to_vec());
    let applying = tokio::spawn(async move {
        match toolbox.store().apply(&threads, mutation).await {
            Ok(_) => {
                toolbox.wake();
                Ok(())
            }
            Err(exo_store::Error::UnknownThread(_)) => Err(WENT_AWAY.to_owned()),
            // The error may name a thread or a label, so it is dropped.
            Err(_) => Err(NOT_APPLIED.to_owned()),
        }
    });
    applying
        .await
        .unwrap_or_else(|_| Err(NOT_APPLIED.to_owned()))
}

/// Records an act of `kind` for this run, in `state`, with `payload`. It fails with a sentence
/// when the run has no chat yet, which a run that calls tools always has, and when the store
/// takes no act: the chat or its answer is gone, the payload is over the store's cap, or the
/// store couldn't be written.
pub(crate) async fn record(
    toolbox: &Toolbox,
    kind: Kind,
    state: ActState,
    payload: Value,
) -> Result<Act, String> {
    let Some((chat, message)) = toolbox.run_ref().get() else {
        return Err(NO_RUN.to_owned());
    };
    let new = NewAct {
        chat: chat.clone(),
        message: message.clone(),
        kind: kind.as_str().to_owned(),
        state,
        payload,
    };
    match toolbox.store().add_act(new, toolbox.now()).await {
        Ok(Some(act)) => Ok(act),
        Ok(None) => Err(NOT_RECORDED.to_owned()),
        Err(_) => Err(tools::STORE_FAILED.to_owned()),
    }
}

/// Moves the act `act`, which this run recorded as [`ActState::Doing`], to where `applied`
/// says its change ended: [`ActState::Done`], or [`ActState::Failed`] with the sentence that
/// says why. An act the user has pressed `Undo` on meanwhile is left as that made it. When the
/// store can't be written the act stays `Doing`, and its card says it may not have finished.
pub(crate) async fn settle(toolbox: &Toolbox, act: &ActId, applied: &Result<(), String>) {
    let (to, note) = match applied {
        Ok(()) => (ActState::Done, None),
        Err(why) => (ActState::Failed, Some(why.as_str())),
    };
    let moved = toolbox
        .store()
        .move_act(act, &[ActState::Doing], to, note, toolbox.now())
        .await;
    if moved.is_err() {
        log::warn!("agent: how an act ended couldn't be written to the store");
    }
}

/// The card for `act` as it reads at `now`, from its domain module. `None` for an act of a
/// kind this Email doesn't know, or whose payload its domain can't read: such an act draws
/// nothing.
///
/// Only a proposal to change the calendar reads the time: its card says that its press is
/// under way for a while after the yes and no longer (`act_calendar::YES_SHOWS`).
pub(crate) fn card_at(act: &Act, now: Timestamp) -> Option<ActCard> {
    match Kind::parse(&act.kind)?.domain() {
        Domain::Mail => act_mail::card(act),
        Domain::Draft => act_draft::card(act),
        Domain::Calendar => act_calendar::card(act, now),
    }
}

/// The line a turn that starts at `now` is given about `act`, from its domain module: `Email
/// did: Starred 3 threads.`, or what was proposed and what the user decided. `None` for an act
/// there is nothing to tell of. Only a proposal to change the calendar reads the time, as for
/// its card ([`card_at`]).
pub(crate) fn told_at(act: &Act, now: Timestamp) -> Option<String> {
    match Kind::parse(&act.kind)?.domain() {
        Domain::Mail => act_mail::told(act),
        Domain::Draft => act_draft::told(act),
        Domain::Calendar => act_calendar::told(act, now),
    }
}

/// The moment the tests that give no time read `act` at: when it was last decided, or when it
/// was made if it never was. A press that is under way is then as young as it can be.
#[cfg(test)]
fn as_decided(act: &Act) -> Timestamp {
    act.decided.unwrap_or(act.created)
}

/// The card for `act` as it read the moment it was last decided ([`card_at`]), for the tests
/// of what doesn't change with time.
#[cfg(test)]
pub(crate) fn card(act: &Act) -> Option<ActCard> {
    card_at(act, as_decided(act))
}

/// The line a later turn is given about `act`, as it read the moment it was last decided
/// ([`told_at`]), for the tests of what doesn't change with time.
#[cfg(test)]
pub(crate) fn told(act: &Act) -> Option<String> {
    told_at(act, as_decided(act))
}

#[cfg(test)]
mod tests {
    use exo_store::{Body, Contact};
    use jiff::Timestamp;

    use super::*;

    /// A message with `labels`, sent by Lena Ortiz.
    fn message(id: &str, labels: &[&str]) -> MessageDetail {
        MessageDetail {
            id: id.to_owned(),
            labels: labels.iter().map(|label| (*label).to_owned()).collect(),
            date: "2026-12-01T14:05:00Z".parse::<Timestamp>().expect("a time"),
            from: Some(Contact {
                name: Some("Lena Ortiz".to_owned()),
                email: "lena@ortizproperty.com".to_owned(),
                is_me: false,
            }),
            to: Vec::new(),
            cc: Vec::new(),
            bcc: Vec::new(),
            reply_to: Vec::new(),
            subject: "Re: lease renewal".to_owned(),
            snippet: "Can you confirm the new term by Friday?".to_owned(),
            rfc822_id: None,
            in_reply_to: None,
            references: Vec::new(),
            list_id: None,
            list_unsubscribe: None,
            list_unsubscribe_post: None,
            headers: Vec::new(),
            body: Body::default(),
            attachments: Vec::new(),
            failure: None,
            scheduled: None,
            sending: false,
        }
    }

    /// A thread of `messages`, with every label of theirs.
    fn thread(messages: Vec<MessageDetail>) -> ThreadDetail {
        let mut labels: Vec<String> = messages
            .iter()
            .flat_map(|message| message.labels.clone())
            .collect();
        labels.sort();
        labels.dedup();
        ThreadDetail {
            id: ThreadId::new("18c3b07d5e1a9c42"),
            subject: "lease renewal".to_owned(),
            labels,
            muted: false,
            reminder: None,
            messages,
        }
    }

    #[test]
    fn a_kind_is_stored_as_a_word_and_read_back() {
        let kinds = [
            (Kind::Star, "star", Domain::Mail),
            (Kind::Read, "read", Domain::Mail),
            (Kind::Done, "done", Domain::Mail),
            (Kind::Label, "label", Domain::Mail),
            (Kind::Snooze, "snooze", Domain::Mail),
            (Kind::Note, "note", Domain::Mail),
            (Kind::Draft, "draft", Domain::Draft),
            (Kind::Send, "send", Domain::Draft),
            (Kind::Trash, "trash", Domain::Mail),
            (Kind::Rsvp, "rsvp", Domain::Calendar),
            (Kind::EventCreate, "event_create", Domain::Calendar),
            (Kind::EventChange, "event_change", Domain::Calendar),
            (Kind::EventDelete, "event_delete", Domain::Calendar),
        ];
        for (kind, word, domain) in kinds {
            assert_eq!(kind.as_str(), word);
            assert_eq!(Kind::parse(word), Some(kind));
            assert_eq!(kind.domain(), domain, "{word}");
        }
        // A kind a later Email made up, and one that only looks like a known one.
        for unknown in ["", "archive", "Star", "star ", "event"] {
            assert_eq!(Kind::parse(unknown), None, "{unknown:?}");
        }
    }

    #[test]
    fn a_thread_s_flags_are_read_from_its_labels() {
        let inbox = Before::of(&thread(vec![
            message("m1", &["INBOX"]),
            message("m2", &["INBOX", "UNREAD", "STARRED"]),
        ]));
        assert!(inbox.starred && inbox.unread);
        assert!(!inbox.done && !inbox.trashed && !inbox.muted);
        assert_eq!(inbox.labels, ["INBOX", "STARRED", "UNREAD"]);

        let archived = Before::of(&thread(vec![message("m1", &["Label_7"])]));
        assert!(archived.done && !archived.starred && !archived.unread && !archived.trashed);

        // One older message in Trash leaves the thread where its other message is.
        let partly = Before::of(&thread(vec![
            message("m1", &["TRASH"]),
            message("m2", &["INBOX"]),
        ]));
        assert!(!partly.trashed && !partly.done);
        let trashed = Before::of(&thread(vec![
            message("m1", &["TRASH"]),
            message("m2", &["TRASH", "UNREAD"]),
        ]));
        assert!(trashed.trashed && trashed.done && trashed.unread);

        // Muted is out of the inbox whatever its labels say.
        let mut muted = thread(vec![message("m1", &["INBOX"])]);
        muted.muted = true;
        assert!(Before::of(&muted).done);

        // A new message being written is shown in the inbox, and so is a draft that failed.
        let draft = Before::of(&thread(vec![message("m1", &["DRAFT"])]));
        assert!(!draft.done);
        let mut failed = message("m2", &["DRAFT"]);
        failed.failure = Some(exo_store::SendFailure::Other);
        let unsent = Before::of(&thread(vec![message("m1", &["Label_7"]), failed]));
        assert!(!unsent.done);

        // A reminder that brought the thread back unread shows it as unread.
        let mut returned = thread(vec![message("m1", &["INBOX"])]);
        returned.reminder = Some(ReminderStatus::Returned {
            at: "2026-12-07T14:00:00Z".parse().expect("a time"),
            unread: true,
        });
        assert!(Before::of(&returned).unread);
    }

    #[test]
    fn debug_shows_lengths_and_none_of_the_words() {
        let card = ActCard {
            id: ActId("4f8a1c2b9d3e7a60".to_owned()),
            title: "Send this reply?".to_owned(),
            lines: vec!["To: lena@ortizproperty.com".to_owned()],
            body: Some("Friday works for the lease.".to_owned()),
            status: Some("Not sent".to_owned()),
            buttons: vec![ActButton {
                press: Press::Undo,
                label: "Undo".to_owned(),
                tone: Tone::Plain,
            }],
        };
        let mut labelled = thread(vec![message("m1", &["INBOX", "Label_lease"])]);
        labelled.reminder = Some(ReminderStatus::Aborted {
            by: Contact {
                name: Some("Lena Ortiz".to_owned()),
                email: "lena@ortizproperty.com".to_owned(),
                is_me: false,
            },
        });
        let shown = format!("{card:?} {:?}", Before::of(&labelled));
        for word in [
            "lena", "Lena", "lease", "Friday", "reply", "Not sent", "18c3",
        ] {
            assert!(!shown.contains(word), "{word} in {shown}");
        }
        assert!(shown.contains("undo"), "{shown}");
    }
}
