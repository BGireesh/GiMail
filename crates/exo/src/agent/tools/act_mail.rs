//! The tools that change mail, and the cards of what they did.
//!
//! This is one of the three domain modules the toolbox reads (`tools/mod.rs` says how they
//! plug in). It has `star_threads`, `mark_read`, `mark_done`, `label_threads`,
//! `snooze_threads`, `add_note` and `propose_trash`, each in the same five places:
//!
//! 1. a row in [`CLASSES`], and in [`GMAIL_ONLY`] when only Gmail can carry it out;
//! 2. its listing in [`specs`];
//! 3. an arm in [`run`], which calls the function that carries it out;
//! 4. an arm in [`line`], for its line among an answer's steps;
//! 5. an arm in [`card`] and in [`told`], by the [`Kind`] of the act it records.
//!
//! Its cards' buttons are carried out in `agent/press/mail.rs`, which asks this module what a
//! press should do ([`undoing`], [`approve`], [`discarding`]) and only makes the changes.
//!
//! The five tools that change threads and can be taken back (star, read, done, label, snooze)
//! share one path, [`change`]: read the arguments strictly ([`Args::threads`] refuses an id the
//! store doesn't have, before anything is recorded), read what the threads are like
//! ([`acts::before`]), record the act as [`ActState::Doing`] with that in its payload
//! ([`acts::record`]), make the change ([`acts::apply`]), move the act on ([`acts::settle`]),
//! and answer with the act's id and one sentence of Email's own. A call that names more than
//! [`PROPOSE_OVER`] threads changes nothing: it records the same kind of act as
//! [`ActState::Proposed`], and the user carries it out from the card, or doesn't.
//! `propose_trash` only ever proposes.
//!
//! An act's payload is what its card, its line for later turns and its buttons all read, so it
//! holds what each needs and nothing the model wrote but a new label's name and a note's text.

use exo_ai::agent::ToolSpec;
use exo_store::{
    Act, ActState, Label, LabelKind, Mutation, ReminderStatus, SaveNote, Store, ThreadDetail,
    ThreadId, labels,
};
use jiff::{SignedDuration, Timestamp};
use serde_json::{Value, json};

use super::{
    Args, Class, Found, LONGEST_ID, Outcome, STORE_FAILED, Toolbox, clean, not_stored, one_line,
    parse_date, parse_time, quotable, reorders, schema, store_failed, with_outcome,
};
use crate::agent::acts::{self, ActButton, ActCard, Before, Kind, Press, Tone};

/// This module's tools and their classes, in the order they are listed.
pub(super) const CLASSES: &[(&str, Class)] = &[
    ("star_threads", Class::Reversible),
    ("mark_read", Class::Reversible),
    ("mark_done", Class::Reversible),
    ("label_threads", Class::Reversible),
    ("snooze_threads", Class::Reversible),
    ("add_note", Class::Reversible),
    ("propose_trash", Class::NeedsYes),
];

/// The tools here that only a Gmail account can carry out, which the toolbox leaves out for
/// any other: an Outlook account has folders and categories where Gmail has labels.
pub(super) const GMAIL_ONLY: &[&str] = &["label_threads"];

/// The most threads a tool changes at once. A call that names more is recorded as a proposal.
pub(crate) const PROPOSE_OVER: usize = 25;
/// The most characters of a label's name.
const MAX_LABEL: usize = 100;
/// The most characters of a note.
const MAX_NOTE: usize = 4_000;
/// How many subjects the card of a proposal to change many threads lists.
const SHOWN_SUBJECTS: usize = 5;
/// How many threads the card of a proposal to trash lists.
const SHOWN_TRASH: usize = 10;
/// The most characters of a sender or a subject on a proposal's card.
const LINE_PART: usize = 80;
/// The most characters of a thread's subject in a note's card.
const NOTE_SUBJECT: usize = 60;
/// The hour a thread snoozed until a date comes back at, which is the hour the app's own
/// Remind me uses for a day without a time.
const SNOOZE_HOUR: i8 = 8;
/// How far ahead a snooze may be: two years, in hours.
const FARTHEST_HOURS: i64 = 24 * 731;

/// What an act's card says of a change that was recorded and never moved on.
const UNFINISHED: &str = "May not have finished";
/// What an act's card says of a change that was taken back, when its note says no more.
const UNDONE: &str = "Undone";
/// What an act's card says of a proposal the user said no to, when its note says no more.
const NOT_DONE: &str = "Not done";
/// What a note's card says once the note was deleted from it.
const NOTE_DELETED: &str = "Note deleted";
/// What a note's card says when the note isn't the agent's words any more.
const NOTE_CHANGED: &str = "The note was changed since, so it was kept.";
/// How every answer to a call that only proposed ends.
const DECIDES: &str = "Nothing has happened yet: the user decides on the card.";
/// What approving a proposal is refused with when its threads aren't what was proposed.
const CHANGED: &str = "These changed after it was proposed. Ask again.";
/// What a press is refused with when its act's payload can't be read.
const UNREADABLE: &str = "Email couldn't read what this was, so nothing was changed.";
/// What a call is refused with when a label has to be made and the mail server can't be reached.
const OFFLINE_LABEL: &str = "Email is offline, so it can't make that label. Use a label that exists, or try again when it is back online.";
/// What a call is refused with when the mail server wouldn't make a label.
const LABEL_REFUSED: &str =
    "The mail server wouldn't make a label with that name. Use another name.";
/// What a call is refused with when the note couldn't be written.
const NOTE_FAILED: &str = "Email couldn't save that note just now. Try again.";
/// What `until` is refused with when it isn't a date or a date and a time.
const BAD_UNTIL: &str = "\"until\" is required and must be a date like 2026-12-11 or a date and time like 2026-12-11T15:30, in the user's own time zone.";

/// This module's tools, as a run lists them. The toolbox drops the ones it doesn't offer, so
/// every tool is listed here whatever the account or the device's setting. `toolbox` is for a
/// description that depends on the account, which none of these does.
pub(super) fn specs(_toolbox: &Toolbox) -> Vec<ToolSpec> {
    let ids = json!({
        "type": "array",
        "items": { "type": "string" },
        "description": "The `id` of each thread to change, as a search or a thread gave it. From 1 to 500.",
    });
    vec![
        ToolSpec {
            name: "star_threads",
            description: "Stars threads, or with `starred` false takes their stars off. It is done at once and shown to the user with an Undo button. Give only ids a search or a thread gave you."
                .to_owned(),
            schema: schema(
                json!({
                    "thread_ids": ids,
                    "starred": { "type": "boolean", "description": "True to star, which is what leaving it out does. False to unstar." },
                }),
                &["thread_ids"],
            ),
        },
        ToolSpec {
            name: "mark_read",
            description: "Marks threads read, or with `read` false marks them unread. It is done at once and shown to the user with an Undo button. Give only ids a search or a thread gave you."
                .to_owned(),
            schema: schema(
                json!({
                    "thread_ids": ids,
                    "read": { "type": "boolean", "description": "True to mark read, which is what leaving it out does. False to mark unread." },
                }),
                &["thread_ids"],
            ),
        },
        ToolSpec {
            name: "mark_done",
            description: "Marks threads done, which moves them out of the inbox, or with `done` false moves them back into it. It is done at once and shown to the user with an Undo button. With more than 25 threads nothing is done: the user is asked on a card instead."
                .to_owned(),
            schema: schema(
                json!({
                    "thread_ids": ids,
                    "done": { "type": "boolean", "description": "True to mark done, which is what leaving it out does. False to move back to the inbox." },
                }),
                &["thread_ids"],
            ),
        },
        ToolSpec {
            name: "label_threads",
            description: "Puts one of the user's labels on threads, or with `remove` true takes it off. Give the label's name as list_labels gives it. A label that doesn't exist yet is made, unless it is being removed. It is done at once and shown to the user with an Undo button. With more than 25 threads nothing is done: the user is asked on a card instead."
                .to_owned(),
            schema: schema(
                json!({
                    "thread_ids": ids,
                    "label": { "type": "string", "description": "The label's name, at most 100 characters. Never Inbox, Trash, Spam, Sent, Drafts, Starred, Unread or a category: other tools change those." },
                    "remove": { "type": "boolean", "description": "True to take the label off. Leaving it out, or false, puts it on." },
                }),
                &["thread_ids", "label"],
            ),
        },
        ToolSpec {
            name: "snooze_threads",
            description: "Snoozes threads: they leave the inbox and come back at `until`. It is done at once and shown to the user with an Undo button. With more than 25 threads nothing is done: the user is asked on a card instead."
                .to_owned(),
            schema: schema(
                json!({
                    "thread_ids": ids,
                    "until": { "type": "string", "description": "When they come back, in the user's own time zone: a date like 2026-12-11, which means 8:00 that morning, or a date and time like 2026-12-11T15:30. It must be in the future and within two years." },
                }),
                &["thread_ids", "until"],
            ),
        },
        ToolSpec {
            name: "add_note",
            description: "Adds a note of the user's own to a thread. Notes stay on this device and are never sent to anyone. It is done at once and shown to the user with a Delete note button."
                .to_owned(),
            schema: schema(
                json!({
                    "thread_id": { "type": "string", "description": "The thread's `id`, as a search or a thread gave it." },
                    "text": { "type": "string", "description": "The note, in plain text, at most 4,000 characters." },
                }),
                &["thread_id", "text"],
            ),
        },
        ToolSpec {
            name: "propose_trash",
            description: "Proposes moving threads to Trash. Nothing is moved: the user is shown the threads on a card and decides there. Never say they were moved."
                .to_owned(),
            schema: schema(json!({ "thread_ids": ids }), &["thread_ids"]),
        },
    ]
}

