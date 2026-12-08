//! The tools that change mail, and the cards of what they did.
//!
//! This is one of the three domain modules the toolbox reads (`tools/mod.rs` says how they
//! plug in) and the worked example for the other two. It has `star_threads` and `mark_read`.
//! Wave 1 A of the mail agent stage 2 plan adds the rest of the mail tools here (`mark_done`,
//! `label_threads`, `snooze_threads`, `add_note`, `propose_trash`), each in the same five
//! places:
//!
//! 1. a row in [`CLASSES`], and in [`GMAIL_ONLY`] when only Gmail can carry it out;
//! 2. its listing in [`specs`];
//! 3. an arm in [`run`], which calls the function that carries it out;
//! 4. an arm in [`line`], for its line among an answer's steps;
//! 5. an arm in [`card`] and in [`told`], by the [`Kind`] of the act it records.
//!
//! Its card's buttons are carried out in `agent/press/mail.rs`.
//!
//! A tool that changes threads goes through the same steps, which [`set_flag`] shows: read the
//! arguments strictly ([`Args::threads`] refuses an id the store doesn't have, before anything
//! is recorded), read what the threads are like ([`acts::before`]), record the act as
//! [`ActState::Doing`] with that in its payload ([`acts::record`]), make the change
//! ([`acts::apply`]), move the act on ([`acts::settle`]), and answer with the act's id and one
//! sentence of Email's own. The payload is what the card, the line for later turns and `Undo`
//! all read, so it holds what each needs and nothing the model wrote.

use exo_ai::agent::ToolSpec;
use exo_store::{Act, ActState, Mutation, ThreadId};
use serde_json::{Value, json};

use super::{Args, Class, Found, Outcome, Toolbox, schema, with_outcome};
use crate::agent::acts::{self, ActButton, ActCard, Before, Kind, Press, Tone};

/// This module's tools and their classes, in the order they are listed.
pub(super) const CLASSES: &[(&str, Class)] = &[
    ("star_threads", Class::Reversible),
    ("mark_read", Class::Reversible),
];

/// The tools here that only a Gmail account can carry out, which the toolbox leaves out for
/// any other. Neither of the two here is one: wave 1 A's `label_threads` is the first.
pub(super) const GMAIL_ONLY: &[&str] = &[];

/// What an act's card says of a change that was recorded and never moved on.
const UNFINISHED: &str = "May not have finished";
/// What an act's card says of a change that was taken back, when its note says no more.
const UNDONE: &str = "Undone";

/// This module's tools, as a run lists them. The toolbox drops the ones it doesn't offer, so
/// every tool is listed here whatever the account or the device's setting. `toolbox` is for a
/// description that depends on the account, which neither of these does.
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
    ]
}

/// Runs the tool named `name`, or is `None` when it isn't one of this module's.
pub(super) async fn run(toolbox: &Toolbox, name: &str, arguments: &Value) -> Option<Outcome> {
    let flag = Flag::of_tool(name)?;
    Some(set_flag(toolbox, flag, arguments).await)
}