/// Runs the tool named `name`, or is `None` when it isn't one of this module's.
pub(super) async fn run(toolbox: &Toolbox, name: &str, arguments: &Value) -> Option<Outcome> {
    Some(match name {
        "star_threads" => set_flag(toolbox, Flag::Star, "starred", arguments).await,
        "mark_read" => set_flag(toolbox, Flag::Read, "read", arguments).await,
        "mark_done" => mark_done(toolbox, arguments).await,
        "label_threads" => label_threads(toolbox, arguments).await,
        "snooze_threads" => snooze_threads(toolbox, arguments).await,
        "add_note" => add_note(toolbox, arguments).await,
        "propose_trash" => propose_trash(toolbox, arguments).await,
        _ => return None,
    })
}

/// The line of a call to `tool` among an answer's steps, or `None` when the tool isn't one of
/// this module's: `Starred 3 threads` while it is under way and after, `Proposed to star 40
/// threads` for a call that only proposes, and `Tried to star 3 threads · failed` when it
/// couldn't be done. Only how many threads were named is said, which is read from `arguments`,
/// so nothing of the mail, of a label's name or of a note is in it.
pub(super) fn line(tool: &str, arguments: &Value, outcome: Option<(bool, &str)>) -> Option<String> {
    let failed = matches!(outcome, Some((false, _)));
    if tool == "add_note" {
        let did = if failed {
            "Tried to add a note"
        } else {
            "Added a note"
        };
        return Some(with_outcome(did.to_owned(), outcome));
    }
    let what = What::of_call(tool, arguments)?;
    let mut named: Vec<&str> = arguments
        .get("thread_ids")
        .and_then(Value::as_array)
        .map(|ids| ids.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    named.sort_unstable();
    named.dedup();
    let proposes = matches!(what, What::Trash) || named.len() > PROPOSE_OVER;
    let did = if failed {
        format!("Tried to {}", what.to_do(named.len()))
    } else if proposes {
        format!("Proposed to {}", what.to_do(named.len()))
    } else {
        what.did(named.len())
    };
    Some(with_outcome(did, outcome))
}

/// A yes or no of a thread that a tool here sets: its star, or whether it is read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Flag {
    /// Whether the thread is starred.
    Star,
    /// Whether the thread is read.
    Read,
}

impl Flag {
    /// Whether it is set on the thread `thread` was read from.
    fn of(self, thread: &Before) -> bool {
        match self {
            Self::Star => thread.starred,
            Self::Read => !thread.unread,
        }
    }

    /// The change to the store that sets it to `to`.
    fn mutation(self, to: bool) -> Mutation {
        match (self, to) {
            (Self::Star, true) => Mutation::Star,
            (Self::Star, false) => Mutation::Unstar,
            (Self::Read, true) => Mutation::MarkRead,
            (Self::Read, false) => Mutation::MarkUnread,
        }
    }
}

/// What an act does to its threads. It has no `Debug`: a label's name is the user's.
enum What {
    /// Sets a flag to the value given.
    Flag(Flag, bool),
    /// Marks them done, or with `false` moves them back to the inbox.
    Done(bool),
    /// Puts a label on them, or takes it off.
    Label {
        /// The label's id. `None` for a label that is still to be made, which only a proposal
        /// has, and a step's line, which doesn't say which label.
        id: Option<String>,
        /// The label's name, on one line. Empty in a step's line.
        name: String,
        /// Whether the label is taken off.
        remove: bool,
        /// Whether the act made the label, or will when it is approved.
        created: bool,
    },
    /// Snoozes them.
    Snooze {
        /// When they come back.
        at: Timestamp,
        /// That time in the account's zone, as the card says it. Empty in a step's line.
        when: String,
    },
    /// Moves them to Trash.
    Trash,
}

impl What {
    /// What a call to `tool` with `arguments` asks for, as far as a step's line says it, or
    /// `None` when the tool changes no threads.
    fn of_call(tool: &str, arguments: &Value) -> Option<Self> {
        let flag = |name: &str, default: bool| {
            arguments
                .get(name)
                .and_then(Value::as_bool)
                .unwrap_or(default)
        };
        Some(match tool {
            "star_threads" => Self::Flag(Flag::Star, flag("starred", true)),
            "mark_read" => Self::Flag(Flag::Read, flag("read", true)),
            "mark_done" => Self::Done(flag("done", true)),
            "label_threads" => Self::Label {
                id: None,
                name: String::new(),
                remove: flag("remove", false),
                created: false,
            },
            "snooze_threads" => Self::Snooze {
                at: Timestamp::UNIX_EPOCH,
                when: String::new(),
            },
            "propose_trash" => Self::Trash,
            _ => return None,
        })
    }

    /// The kind of the act that records it.
    fn kind(&self) -> Kind {
        match self {
            Self::Flag(Flag::Star, _) => Kind::Star,
            Self::Flag(Flag::Read, _) => Kind::Read,
            Self::Done(_) => Kind::Done,
            Self::Label { .. } => Kind::Label,
            Self::Snooze { .. } => Kind::Snooze,
            Self::Trash => Kind::Trash,
        }
    }

    /// What [`What::state`] is on a thread once the act has changed it.
    fn to(&self) -> bool {
        match self {
            Self::Flag(_, to) | Self::Done(to) => *to,
            Self::Label { remove, .. } => !remove,
            Self::Snooze { .. } | Self::Trash => true,
        }
    }

    /// The one thing about `thread` that the act changes: whether its flag is set, whether it
    /// is done, whether it has the label, whether it is snoozed until exactly then, whether it
    /// is in Trash. A thread where this already equals [`What::to`] is left alone.
    fn state(&self, thread: &Before) -> bool {
        match self {
            Self::Flag(flag, _) => flag.of(thread),
            Self::Done(_) => thread.done,
            Self::Label { id, .. } => id.as_ref().is_some_and(|id| thread.labels.contains(id)),
            Self::Snooze { at, .. } => matches!(
                &thread.reminder,
                Some(ReminderStatus::Set { at: set, .. }) if set == at
            ),
            Self::Trash => thread.trashed,
        }
    }

    /// The change to the store that carries it out, or `None` for a label that isn't made yet.
    /// A snooze is the app's own: out of the inbox until then, and a reply takes it back.
    fn mutation(&self) -> Option<Mutation> {
        Some(match self {
            Self::Flag(flag, to) => flag.mutation(*to),
            Self::Done(true) => Mutation::MarkDone,
            Self::Done(false) => Mutation::MarkNotDone,
            Self::Label { id, remove, .. } => {
                let id = id.clone()?;
                if *remove {
                    Mutation::RemoveLabel(id)
                } else {
                    Mutation::AddLabel(id)
                }
            }
            Self::Snooze { at, .. } => Mutation::Remind {
                at: *at,
                keep_on_reply: false,
                snooze: true,
            },
            Self::Trash => Mutation::Trash,
        })
    }

    /// What doing it to `count` threads did: `Starred 3 threads`, `Labelled 4 threads Renewals`.
    fn did(&self, count: usize) -> String {
        let threads = threads(count);
        match self {
            Self::Flag(Flag::Star, true) => format!("Starred {threads}"),
            Self::Flag(Flag::Star, false) => format!("Unstarred {threads}"),
            Self::Flag(Flag::Read, true) => format!("Marked {threads} read"),
            Self::Flag(Flag::Read, false) => format!("Marked {threads} unread"),
            Self::Done(true) => format!("Marked {threads} done"),
            Self::Done(false) => format!("Marked {threads} not done"),
            Self::Label {
                name,
                remove: false,
                ..
            } if name.is_empty() => format!("Labelled {threads}"),
            Self::Label {
                name,
                remove: false,
                ..
            } => format!("Labelled {threads} {name}"),
            Self::Label { name, .. } if name.is_empty() => format!("Took a label off {threads}"),
            Self::Label { name, .. } => format!("Took the label {name} off {threads}"),
            Self::Snooze { when, .. } if when.is_empty() => format!("Snoozed {threads}"),
            Self::Snooze { when, .. } => format!("Snoozed {threads} until {when}"),
            Self::Trash => format!("Moved {threads} to Trash"),
        }
    }

    /// Doing it to `count` threads, as what there is to do: `star 3 threads`.
    fn to_do(&self, count: usize) -> String {
        let threads = threads(count);
        match self {
            Self::Flag(Flag::Star, true) => format!("star {threads}"),
            Self::Flag(Flag::Star, false) => format!("unstar {threads}"),
            Self::Flag(Flag::Read, true) => format!("mark {threads} read"),
            Self::Flag(Flag::Read, false) => format!("mark {threads} unread"),
            Self::Done(true) => format!("mark {threads} done"),
            Self::Done(false) => format!("mark {threads} not done"),
            Self::Label {
                name,
                remove: false,
                ..
            } if name.is_empty() => format!("label {threads}"),
            Self::Label {
                name,
                remove: false,
                ..
            } => format!("label {threads} {name}"),
            Self::Label { name, .. } if name.is_empty() => format!("take a label off {threads}"),
            Self::Label { name, .. } => format!("take the label {name} off {threads}"),
            Self::Snooze { when, .. } if when.is_empty() => format!("snooze {threads}"),
            Self::Snooze { when, .. } => format!("snooze {threads} until {when}"),
            Self::Trash => format!("move {threads} to Trash"),
        }
    }

    /// What the button that carries a proposal of it out says.
    fn verb(&self) -> &'static str {
        match self {
            Self::Flag(Flag::Star, true) => "Star",
            Self::Flag(Flag::Star, false) => "Unstar",
            Self::Flag(Flag::Read, true) => "Mark read",
            Self::Flag(Flag::Read, false) => "Mark unread",
            Self::Done(true) => "Mark done",
            Self::Done(false) => "Mark not done",
            Self::Label { remove: false, .. } => "Label",
            Self::Label { .. } => "Remove label",
            Self::Snooze { .. } => "Snooze",
            Self::Trash => "Move to Trash",
        }
    }

    /// What a call is answered with when every one of the `count` threads it named is already
    /// as it asked.
    fn already(&self, count: usize) -> String {
        let one = count == 1;
        let (they, are) = if one {
            ("That thread", "is")
        } else {
            ("Those threads", "are")
        };
        let state = match self {
            Self::Flag(Flag::Star, true) => format!("{are} already starred"),
            Self::Flag(Flag::Star, false) => format!("{are}n't starred"),
            Self::Flag(Flag::Read, true) => format!("{are} already read"),
            Self::Flag(Flag::Read, false) => format!("{are} already unread"),
            Self::Done(true) => format!("{are} already done"),
            Self::Done(false) => format!("{are} already in the inbox"),
            Self::Label { remove: false, .. } if one => "already has that label".to_owned(),
            Self::Label { remove: false, .. } => "already have that label".to_owned(),
            Self::Label { .. } if one => "doesn't have that label".to_owned(),
            Self::Label { .. } => "don't have that label".to_owned(),
            Self::Snooze { .. } => format!("{are} already snoozed until then"),
            Self::Trash => format!("{are} already in Trash"),
        };
        format!("{they} {state}, so nothing was changed.")
    }
}

/// `count` threads in words: `1 thread`, `3 threads`, and `threads` when there is no telling
/// how many.
fn threads(count: usize) -> String {
    match count {
        0 => "threads".to_owned(),
        1 => "1 thread".to_owned(),
        many => format!("{many} threads"),
    }
}

/// `text` with its first letter a capital.
fn upper_first(text: &str) -> String {
    let mut rest = text.chars();
    match rest.next() {
        Some(first) => first.to_uppercase().chain(rest).collect(),
        None => String::new(),
    }
}

/// `text` with its first letter a small one.
fn lower_first(text: &str) -> String {
    let mut rest = text.chars();
    match rest.next() {
        Some(first) => first.to_lowercase().chain(rest).collect(),
        None => String::new(),
    }
}

/// One thread of an act, with what it was like before. Which of these an act keeps depends on
/// what it does ([`Entry::write`]); the others read as `false` or nothing.
struct Entry {
    /// The thread.
    thread: ThreadId,
    /// [`What::state`] before the act.
    was: bool,
    /// Whether it was muted, which moving it back to the inbox ends.
    muted: bool,
    /// Whether it was in the inbox, which a snooze takes it out of.
    inbox: bool,
    /// Whether it was done, which taking it out of Trash doesn't put back.
    done: bool,
    /// Whether it was in Spam, likewise.
    spam: bool,
    /// The reminder it had, which a snooze replaces: when, and whether a reply left it set.
    reminder: Option<(Timestamp, bool)>,
    /// How many messages it had when its trashing was proposed.
    messages: Option<usize>,
    /// Who its last message was from, as a proposal to trash it shows.
    sender: String,
    /// Its subject, as a proposal to trash it shows.
    subject: String,
}

impl Entry {
    /// The thread `thread` was read from, before an act that does `what`.
    fn of(what: &What, thread: &Before) -> Self {
        let reminder = match &thread.reminder {
            Some(ReminderStatus::Set { at, keep_on_reply }) => Some((*at, *keep_on_reply)),
            _ => None,
        };
        Self {
            thread: thread.thread.clone(),
            was: what.state(thread),
            muted: thread.muted,
            inbox: !thread.done,
            done: thread.done,
            spam: false,
            reminder,
            messages: None,
            sender: String::new(),
            subject: String::new(),
        }
    }