/// The line of a call to `tool` among an answer's steps, or `None` when the tool isn't one of
/// this module's: `Starred 3 threads` while it is under way and after, and `Tried to star 3
/// threads · failed` when it couldn't be done. Only how many threads were named is said, which
/// is read from `arguments`, so nothing of the mail is in it.
pub(super) fn line(tool: &str, arguments: &Value, outcome: Option<(bool, &str)>) -> Option<String> {
    let flag = Flag::of_tool(tool)?;
    let to = arguments
        .get(flag.argument())
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let mut named: Vec<&str> = arguments
        .get("thread_ids")
        .and_then(Value::as_array)
        .map(|ids| ids.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    named.sort_unstable();
    named.dedup();
    let did = if matches!(outcome, Some((false, _))) {
        format!("Tried to {}", flag.to_do(to, named.len()))
    } else {
        flag.did(to, named.len())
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
    /// The flag the tool named `tool` sets.
    fn of_tool(tool: &str) -> Option<Self> {
        match tool {
            "star_threads" => Some(Self::Star),
            "mark_read" => Some(Self::Read),
            _ => None,
        }
    }

    /// The flag an act of `kind` set.
    fn of_kind(kind: Kind) -> Option<Self> {
        match kind {
            Kind::Star => Some(Self::Star),
            Kind::Read => Some(Self::Read),
            _ => None,
        }
    }

    /// The kind of the act that setting it records.
    fn kind(self) -> Kind {
        match self {
            Self::Star => Kind::Star,
            Self::Read => Kind::Read,
        }
    }

    /// The tool's argument that says what to set it to.
    fn argument(self) -> &'static str {
        match self {
            Self::Star => "starred",
            Self::Read => "read",
        }
    }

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

    /// What setting it to `to` on `count` threads did: `Starred 3 threads`, `Marked 1 thread
    /// unread`.
    fn did(self, to: bool, count: usize) -> String {
        let threads = threads(count);
        match (self, to) {
            (Self::Star, true) => format!("Starred {threads}"),
            (Self::Star, false) => format!("Unstarred {threads}"),
            (Self::Read, true) => format!("Marked {threads} read"),
            (Self::Read, false) => format!("Marked {threads} unread"),
        }
    }

    /// Setting it to `to` on `count` threads, as what there was to do: `star 3 threads`.
    fn to_do(self, to: bool, count: usize) -> String {
        let threads = threads(count);
        match (self, to) {
            (Self::Star, true) => format!("star {threads}"),
            (Self::Star, false) => format!("unstar {threads}"),
            (Self::Read, true) => format!("mark {threads} read"),
            (Self::Read, false) => format!("mark {threads} unread"),
        }
    }

    /// What a call is answered with when every one of the `count` threads it named is already
    /// as it asked.
    fn already(self, to: bool, count: usize) -> String {
        let (they, are) = if count == 1 {
            ("That thread", "is")
        } else {
            ("Those threads", "are")
        };
        let state = match (self, to) {
            (Self::Star, true) => format!("{are} already starred"),
            (Self::Star, false) => format!("{are}n't starred"),
            (Self::Read, true) => format!("{are} already read"),
            (Self::Read, false) => format!("{are} already unread"),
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

/// What an act that set a [`Flag`] recorded: each thread it named with what the flag was
/// before, and what it set the flag to. Stored as
/// `{ "threads": [{ "id": "…", "was": false }, …], "to": true }`.
struct Flagged {
    /// Each thread the call named and whether the flag was set on it before.
    threads: Vec<(ThreadId, bool)>,
    /// What the flag was set to.
    to: bool,
}

impl Flagged {
    /// What the act with `payload` recorded, or `None` when the payload isn't of this shape.
    fn read(payload: &Value) -> Option<Self> {
        let to = payload.get("to")?.as_bool()?;
        let threads = payload
            .get("threads")?
            .as_array()?
            .iter()
            .map(|thread| {
                let id = thread.get("id")?.as_str()?;
                Some((ThreadId::new(id), thread.get("was")?.as_bool()?))
            })
            .collect::<Option<Vec<_>>>()?;
        Some(Self { threads, to })
    }

    /// The threads the act changed: the ones whose flag wasn't already what it was set to.
    fn changed(&self) -> Vec<ThreadId> {
        self.threads
            .iter()
            .filter(|(_, was)| *was != self.to)
            .map(|(thread, _)| thread.clone())
            .collect()
    }
}

/// The threads `act` changed, when it is an act that set a flag: the ones `Undo` reads again
/// before it takes anything back.
pub(crate) fn changed(act: &Act) -> Option<Vec<ThreadId>> {
    flagged(act).map(|(_, recorded)| recorded.changed())
}

/// What taking `act` back does, when it is an act that set a flag: the threads to change and
/// the change that undoes it. `present` is what the threads it changed are like now
/// ([`acts::present`]). Only a thread that still shows what the act did is taken back: one the
/// user has since changed by hand is theirs, and is left as they made it.
pub(crate) fn taking_back(act: &Act, present: &[Before]) -> Option<(Vec<ThreadId>, Mutation)> {
    let (flag, recorded) = flagged(act)?;
    let changed = recorded.changed();
    let still: Vec<ThreadId> = present
        .iter()
        .filter(|thread| changed.contains(&thread.thread) && flag.of(thread) == recorded.to)
        .map(|thread| thread.thread.clone())
        .collect();
    Some((still, flag.mutation(!recorded.to)))
}

/// `star_threads` and `mark_read`: sets `flag` on the threads the call names.
///
/// A thread that is already as asked is named in the act and left alone, so `Undo` won't
/// touch it. When every thread is already as asked the call is refused and nothing is
/// recorded: an act that changed nothing would put a card with an `Undo` in the chat that
/// could only do harm.
async fn set_flag(toolbox: &Toolbox, flag: Flag, arguments: &Value) -> Outcome {
    let args = Args::read(arguments, &["thread_ids", flag.argument()])?;
    let to = args.flag(flag.argument(), true)?;
    let threads = args
        .threads(toolbox, "thread_ids", acts::MAX_THREADS)
        .await?;
    let before = acts::before(toolbox.store(), &threads).await?;
    let changing: Vec<ThreadId> = before
        .iter()
        .filter(|thread| flag.of(thread) != to)
        .map(|thread| thread.thread.clone())
        .collect();
    if changing.is_empty() {
        return Err(flag.already(to, threads.len()));
    }
    let was: Vec<Value> = before
        .iter()
        .map(|thread| json!({ "id": thread.thread.as_str(), "was": flag.of(thread) }))
        .collect();
    let payload = json!({ "threads": was, "to": to });
    let act = acts::record(toolbox, flag.kind(), ActState::Doing, payload).await?;
    let applied = acts::apply(toolbox, &changing, flag.mutation(to)).await;
    acts::settle(toolbox, &act.id, &applied).await;
    applied?;
    let summary = if changing.len() == threads.len() {
        String::new()
    } else {
        format!("{} changed", changing.len())
    };
    Ok(Found {
        data: json!({
            "act": act.id.0,
            "did": format!("{}.", flag.did(to, changing.len())),
        }),
        summary,
        cut_short: false,
    })
}

/// The flag `act` set and what it recorded, when it is an act of this module's that set one.
fn flagged(act: &Act) -> Option<(Flag, Flagged)> {
    let flag = Flag::of_kind(Kind::parse(&act.kind)?)?;
    Some((flag, Flagged::read(&act.payload)?))
}

/// The card of `act`, when it is one of this module's and its payload can be read.
///
/// For an act that set a flag: `Starred 3 threads` with an `Undo`, which is there for as long
/// as the change stands. Once taken back the card says `Undone`, or `Took back 2 of 3` when
/// the user had changed a thread since, and has no button.
pub(crate) fn card(act: &Act) -> Option<ActCard> {
    let (flag, recorded) = flagged(act)?;
    let count = recorded.changed().len();
    let note = act.note.clone().filter(|note| !note.trim().is_empty());
    let (title, status) = match act.state {
        ActState::Doing => (flag.did(recorded.to, count), Some(UNFINISHED.to_owned())),
        ActState::Undone => (
            flag.did(recorded.to, count),
            Some(note.unwrap_or_else(|| UNDONE.to_owned())),
        ),
        ActState::Failed => (
            format!("Couldn't {}", flag.to_do(recorded.to, count)),
            note.map(|why| format!("Failed: {why}")),
        ),
        // Done, and the states a proposal goes through, which an act of this kind never has.
        _ => (flag.did(recorded.to, count), note),
    };
    let buttons = if matches!(act.state, ActState::Done | ActState::Doing) {
        vec![ActButton {
            press: Press::Undo,
            label: "Undo".to_owned(),
            tone: Tone::Plain,
        }]
    } else {
        Vec::new()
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
/// Starred 3 threads.`, and what became of it when it didn't simply stand.
pub(crate) fn told(act: &Act) -> Option<String> {
    let (flag, recorded) = flagged(act)?;
    let count = recorded.changed().len();
    let did = flag.did(recorded.to, count);
    Some(match act.state {
        ActState::Doing => format!("Email did: {did}. It may not have finished."),
        ActState::Undone => match act.note.as_deref() {
            Some(note) if note != UNDONE && !note.trim().is_empty() => {
                format!("Email did: {did}. The user undid it: {note}.")
            }
            _ => format!("Email did: {did}. The user undid it."),
        },
        ActState::Failed => format!(
            "Email tried to {} and couldn't.",
            flag.to_do(recorded.to, count)
        ),
        _ => format!("Email did: {did}."),
    })
}