    /// The entry a payload holds as `value`, or `None` when it isn't one.
    fn read(value: &Value) -> Option<Self> {
        let flag = |name: &str| value.get(name).and_then(Value::as_bool).unwrap_or(false);
        let text = |name: &str| {
            value
                .get(name)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        let reminder = value.get("reminder").and_then(|reminder| {
            let at = reminder.get("at")?.as_str()?.parse::<Timestamp>().ok()?;
            Some((at, reminder.get("keep_on_reply")?.as_bool()?))
        });
        Some(Self {
            thread: ThreadId::new(value.get("id")?.as_str()?),
            was: value.get("was")?.as_bool()?,
            muted: flag("muted"),
            inbox: flag("inbox"),
            done: flag("done"),
            spam: flag("spam"),
            reminder,
            messages: value
                .get("messages")
                .and_then(Value::as_u64)
                .and_then(|count| usize::try_from(count).ok()),
            sender: text("sender"),
            subject: text("subject"),
        })
    }

    /// The entry as the payload of an act that does `what` holds it: the thread, what it was,
    /// and only what taking that act back needs besides.
    fn write(&self, what: &What) -> Value {
        let mut entry = json!({ "id": self.thread.as_str(), "was": self.was });
        match what {
            What::Flag(..) | What::Label { .. } => {}
            What::Done(_) => entry["muted"] = json!(self.muted),
            What::Snooze { .. } => {
                entry["inbox"] = json!(self.inbox);
                entry["reminder"] = match self.reminder {
                    Some((at, keep_on_reply)) => {
                        json!({ "at": at.to_string(), "keep_on_reply": keep_on_reply })
                    }
                    None => Value::Null,
                };
            }
            What::Trash => {
                entry["done"] = json!(self.done);
                entry["spam"] = json!(self.spam);
                entry["messages"] = json!(self.messages);
                entry["sender"] = json!(self.sender);
                entry["subject"] = json!(self.subject);
            }
        }
        entry
    }
}

/// What an act that changes threads recorded. Stored as
/// `{ "threads": [{ "id": "…", "was": false, … }, …], "to": true, … }`, with the label of an
/// act that labels, the time of one that snoozes, and for a proposal `"proposed": true` and
/// what its card lists.
struct Recorded {
    /// What the act does.
    what: What,
    /// Each thread the call named, with what it was like before.
    threads: Vec<Entry>,
    /// Whether the act was a proposal, which the user carries out, and not a change the tool
    /// made itself.
    proposed: bool,
    /// Whether an approved proposal got as far as being carried out.
    applied: bool,
    /// The subjects the card of a proposal to change many threads lists.
    subjects: Vec<String>,
}

impl Recorded {
    /// What an act that does `what` to the threads read as `before` records.
    fn of(what: What, before: &[Before]) -> Self {
        let threads = before
            .iter()
            .map(|thread| Entry::of(&what, thread))
            .collect();
        Self {
            what,
            threads,
            proposed: false,
            applied: false,
            subjects: Vec::new(),
        }
    }

    /// What `act` recorded, or `None` when it isn't an act that changes threads or its payload
    /// isn't of this shape.
    fn read(act: &Act) -> Option<Self> {
        let payload = &act.payload;
        let to = payload.get("to").and_then(Value::as_bool);
        let what = match Kind::parse(&act.kind)? {
            Kind::Star => What::Flag(Flag::Star, to?),
            Kind::Read => What::Flag(Flag::Read, to?),
            Kind::Done => What::Done(to?),
            Kind::Label => {
                let label = payload.get("label")?;
                What::Label {
                    id: label.get("id").and_then(Value::as_str).map(str::to_owned),
                    name: label.get("name")?.as_str()?.to_owned(),
                    remove: !to?,
                    created: payload
                        .get("created")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                }
            }
            Kind::Snooze => What::Snooze {
                at: payload.get("until")?.as_str()?.parse().ok()?,
                when: payload
                    .get("when")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
            },
            Kind::Trash => What::Trash,
            _ => return None,
        };
        let threads = payload
            .get("threads")?
            .as_array()?
            .iter()
            .map(Entry::read)
            .collect::<Option<Vec<_>>>()?;
        let flag = |name: &str| payload.get(name).and_then(Value::as_bool).unwrap_or(false);
        let subjects = payload
            .get("subjects")
            .and_then(Value::as_array)
            .map(|subjects| {
                subjects
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        Some(Self {
            what,
            threads,
            proposed: flag("proposed"),
            applied: flag("applied"),
            subjects,
        })
    }

    /// The payload that records this.
    fn payload(&self) -> Value {
        let threads: Vec<Value> = self
            .threads
            .iter()
            .map(|entry| entry.write(&self.what))
            .collect();
        let mut payload = json!({ "threads": threads, "to": self.what.to() });
        match &self.what {
            What::Label {
                id, name, created, ..
            } => {
                payload["label"] = json!({ "id": id, "name": name });
                payload["created"] = json!(created);
            }
            What::Snooze { at, when } => {
                payload["until"] = json!(at.to_string());
                payload["when"] = json!(when);
            }
            What::Flag(..) | What::Done(_) | What::Trash => {}
        }
        if self.proposed {
            payload["proposed"] = json!(true);
            if !matches!(self.what, What::Trash) {
                payload["subjects"] = json!(self.subjects);
            }
        }
        if self.applied {
            payload["applied"] = json!(true);
        }
        payload
    }

    /// The threads the act changes: the ones that weren't already as it leaves them.
    fn changed(&self) -> Vec<ThreadId> {
        let to = self.what.to();
        self.threads
            .iter()
            .filter(|entry| entry.was != to)
            .map(|entry| entry.thread.clone())
            .collect()
    }

    /// The threads the act changed that still show it, given what they are like now. One the
    /// user has since changed by hand is theirs, and isn't among them.
    fn still(&self, present: &[Before]) -> Vec<ThreadId> {
        let changed = self.changed();
        let to = self.what.to();
        present
            .iter()
            .filter(|thread| changed.contains(&thread.thread) && self.what.state(thread) == to)
            .map(|thread| thread.thread.clone())
            .collect()
    }

    /// The threads among `still` whose entry `keep` picks.
    fn those(&self, still: &[ThreadId], keep: impl Fn(&Entry) -> bool) -> Vec<ThreadId> {
        self.threads
            .iter()
            .filter(|entry| still.contains(&entry.thread) && keep(entry))
            .map(|entry| entry.thread.clone())
            .collect()
    }

    /// The lines of a proposal's card: for Trash each thread's sender and subject, up to
    /// [`SHOWN_TRASH`] of them, else the subjects the proposal kept, and then how many more
    /// threads there are.
    fn lines(&self) -> Vec<String> {
        let count = self.changed().len();
        let mut lines: Vec<String> = if matches!(self.what, What::Trash) {
            self.threads
                .iter()
                .filter(|entry| !entry.was)
                .take(SHOWN_TRASH)
                .map(|entry| format!("{} · {}", entry.sender, entry.subject))
                .collect()
        } else {
            self.subjects.clone()
        };
        if count > lines.len() {
            lines.push(format!("and {} more", count - lines.len()));
        }
        if let What::Label {
            name,
            created: true,
            ..
        } = &self.what
        {
            lines.insert(0, format!("The label {name} will be made"));
        }
        lines
    }
}

/// The threads `act` changed, when it is an act that changes threads: the ones `Undo` reads
/// again before it takes anything back.
pub(crate) fn changed(act: &Act) -> Option<Vec<ThreadId>> {
    Recorded::read(act).map(|recorded| recorded.changed())
}

/// What taking `act` back does, when one change undoes it (a flag, a label, done): the threads
/// to change and the change. `present` is what the threads it changed are like now
/// ([`acts::present`]). Only a thread that still shows what the act did is taken back: one the
/// user has since changed by hand is theirs, and is left as they made it.
pub(crate) fn taking_back(act: &Act, present: &[Before]) -> Option<(Vec<ThreadId>, Mutation)> {
    let recorded = Recorded::read(act)?;
    let inverse = match &recorded.what {
        What::Flag(flag, to) => flag.mutation(!to),
        What::Done(true) => Mutation::MarkNotDone,
        What::Done(false) => Mutation::MarkDone,
        What::Label { id, remove, .. } => {
            let id = id.clone()?;
            if *remove {
                Mutation::AddLabel(id)
            } else {
                Mutation::RemoveLabel(id)
            }
        }
        What::Snooze { .. } | What::Trash => return None,
    };
    Some((recorded.still(present), inverse))
}

/// What taking an act back does.
pub(crate) struct Undoing {
    /// The changes to make, in this order, each to its threads. None of them is empty.
    pub steps: Vec<(Vec<ThreadId>, Mutation)>,
    /// How many threads are taken back, of the ones the act changed.
    pub taken: usize,
}

/// What taking `act` back does, for any act that changes threads, given what the threads it
/// changed are like now (`present`). The rule is [`taking_back`]'s. Besides the one change
/// that undoes it:
///
/// - a thread moved back to the inbox that was muted before is muted again;
/// - a snooze is cancelled, the thread goes back to the inbox if it was there, and a reminder
///   the snooze replaced is set again;
/// - a thread taken out of Trash goes back to Spam or to done if that is where it was.
pub(crate) fn undoing(act: &Act, present: &[Before]) -> Option<Undoing> {
    let recorded = Recorded::read(act)?;
    let still = recorded.still(present);
    let mut steps = Vec::new();
    match &recorded.what {
        What::Flag(..) | What::Label { .. } | What::Done(true) => {
            steps.push(taking_back(act, present)?);
        }
        What::Done(false) => {
            steps.push(taking_back(act, present)?);
            steps.push((recorded.those(&still, |entry| entry.muted), Mutation::Mute));
        }
        What::Snooze { .. } => {
            steps.push((
                recorded.those(&still, |entry| entry.inbox),
                Mutation::CancelReminder { to_inbox: true },
            ));
            steps.push((
                recorded.those(&still, |entry| !entry.inbox),
                Mutation::CancelReminder { to_inbox: false },
            ));
            for entry in &recorded.threads {
                if let Some((at, keep_on_reply)) = entry.reminder
                    && still.contains(&entry.thread)
                {
                    steps.push((
                        vec![entry.thread.clone()],
                        Mutation::Remind {
                            at,
                            keep_on_reply,
                            snooze: !entry.inbox,
                        },
                    ));
                }
            }
        }
        What::Trash => {
            steps.push((still.clone(), Mutation::Untrash));
            steps.push((recorded.those(&still, |entry| entry.spam), Mutation::Spam));
            steps.push((
                recorded.those(&still, |entry| entry.done && !entry.spam),
                Mutation::MarkDone,
            ));
        }
    }
    steps.retain(|(threads, _)| !threads.is_empty());
    Some(Undoing {
        steps,
        taken: still.len(),
    })
}

/// What carrying an approved proposal out does.
pub(crate) struct Approval {
    /// The threads to change.
    pub threads: Vec<ThreadId>,
    /// The change.
    pub mutation: Mutation,
    /// What the card then says, when it says more than that it was done.
    pub note: Option<String>,
}

/// What carrying out `act` does, a proposal the user has just approved. The threads are read
/// again first, and the act's payload is written again with what they are like now, so that
/// `Undo` takes back what the approval changed and nothing the user did in between.
///
/// A proposal to trash is refused when a thread of it is gone or has another message than it
/// had: what the card showed is then not what would be moved. Any other proposal is carried
/// out on the threads that are still there. A label that was to be made is made here.
pub(crate) async fn approve(store: &Store, act: &Act) -> Result<Approval, String> {
    let mut recorded = Recorded::read(act)
        .filter(|recorded| recorded.proposed)
        .ok_or_else(|| UNREADABLE.to_owned())?;
    let named: Vec<ThreadId> = recorded
        .threads
        .iter()
        .map(|entry| entry.thread.clone())
        .collect();
    let present = acts::present(store, &named).await?;
    let trash = matches!(recorded.what, What::Trash);
    if trash {
        if present.len() != named.len() {
            return Err(CHANGED.to_owned());
        }
        for entry in &recorded.threads {
            let detail = store
                .thread_headers(&entry.thread)
                .await
                .map_err(store_failed)?;
            let same = detail.is_some_and(|detail| {
                entry
                    .messages
                    .is_none_or(|count| detail.messages.len() == count)
            });
            if !same {
                return Err(CHANGED.to_owned());
            }
        }
    }
    if let What::Label {
        id, name, created, ..
    } = &mut recorded.what
        && id.is_none()
    {
        match find_label(store, name).await? {
            Some(label) => {
                *id = Some(label.id);
                *created = false;
            }
            None => *id = Some(make_label(store, name).await?),
        }
    }
    let mut threads = Vec::with_capacity(present.len());
    for thread in &present {
        let mut entry = Entry::of(&recorded.what, thread);
        if let Some(old) = recorded
            .threads
            .iter()
            .find(|old| old.thread == thread.thread)
        {
            entry.spam = old.spam;
            entry.messages = old.messages;
            entry.sender.clone_from(&old.sender);
            entry.subject.clone_from(&old.subject);
        }
        threads.push(entry);
    }
    recorded.threads = threads;
    recorded.applied = true;
    let changing = recorded.changed();
    if changing.is_empty() {
        return Err(recorded.what.already(present.len()));
    }
    let mutation = recorded
        .what
        .mutation()
        .ok_or_else(|| UNREADABLE.to_owned())?;
    store
        .set_act_payload(&act.id, &recorded.payload())
        .await
        .map_err(|_| STORE_FAILED.to_owned())?;
    let note = trash.then(|| recorded.what.did(changing.len()));
    Ok(Approval {
        threads: changing,
        mutation,
        note,
    })
}

/// The user's label called `name`, if there is one: the one spelled exactly so, or else the
/// only one that differs in capitals alone. Refused with a sentence when `name` is a label of
/// the mail server's or of Email's own, which other tools change or none does, and when
/// several labels differ from it only in capitals.
async fn find_label(store: &Store, name: &str) -> Result<Option<Label>, String> {
    if let Some(sentence) = reserved(name) {
        return Err(sentence);
    }
    let all = store.labels().await.map_err(store_failed)?;
    let not_the_user_s = all.iter().any(|label| {
        (label.kind == LabelKind::System || label.hidden)
            && (label.id.eq_ignore_ascii_case(name) || label.name.eq_ignore_ascii_case(name))
    });
    if not_the_user_s {
        return Err(server_s_own(name));
    }
    let mut own: Vec<Label> = all
        .into_iter()
        .filter(|label| label.kind == LabelKind::User && !label.hidden)
        .collect();
    if let Some(at) = own.iter().position(|label| label.name == name) {
        return Ok(Some(own.swap_remove(at)));
    }
    let folded = name.to_lowercase();
    own.retain(|label| label.name.to_lowercase() == folded);
    match own.len() {
        0 => Ok(None),
        1 => Ok(own.pop()),
        _ => Err("More than one label is called that, differing only in capitals. Give its name exactly as list_labels does.".to_owned()),
    }
}

/// The sentence that refuses `name` as a label, when it names something of the mail server's
/// or of Email's own. It says which tool changes that instead, where one does. Only ASCII
/// letters are compared without their case, so a look-alike letter never passes for one of
/// these names: it is some other label's name.
fn reserved(name: &str) -> Option<String> {
    let is = |other: &str| name.eq_ignore_ascii_case(other);
    let starts = |prefix: &str| {
        name.get(..prefix.len())
            .is_some_and(|start| start.eq_ignore_ascii_case(prefix))
    };
    if is("INBOX") {
        return Some("The inbox isn't a label to put on or take off. Use mark_done to move threads out of the inbox or back into it.".to_owned());
    }
    if is("TRASH") || is("Bin") {
        return Some("Trash isn't a label to put on or take off. Use propose_trash to ask the user to move threads there.".to_owned());
    }
    if is("STARRED") {
        return Some("Starred isn't a label to put on or take off. Use star_threads.".to_owned());
    }
    if is("UNREAD") {
        return Some("Unread isn't a label to put on or take off. Use mark_read.".to_owned());
    }
    let server_s = ["SPAM", "SENT", "DRAFT", "DRAFTS", "CHAT", "IMPORTANT"]
        .iter()
        .any(|other| is(other))
        || starts("CATEGORY_")
        || starts("SH_")
        || starts(labels::EXO_PARENT)
        || starts("[Superhuman]");
    server_s.then(|| server_s_own(name))
}

/// The sentence that refuses `name` as a label of the mail server's own.
fn server_s_own(name: &str) -> String {
    format!(
        "\"{}\" is one of the mail server's own labels, which no tool here puts on or takes off.",
        one_line(&quotable(name), MAX_LABEL)
    )
}

/// Makes the user label `name` on the mail server, and returns its id.
async fn make_label(store: &Store, name: &str) -> Result<String, String> {
    match store.create_label(name).await {
        Ok(label) if !label.id.is_empty() => Ok(label.id),
        Err(exo_store::Error::Offline(_)) => Err(OFFLINE_LABEL.to_owned()),
        // The error may quote the name, so it is dropped.
        Ok(_) | Err(_) => Err(LABEL_REFUSED.to_owned()),
    }
}

/// `given` as a label's name: from 1 to [`MAX_LABEL`] characters, none of them a control
/// character or one that reorders the text after it.
fn label_name(given: &str) -> Result<&str, String> {
    if given.chars().count() > MAX_LABEL {
        return Err(format!("\"label\" may be at most {MAX_LABEL} characters."));
    }
    if given
        .chars()
        .any(|character| character.is_control() || reorders(character))
    {
        return Err("\"label\" must be on one line, without control characters.".to_owned());
    }
    Ok(given)
}

/// The subject of `detail`, on one line of at most `most` characters.
fn subject_of(detail: &ThreadDetail, most: usize) -> String {
    let subject = one_line(&detail.subject, most);
    if subject.is_empty() {
        "(no subject)".to_owned()
    } else {
        subject
    }
}

/// Who the last message of `detail` that isn't a draft is from: their name, or else their
/// address, on one line.
fn sender_of(detail: &ThreadDetail) -> String {
    let from = detail
        .messages
        .iter()
        .rev()
        .find(|message| !message.is_draft())
        .and_then(|message| message.from.as_ref());
    let sender = from.map_or_else(String::new, |from| {
        let name = from.name.as_deref().unwrap_or_default().trim();
        one_line(
            if name.is_empty() {
                from.email.as_str()
            } else {
                name
            },
            LINE_PART,
        )
    });
    if sender.is_empty() {
        "(no sender)".to_owned()
    } else {
        sender
    }
}

/// `star_threads` and `mark_read`: sets `flag` on the threads the call names, to what its
/// argument `argument` says.
async fn set_flag(toolbox: &Toolbox, flag: Flag, argument: &str, arguments: &Value) -> Outcome {
    let args = Args::read(arguments, &["thread_ids", argument])?;
    let to = args.flag(argument, true)?;
    let threads = args
        .threads(toolbox, "thread_ids", acts::MAX_THREADS)
        .await?;
    change(toolbox, What::Flag(flag, to), &threads).await
}

/// `mark_done`: moves the threads the call names out of the inbox, or back into it.
async fn mark_done(toolbox: &Toolbox, arguments: &Value) -> Outcome {
    let args = Args::read(arguments, &["thread_ids", "done"])?;
    let to = args.flag("done", true)?;
    let threads = args
        .threads(toolbox, "thread_ids", acts::MAX_THREADS)
        .await?;
    change(toolbox, What::Done(to), &threads).await
}

/// `label_threads`: puts the label the call names on its threads, or takes it off. The label
/// is one of the user's own, found by its name; one that doesn't exist is made, unless it was
/// to be taken off.
async fn label_threads(toolbox: &Toolbox, arguments: &Value) -> Outcome {
    let args = Args::read(arguments, &["thread_ids", "label", "remove"])?;
    let remove = args.flag("remove", false)?;
    let name = label_name(args.text("label")?)?;
    let threads = args
        .threads(toolbox, "thread_ids", acts::MAX_THREADS)
        .await?;
    let what = match (find_label(toolbox.store(), name).await?, remove) {
        (Some(label), _) => What::Label {
            id: Some(label.id),
            name: one_line(&label.name, MAX_LABEL),
            remove,
            created: false,
        },
        (None, true) => {
            return Err(format!(
                "No label is called \"{}\", so nothing was changed. list_labels gives the labels there are.",
                one_line(&quotable(name), MAX_LABEL)
            ));
        }
        (None, false) => What::Label {
            id: None,
            name: one_line(name, MAX_LABEL),
            remove: false,
            created: true,
        },
    };
    change(toolbox, what, &threads).await
}

/// `snooze_threads`: takes the threads the call names out of the inbox until `until`.
async fn snooze_threads(toolbox: &Toolbox, arguments: &Value) -> Outcome {
    let args = Args::read(arguments, &["thread_ids", "until"])?;
    let (at, when) = until(toolbox, args.get("until").and_then(Value::as_str))?;
    let threads = args
        .threads(toolbox, "thread_ids", acts::MAX_THREADS)
        .await?;
    change(toolbox, What::Snooze { at, when }, &threads).await
}

/// When a snooze `given` as `until` ends, and that time as a card says it. `given` is a date,
/// which means [`SNOOZE_HOUR`] that morning, or a date and a time, in the account's zone. It
/// must be after now and within two years.
fn until(toolbox: &Toolbox, given: Option<&str>) -> Result<(Timestamp, String), String> {
    let wrong = || BAD_UNTIL.to_owned();
    let given = given.map(str::trim).ok_or_else(wrong)?;
    let (day, time) = match given.split_once(['T', ' ']) {
        Some((day, time)) => (day, Some(time)),
        None => (given, None),
    };
    let date = parse_date(day).ok_or_else(wrong)?;
    let time = match time {
        Some(time) => {
            // Seconds may be given, and must be none.
            let minutes = time
                .strip_suffix(":00")
                .filter(|start| start.len() == 5)
                .unwrap_or(time);
            parse_time(minutes).ok_or_else(wrong)?
        }
        None => jiff::civil::time(SNOOZE_HOUR, 0, 0, 0),
    };
    let zone = toolbox.zone().clone();
    let local = date
        .to_datetime(time)
        .to_zoned(zone.clone())
        .map_err(|_| wrong())?;
    let (at, now) = (local.timestamp(), toolbox.now());
    if at <= now {
        return Err("\"until\" must be in the future.".to_owned());
    }
    let within = now
        .checked_add(SignedDuration::from_hours(FARTHEST_HOURS))
        .is_ok_and(|farthest| at <= farthest);
    if !within {
        return Err("\"until\" may be at most two years from now.".to_owned());
    }
    let format = if local.year() == now.to_zoned(zone).year() {
        "%a, %b %-d, %-I:%M %p"
    } else {
        "%a, %b %-d, %Y, %-I:%M %p"
    };
    Ok((at, local.strftime(format).to_string()))
}

/// Does `what` to `threads`, which the call named and the store has: the path the tools that
/// change threads and can be taken back share.
///
/// A thread that is already as asked is named in the act and left alone, so `Undo` won't touch
/// it. When every thread is already as asked the call is refused and nothing is recorded: an
/// act that changed nothing would put a card with an `Undo` in the chat that could only do
/// harm. A call that names more than [`PROPOSE_OVER`] threads is recorded as a proposal and
/// changes nothing ([`propose`]).
async fn change(toolbox: &Toolbox, mut what: What, threads: &[ThreadId]) -> Outcome {
    let before = acts::before(toolbox.store(), threads).await?;
    let to = what.to();
    let changing: Vec<ThreadId> = before
        .iter()
        .filter(|thread| what.state(thread) != to)
        .map(|thread| thread.thread.clone())
        .collect();
    if changing.is_empty() {
        return Err(what.already(threads.len()));
    }
    if threads.len() > PROPOSE_OVER {
        return propose(toolbox, what, &before, &changing).await;
    }
    if let What::Label { id, name, .. } = &mut what
        && id.is_none()
    {
        if !toolbox.online() {
            return Err(OFFLINE_LABEL.to_owned());
        }
        *id = Some(make_label(toolbox.store(), name).await?);
    }
    let Some(mutation) = what.mutation() else {
        return Err(UNREADABLE.to_owned());
    };
    let did = format!("{}.", what.did(changing.len()));
    let recorded = Recorded::of(what, &before);
    let act = acts::record(
        toolbox,
        recorded.what.kind(),
        ActState::Doing,
        recorded.payload(),
    )
    .await?;
    let applied = acts::apply(toolbox, &changing, mutation).await;
    acts::settle(toolbox, &act.id, &applied).await;
    applied?;
    let summary = if changing.len() == threads.len() {
        String::new()
    } else {
        format!("{} changed", changing.len())
    };
    Ok(Found {
        data: json!({ "act": act.id.0, "did": did }),
        summary,
        cut_short: false,
    })
}

/// Records `what` as a proposal for the user to decide, in place of doing it: the threads
/// read as `before`, of which `changing` would change. Nothing is changed, and a label that
/// doesn't exist isn't made until the user says yes.
async fn propose(
    toolbox: &Toolbox,
    what: What,
    before: &[Before],
    changing: &[ThreadId],
) -> Outcome {
    let mut subjects = Vec::new();
    for thread in changing.iter().take(SHOWN_SUBJECTS) {
        let detail = toolbox
            .store()
            .thread_headers(thread)
            .await
            .map_err(store_failed)?;
        if let Some(detail) = detail {
            subjects.push(subject_of(&detail, LINE_PART));
        }
    }
    let mut recorded = Recorded::of(what, before);
    recorded.proposed = true;
    recorded.subjects = subjects;
    let sentence = proposed(&recorded.what, changing.len());
    let act = acts::record(
        toolbox,
        recorded.what.kind(),
        ActState::Proposed,
        recorded.payload(),
    )
    .await?;
    Ok(Found {
        data: json!({ "act": act.id.0, "proposed": sentence }),
        summary: String::new(),
        cut_short: false,
    })
}

/// What a call that proposed doing `what` to `count` threads is answered with.
fn proposed(what: &What, count: usize) -> String {
    format!("Proposed to the user: {}. {DECIDES}", what.to_do(count))
}

/// `propose_trash`: proposes moving the threads the call names to Trash. Nothing is moved.
/// The act keeps each thread's sender and subject as they are now, which is what the card
/// shows, and how many messages it has, so that approving it can tell a thread that has
/// changed since.
async fn propose_trash(toolbox: &Toolbox, arguments: &Value) -> Outcome {
    let args = Args::read(arguments, &["thread_ids"])?;
    let threads = args
        .threads(toolbox, "thread_ids", acts::MAX_THREADS)
        .await?;
    let before = acts::before(toolbox.store(), &threads).await?;
    let mut recorded = Recorded::of(What::Trash, &before);
    let moving = recorded.changed().len();
    if moving == 0 {
        return Err(What::Trash.already(threads.len()));
    }
    for entry in &mut recorded.threads {
        let detail = toolbox
            .store()
            .thread_headers(&entry.thread)
            .await
            .map_err(store_failed)?
            .ok_or_else(|| not_stored(entry.thread.as_str()))?;
        entry.spam = !detail.messages.is_empty()
            && detail
                .messages
                .iter()
                .all(|message| message.has_label(labels::SPAM));
        entry.messages = Some(detail.messages.len());
        entry.sender = sender_of(&detail);
        entry.subject = subject_of(&detail, LINE_PART);
    }
    recorded.proposed = true;
    let act = acts::record(toolbox, Kind::Trash, ActState::Proposed, recorded.payload()).await?;
    Ok(Found {
        data: json!({ "act": act.id.0, "proposed": proposed(&What::Trash, moving) }),
        summary: String::new(),
        cut_short: false,
    })
}

/// What an act that added a note recorded. Stored as
/// `{ "thread": "…", "subject": "…", "note": "…", "text": "…" }`.
struct Noted {
    /// The thread's subject when the note was added, cut to [`NOTE_SUBJECT`] characters.
    subject: String,
    /// The note's id.
    note: String,
    /// The note's text as the agent wrote it.
    text: String,
}

impl Noted {
    /// What the act with `payload` recorded, or `None` when the payload isn't of this shape.
    fn read(payload: &Value) -> Option<Self> {
        let text = |name: &str| Some(payload.get(name)?.as_str()?.to_owned());
        payload.get("thread")?.as_str()?;
        Some(Self {
            subject: text("subject")?,
            note: text("note")?,
            text: text("text")?,
        })
    }
}

/// `text` as a note's HTML: a paragraph for each line, with nothing in it read as markup.
fn note_html(text: &str) -> String {
    text.lines()
        .map(|line| {
            if line.trim().is_empty() {
                "<p><br></p>".to_owned()
            } else {
                let escaped = line
                    .replace('&', "&amp;")
                    .replace('<', "&lt;")
                    .replace('>', "&gt;");
                format!("<p>{escaped}</p>")
            }
        })
        .collect()
}

/// `add_note`: adds a note on the thread the call names. The note's id is a new one, minted
/// as the app's own note editor mints it. Notes stay on this device, so nothing is sent.
async fn add_note(toolbox: &Toolbox, arguments: &Value) -> Outcome {
    let args = Args::read(arguments, &["thread_id", "text"])?;
    let id = args.text("thread_id")?;
    let text = clean(args.text("text")?);
    let text = text.trim();
    if text.is_empty() {
        return Err("\"text\" is required and must be text.".to_owned());
    }
    if text.chars().count() > MAX_NOTE {
        return Err("\"text\" may be at most 4,000 characters.".to_owned());
    }
    // Nothing a mail server gives as an id looks like this, so the store isn't asked.
    let shaped = id.len() <= LONGEST_ID && !id.chars().any(char::is_whitespace);
    let thread = ThreadId::new(id);
    let detail = if shaped {
        toolbox
            .store()
            .thread_headers(&thread)
            .await
            .map_err(store_failed)?
    } else {
        None
    };
    let Some(detail) = detail else {
        return Err(not_stored(id));
    };
    let note = exo_editor::uuid_v4();
    let payload = json!({
        "thread": thread.as_str(),
        "subject": subject_of(&detail, NOTE_SUBJECT),
        "note": note,
        "text": text,
    });
    let act = acts::record(toolbox, Kind::Note, ActState::Doing, payload).await?;
    let save = SaveNote {
        draft_id: note,
        note_id: None,
        thread_id: thread,
        message_id: None,
        html: note_html(text),
        text: text.to_owned(),
        files: Vec::new(),
    };
    let applied = match toolbox.store().save_note(save, toolbox.now()).await {
        Ok(Some(_)) => Ok(()),
        // The error may quote the note, so it is dropped.
        Ok(None) | Err(_) => Err(NOTE_FAILED.to_owned()),
    };
    acts::settle(toolbox, &act.id, &applied).await;
    applied?;
    Ok(Found {
        data: json!({ "act": act.id.0, "did": "Added a note to the thread." }),
        summary: String::new(),
        cut_short: false,
    })
}

/// What `Delete note` does for `act`, an act that added a note: the id of the note to delete,
/// or `None` when there is nothing to delete (it is deleted already, or another press got
/// there first). It is refused with a sentence when the note's text isn't what the agent
/// wrote any more: the note is then the user's, and is kept.
///
/// With `claim`, the act is moved to undone here, in one write that only one press wins, and
/// the note is to be deleted only by the press that won. Without, the press has moved the act
/// already.
pub(crate) async fn discarding(
    store: &Store,
    act: &Act,
    claim: bool,
    now: Timestamp,
) -> Result<Option<String>, String> {
    let noted = Noted::read(&act.payload).ok_or_else(|| UNREADABLE.to_owned())?;
    let live = match store.note(&noted.note).await {
        Ok(note) if note.deleted_at.is_none() => {
            if note.text.trim() != noted.text.trim() {
                return Err(NOTE_CHANGED.to_owned());
            }
            true
        }
        Ok(_) | Err(exo_store::Error::UnknownNote(_)) => false,
        Err(_) => return Err(STORE_FAILED.to_owned()),
    };
    if claim {
        let moved = store
            .move_act(
                &act.id,
                &[ActState::Done, ActState::Doing],
                ActState::Undone,
                Some(NOTE_DELETED),
                now,
            )
            .await
            .map_err(|_| STORE_FAILED.to_owned())?;
        if !moved {
            return Ok(None);
        }
    }
    Ok(live.then_some(noted.note))
}

/// One button of a card.
fn button(press: Press, label: &str, tone: Tone) -> ActButton {
    ActButton {
        press,
        label: label.to_owned(),
        tone,
    }
}

/// The card of `act`, when it is one of this module's and its payload can be read.
///
/// A change that was made says what it did, `Starred 3 threads`, with an `Undo` for as long
/// as it stands. Once taken back the card says `Undone`, or `Took back 2 of 3` when the user
/// had changed a thread since, and has no button. A proposal asks, `Move 3 threads to Trash?`,
/// lists the threads, and has the button that carries it out and `Don't`. Once carried out it
/// is the card of the change, with `Undo`.
pub(crate) fn card(act: &Act) -> Option<ActCard> {
    if Kind::parse(&act.kind)? == Kind::Note {
        return note_card(act);
    }
    let recorded = Recorded::read(act)?;
    let what = &recorded.what;
    let count = recorded.changed().len();
    let note = act.note.clone().filter(|note| !note.trim().is_empty());
    let trash = matches!(what, What::Trash);
    let made = match what {
        What::Label {
            name,
            created: true,
            ..
        } => Some(name.as_str()),
        _ => None,
    };
    let did = what.did(count);
    let asked = format!("{}?", upper_first(&what.to_do(count)));
    let undo = || vec![button(Press::Undo, "Undo", Tone::Plain)];
    // What the card of a change that stands lists: a proposal to trash keeps its threads.
    let standing = || {
        if trash {
            recorded.lines()
        } else {
            made.map(|name| format!("Made the label {name}"))
                .into_iter()
                .collect()
        }
    };
    let (title, lines, status, buttons) = match act.state {
        ActState::Proposed => {
            let tone = if trash { Tone::Danger } else { Tone::Primary };
            let buttons = vec![
                button(Press::Approve, what.verb(), tone),
                button(Press::Decline, "Don't", Tone::Plain),
            ];
            (asked, recorded.lines(), None, buttons)
        }
        ActState::Declined => (
            asked,
            recorded.lines(),
            Some(note.unwrap_or_else(|| NOT_DONE.to_owned())),
            Vec::new(),
        ),
        ActState::Doing => (did, standing(), Some(UNFINISHED.to_owned()), undo()),
        ActState::Approved if !recorded.applied => {
            (did, standing(), Some(UNFINISHED.to_owned()), undo())
        }
        ActState::Approved | ActState::Done if trash => {
            (asked, standing(), Some(note.unwrap_or(did)), undo())
        }
        ActState::Approved | ActState::Done => (did, standing(), note, undo()),
        ActState::Undone => {
            let mut status = note.unwrap_or_else(|| UNDONE.to_owned());
            if made.is_some() {
                status.push_str(". The label is kept.");
            }
            let title = if trash { asked } else { did };
            (title, standing(), Some(status), Vec::new())
        }
        ActState::Failed => (
            format!("Couldn't {}", what.to_do(count)),
            Vec::new(),
            note.map(|why| format!("Failed: {why}")),
            Vec::new(),
        ),
    };
    Some(ActCard {
        id: act.id.clone(),
        title,
        lines,
        body: None,
        status,
        buttons,
    })
}

/// The card of `act`, an act that added a note: `Added a note to <subject>` with `Delete
/// note` while the note is there, and `Note deleted` once it isn't.
fn note_card(act: &Act) -> Option<ActCard> {
    let noted = Noted::read(&act.payload)?;
    let note = act.note.clone().filter(|note| !note.trim().is_empty());
    let delete = || vec![button(Press::Discard, "Delete note", Tone::Plain)];
    let added = format!("Added a note to {}", noted.subject);
    let (title, status, buttons) = match act.state {
        ActState::Doing => (added, Some(UNFINISHED.to_owned()), delete()),
        ActState::Undone => (added, Some(NOTE_DELETED.to_owned()), Vec::new()),
        ActState::Failed => (
            format!("Couldn't add a note to {}", noted.subject),
            note.map(|why| format!("Failed: {why}")),
            Vec::new(),
        ),
        // Done, and the states a proposal goes through, which an act of this kind never has.
        _ => (added, note, delete()),
    };
    Some(ActCard {
        id: act.id.clone(),
        title,
        lines: Vec::new(),
        body: None,
        status,
        buttons,
    })
}

/// The line a later turn is given about `act`, when it is one of this module's: `Email did:
/// Starred 3 threads.` for a flag, `Email did: labelled 4 threads Renewals (undone)` for the
/// other changes, and `Proposed: move 3 threads to Trash (waiting)` for a proposal, with what
/// became of it.
pub(crate) fn told(act: &Act) -> Option<String> {
    if Kind::parse(&act.kind)? == Kind::Note {
        let noted = Noted::read(&act.payload)?;
        let added = format!("a note to {}", noted.subject);
        return Some(match act.state {
            ActState::Doing => format!("Email did: added {added} (may not have finished)"),
            ActState::Undone => format!("Email did: added {added} (deleted)"),
            ActState::Failed => format!("Email tried to add {added} and couldn't."),
            _ => format!("Email did: added {added}"),
        });
    }
    let recorded = Recorded::read(act)?;
    let what = &recorded.what;
    let count = recorded.changed().len();
    if recorded.proposed {
        let became = match act.state {
            ActState::Proposed => "waiting",
            ActState::Declined => "declined",
            ActState::Failed => "failed",
            ActState::Undone => "done, then undone",
            ActState::Approved | ActState::Done | ActState::Doing => "done",
        };
        return Some(format!("Proposed: {} ({became})", what.to_do(count)));
    }
    let did = what.did(count);
    if matches!(what, What::Flag(..)) {
        return Some(match act.state {
            ActState::Doing => format!("Email did: {did}. It may not have finished."),
            ActState::Undone => match act.note.as_deref() {
                Some(note) if note != UNDONE && !note.trim().is_empty() => {
                    format!("Email did: {did}. The user undid it: {note}.")
                }
                _ => format!("Email did: {did}. The user undid it."),
            },
            ActState::Failed => format!("Email tried to {} and couldn't.", what.to_do(count)),
            _ => format!("Email did: {did}."),
        });
    }
    let did = lower_first(&did);
    Some(match act.state {
        ActState::Doing => format!("Email did: {did} (may not have finished)"),
        ActState::Undone => format!("Email did: {did} (undone)"),
        ActState::Failed => format!("Email tried to {} and couldn't.", what.to_do(count)),
        _ => format!("Email did: {did}"),
    })
}
