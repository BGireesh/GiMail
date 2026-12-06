//! The chat model: a chat's stored messages as the blocks the view draws.
//!
//! [`shown`] turns a chat's messages into [`Shown`] blocks, in order: the user's text, the line
//! of steps the agent took, the answer's text, a card for every thread and event the answer
//! cites, `Open all`, and the notes and buttons under an answer that was stopped, limited or
//! failed. An empty chat is the four suggested prompts ([`SUGGESTIONS`]).
//!
//! A citation becomes a card only if [`Cards`] has it, and the page fills `Cards` from the
//! account's store and nowhere else ([`look_up`]): the model supplies an id, never a card's
//! words. A citation the store doesn't know draws nothing, and the answer says how many there
//! were. An id cited twice in one answer draws one card.
//!
//! The rest is what the page needs around a question: its title ([`title_of`]), its cut
//! ([`question`]), the chip for what the user was looking at ([`chip_label`]) and the turns
//! that go with a follow-up ([`turns`]).

use std::collections::{HashMap, HashSet};

use exo_ai::{AiError, Choice, agent};
use exo_store::{ChatMessage, ChatRole, ChatState, ChatStep, Store, ThreadId};
use jiff::{Timestamp, Zoned, civil::Date, tz::TimeZone};

use super::{
    Action,
    cite::{self, Cite, Piece},
    markdown::{self, Block},
    runs::Live,
    tools,
};

/// The empty chat's four prompts.
pub(crate) const SUGGESTIONS: [&str; 4] = [
    "What needs my reply?",
    "What am I waiting on?",
    "Prepare me for today's meetings",
    "What can I clear out?",
];
/// The most characters a question has. What is typed past it is cut.
pub(crate) const MAX_QUESTION: usize = 4_000;
/// The most characters a chat's title has when it is made from its first question.
const MAX_TITLE: usize = 40;
/// The most threads the chip's context names.
pub(crate) const MAX_CHIP_THREADS: usize = 25;

/// Under an answer whose steps left something out.
const CUT_SHORT: &str = "Some results were cut short. Ask to continue for more.";
/// Under an answer that made every tool call a run may.
const STEP_LIMIT: &str = "Stopped after 40 steps. The answer may be incomplete.";
/// Under an answer the user stopped, or that a quit cut off.
const STOPPED: &str = "Stopped.";
/// Under a run that failed without saying why.
const FAILED: &str = "The agent couldn't answer.";
/// Under a run that ended with nothing to say.
const NO_ANSWER: &str = "No answer came back.";
/// The steps line of a run whose question is on its way into the store.
const STARTING: &str = "Starting";
/// The steps line of a run that is waiting for one of the two places requests run in.
const WAITING: &str = "Waiting for another AI request to finish";
/// The steps line of a run that has made no tool call yet.
const THINKING: &str = "Thinking";
/// The button that sends `Continue`.
const CONTINUE: &str = "Continue";
/// The button that sends the last question again.
const TRY_AGAIN: &str = "Try again";
/// The button that opens the AI settings.
const OPEN_SETTINGS: &str = "Open AI settings";
/// An event with no title of its own.
const NO_TITLE: &str = "(No title)";

/// A thread's card, drawn from the store.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct ThreadCard {
    /// The thread's id.
    pub id: String,
    /// Who its last message from someone else is from: their name, or else their address.
    pub sender: String,
    /// That message's subject.
    pub subject: String,
    /// When that message was sent.
    pub date: Timestamp,
    /// The start of that message.
    pub snippet: String,
    /// That message's `Message-ID`, which `Open all` searches for.
    pub message_id: Option<String>,
}

/// Shows how long each of its texts is, and none of the mail's words.
impl std::fmt::Debug for ThreadCard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ThreadCard")
            .field("sender", &characters(&self.sender))
            .field("subject", &characters(&self.subject))
            .field("date", &self.date)
            .field("snippet", &characters(&self.snippet))
            .field("message_id", &self.message_id.is_some())
            .finish()
    }
}

/// An event's card, drawn from the store.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct EventCard {
    /// The event's key, as the calendar makes it.
    pub key: String,
    /// The day the answer cited it on.
    pub day: Date,
    /// Its title.
    pub title: String,
    /// When it is, like `Tue, Dec 8, 10:00 AM – 11:00 AM`.
    pub when: String,
    /// How many people are invited.
    pub guests: usize,
}

/// Shows the day, the count and how long its title is, and none of the event's words.
impl std::fmt::Debug for EventCard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EventCard")
            .field("day", &self.day)
            .field("title", &characters(&self.title))
            .field("guests", &self.guests)
            .finish()
    }
}

/// What the store has for a citation.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) enum Card {
    /// A thread.
    Thread(ThreadCard),
    /// An event.
    Event(EventCard),
}

/// What the store said of each citation the page asked it about: a card, or that it has none.
/// A citation that isn't here hasn't been answered yet.
#[derive(Default)]
pub(crate) struct Cards(HashMap<Cite, Option<Card>>);

impl Cards {
    /// Records what the store has for `cite`: its card, or nothing.
    pub(crate) fn set(&mut self, cite: Cite, card: Option<Card>) {
        self.0.insert(cite, card);
    }

    /// What the store has for `cite`. `None` until it has answered, and `Some(None)` when it
    /// has nothing.
    pub(crate) fn get(&self, cite: &Cite) -> Option<Option<&Card>> {
        self.0.get(cite).map(Option::as_ref)
    }

    /// Whether the store has answered for `cite`.
    pub(crate) fn knows(&self, cite: &Cite) -> bool {
        self.0.contains_key(cite)
    }

    /// Forgets every answer, so the next chat shown asks afresh.
    pub(crate) fn clear(&mut self) {
        self.0.clear();
    }
}

/// One block of a chat, as the view draws it.
#[derive(Clone, PartialEq, Eq)]
pub(crate) enum Shown {
    /// What the user asked, with the chip it was sent with.
    User {
        /// The question.
        text: String,
        /// What the user was looking at, like `This thread: Re: lease renewal`.
        chip: Option<String>,
    },
    /// The steps the agent took.
    Steps {
        /// The one line they are folded into. While `live`, the step under way.
        folded: String,
        /// Every step's line, in order.
        lines: Vec<String>,
        /// Whether the run is still going.
        live: bool,
    },
    /// Text of the answer.
    Text(Vec<Block>),
    /// A thread the answer cites.
    Thread(ThreadCard),
    /// An event the answer cites.
    Event(EventCard),
    /// `Open all N as a search`, after two or more thread cards in a row: their
    /// `Message-ID`s.
    OpenAll(Vec<String>),
    /// A line under an answer: a limit, a failure, missing cards.
    Note(String),
    /// Buttons under the chat's last answer: what each says, and what it does.
    Buttons(Vec<(&'static str, Action)>),
    /// The empty chat's four prompts ([`SUGGESTIONS`]).
    Suggestions,
}

/// Shows which block it is and how long its texts are, and none of the chat's words.
impl std::fmt::Debug for Shown {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::User { text, chip } => f
                .debug_struct("User")
                .field("text", &characters(text))
                .field("chip", &chip.is_some())
                .finish(),
            Self::Steps { lines, live, .. } => f
                .debug_struct("Steps")
                .field("lines", &lines.len())
                .field("live", live)
                .finish(),
            Self::Text(blocks) => f.debug_tuple("Text").field(blocks).finish(),
            Self::Thread(card) => f.debug_tuple("Thread").field(card).finish(),
            Self::Event(card) => f.debug_tuple("Event").field(card).finish(),
            Self::OpenAll(ids) => f.debug_tuple("OpenAll").field(&ids.len()).finish(),
            Self::Note(note) => f.debug_tuple("Note").field(&characters(note)).finish(),
            Self::Buttons(buttons) => {
                let says: Vec<&str> = buttons.iter().map(|(says, _)| *says).collect();
                f.debug_tuple("Buttons").field(&says).finish()
            }
            Self::Suggestions => f.write_str("Suggestions"),
        }
    }
}

/// The chat whose stored messages are `messages`, as blocks. `cards` is what the store said of
/// the citations so far, and `running` the page's own run in this chat, if it has one, whose
/// text and steps are newer than the stored ones.
pub(crate) fn shown(messages: &[ChatMessage], cards: &Cards, running: Option<&Live>) -> Vec<Shown> {
    let mut out = Vec::new();
    for (at, message) in messages.iter().enumerate() {
        match message.role {
            ChatRole::User => out.push(Shown::User {
                text: message.text.clone(),
                chip: sent_with(&message.context, cards),
            }),
            ChatRole::Assistant => {
                let live =
                    running.filter(|live| live.message.as_deref() == Some(message.id.as_str()));
                match live {
                    Some(live) => working(
                        &live.text,
                        &live.steps,
                        live.waiting_for_place,
                        cards,
                        &mut out,
                    ),
                    // A run of this account's other tab.
                    None if message.state == ChatState::Running => {
                        working(&message.text, &message.steps, false, cards, &mut out);
                    }
                    None => answered(message, at + 1 == messages.len(), cards, &mut out),
                }
            }
        }
    }
    // A question on its way into the store.
    if let Some(live) = running.filter(|live| live.message.is_none()) {
        out.push(Shown::User {
            text: live.question.clone(),
            chip: live.chip.clone(),
        });
        out.push(Shown::Steps {
            folded: STARTING.to_owned(),
            lines: Vec::new(),
            live: true,
        });
    }
    if out.is_empty() {
        out.push(Shown::Suggestions);
    }
    out
}

/// Every citation `messages` and the run's text so far hold, and every thread a question was
/// sent with alone: what the page asks the store about.
pub(crate) fn cited(messages: &[ChatMessage], running: Option<&Live>) -> Vec<Cite> {
    let mut cites = Vec::new();
    let mut seen = HashSet::new();
    let mut add = |cite: Cite| {
        if seen.insert(cite.clone()) {
            cites.push(cite);
        }
    };
    let answers = messages
        .iter()
        .filter(|message| message.role == ChatRole::Assistant)
        .map(|message| message.text.as_str())
        .chain(running.map(|live| live.text.as_str()));
    for answer in answers {
        for piece in cite::split(answer) {
            if let Piece::Cite(cite) = piece {
                add(cite);
            }
        }
    }
    for message in messages {
        if let [thread] = message.context.as_slice() {
            add(Cite::Thread(thread.as_str().to_owned()));
        }
    }
    cites
}

/// A chat's title from its first question: on one line, at most 40 characters, cut at a word
/// with `…` when it is longer.
pub(crate) fn title_of(question: &str) -> String {
    let words: Vec<&str> = question.split_whitespace().collect();
    let line = words.join(" ");
    if line.chars().count() <= MAX_TITLE {
        return line;
    }
    // One character is the `…`.
    let room = MAX_TITLE - 1;
    let mut title = String::new();
    for word in words {
        let longer = title.chars().count() + usize::from(!title.is_empty()) + word.chars().count();
        if longer > room {
            break;
        }
        if !title.is_empty() {
            title.push(' ');
        }
        title.push_str(word);
    }
    if title.is_empty() {
        title = line.chars().take(room).collect();
    }
    title.push('…');
    title
}

/// What is sent of what was typed: trimmed, and cut to [`MAX_QUESTION`] characters. `None` when
/// nothing was typed.
pub(crate) fn question(typed: &str) -> Option<String> {
    let typed = typed.trim();
    if typed.is_empty() {
        return None;
    }
    let cut: String = typed.chars().take(MAX_QUESTION).collect();
    Some(cut.trim_end().to_owned())
}

/// What the chip says for the threads the user is looking at, each with its subject:
/// `This thread: {subject}` for one, `{n} selected threads` for more, and nothing for none.
pub(crate) fn chip_label(threads: &[(String, String)]) -> Option<String> {
    match threads {
        [] => None,
        [(_, subject)] => Some(one_thread(Some(subject))),
        many => Some(format!("{} selected threads", many.len())),
    }
}

/// The chat's turns before the message numbered `before`, as a run is given them: every
/// question, and every answer that said something. An answer's steps and cards don't go with
/// it.
pub(crate) fn turns(messages: &[ChatMessage], before: u32) -> Vec<agent::Message> {
    messages
        .iter()
        .filter(|message| message.number < before && !message.text.trim().is_empty())
        .map(|message| agent::Message {
            role: match message.role {
                ChatRole::User => agent::Role::User,
                ChatRole::Assistant => agent::Role::Assistant,
            },
            text: message.text.clone(),
        })
        .collect()
}

/// What the account's store has for `cite`: a thread's card from its headers, or an event's
/// from the events of `calendars` on its day, in `zone`. `None` when the store has no such
/// thread or event, which is how a made-up id ends.
pub(crate) async fn look_up(
    store: &Store,
    calendars: &[String],
    zone: &TimeZone,
    cite: &Cite,
) -> Option<Card> {
    match cite {
        Cite::Thread(id) => thread_card(store, id).await.map(Card::Thread),
        Cite::Event { day, key } => event_card(store, calendars, zone, *day, key)
            .await
            .map(Card::Event),
    }
}

/// The card of thread `id`: its last message that isn't a draft and isn't the user's, or else
/// its last, for the sender, subject, date, snippet and `Message-ID`.
async fn thread_card(store: &Store, id: &str) -> Option<ThreadCard> {
    let detail = match store.thread_headers(&ThreadId::new(id)).await {
        Ok(detail) => detail?,
        Err(error) => {
            log::warn!("agent: reading a cited thread: {error}");
            return None;
        }
    };
    let sent: Vec<_> = detail
        .messages
        .iter()
        .filter(|message| !message.is_draft())
        .collect();
    let theirs = sent
        .iter()
        .rev()
        .find(|message| !message.from.as_ref().is_some_and(|from| from.is_me))
        .copied();
    let message = theirs.or(sent.last().copied()).or(detail.messages.last())?;
    let sender = message.from.as_ref().map_or_else(String::new, |from| {
        from.name
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .unwrap_or(from.email.as_str())
            .to_owned()
    });
    let subject = if message.subject.trim().is_empty() {
        detail.subject.clone()
    } else {
        message.subject.clone()
    };
    Some(ThreadCard {
        id: id.to_owned(),
        sender,
        subject,
        date: message.date,
        snippet: message.snippet.clone(),
        message_id: message.rfc822_id.clone(),
    })
}

/// The card of the event with `key` among the stored events of `calendars` on `day`.
async fn event_card(
    store: &Store,
    calendars: &[String],
    zone: &TimeZone,
    day: Date,
    key: &str,
) -> Option<EventCard> {
    let next = day.tomorrow().ok()?;
    let events = match store.events(calendars, day..next, zone).await {
        Ok(events) => events,
        Err(error) => {
            log::warn!("agent: reading a cited event's day: {error}");
            return None;
        }
    };
    events.iter().find_map(|stored| {
        let event = &stored.event;
        let (starts, ends) = (event.start.as_ref()?, event.end.as_ref()?);
        let (start, end) = (starts.zoned(zone)?, ends.zoned(zone)?);
        if crate::calendar::event_key(stored, event, &start) != key {
            return None;
        }
        let title = event
            .summary
            .as_deref()
            .map(str::trim)
            .filter(|summary| !summary.is_empty())
            .unwrap_or(NO_TITLE);
        Some(EventCard {
            key: key.to_owned(),
            day,
            title: title.to_owned(),
            when: when(&start, &end, starts.is_all_day() && ends.is_all_day()),
            guests: event
                .attendees
                .iter()
                .filter(|attendee| !attendee.resource)
                .count(),
        })
    })
}

/// When an event from `start` to `end` is, as its card says it.
fn when(start: &Zoned, end: &Zoned, all_day: bool) -> String {
    let day = |at: &Zoned| at.strftime("%a, %b %-d").to_string();
    let time = |at: &Zoned| at.strftime("%-I:%M %p").to_string();
    if all_day {
        format!("{}, all day", day(start))
    } else if start.date() == end.date() {
        format!("{}, {} – {}", day(start), time(start), time(end))
    } else {
        format!(
            "{}, {} – {}, {}",
            day(start),
            time(start),
            day(end),
            time(end)
        )
    }
}

/// A run under way: what it has said so far and the cards for it, then its steps line, which
/// is the last thing in the chat while it works.
fn working(text: &str, steps: &[ChatStep], waiting: bool, cards: &Cards, out: &mut Vec<Shown>) {
    answer(text, cards, out);
    let lines: Vec<String> = steps.iter().map(line_of).collect();
    let folded = if waiting {
        WAITING.to_owned()
    } else {
        lines.last().cloned().unwrap_or_else(|| THINKING.to_owned())
    };
    out.push(Shown::Steps {
        folded,
        lines,
        live: true,
    });
}

/// An answer that has ended: its steps, its text and cards, and what is said under it. `last`
/// is whether it is the chat's last message, which is the one that gets buttons.
fn answered(message: &ChatMessage, last: bool, cards: &Cards, out: &mut Vec<Shown>) {
    if !message.steps.is_empty() {
        let lines: Vec<String> = message.steps.iter().map(line_of).collect();
        out.push(Shown::Steps {
            folded: fold(&lines),
            lines,
            live: false,
        });
    }
    let missing = answer(&message.text, cards, out);
    if missing > 0 {
        out.push(Shown::Note(if missing == 1 {
            "1 item it named isn't in this mailbox.".to_owned()
        } else {
            format!("{missing} items it named aren't in this mailbox.")
        }));
    }
    let cut_short = message
        .steps
        .iter()
        .any(|step| step.outcome.as_ref().is_some_and(|ended| ended.cut_short));
    let mut buttons = Vec::new();
    match message.state {
        ChatState::Done | ChatState::StepLimit => {
            if cut_short {
                out.push(Shown::Note(CUT_SHORT.to_owned()));
            }
            if message.state == ChatState::StepLimit {
                out.push(Shown::Note(STEP_LIMIT.to_owned()));
                buttons.push((CONTINUE, Action::Continue));
            } else if message.text.trim().is_empty() {
                out.push(Shown::Note(NO_ANSWER.to_owned()));
            }
        }
        ChatState::Stopped => {
            out.push(Shown::Note(STOPPED.to_owned()));
            buttons.push((CONTINUE, Action::Continue));
        }
        ChatState::Failed => {
            let why = message.note.clone().unwrap_or_else(|| FAILED.to_owned());
            buttons.push((TRY_AGAIN, Action::TryAgain));
            if settings_can_fix(&why) {
                buttons.push((OPEN_SETTINGS, Action::OpenSettings));
            }
            out.push(Shown::Note(why));
        }
        // Drawn as a run under way, not here.
        ChatState::Running => {}
    }
    if last && !buttons.is_empty() {
        out.push(Shown::Buttons(buttons));
    }
}

/// The text of an answer and the cards for its citations, in order. Returns how many citations
/// the store has nothing for. A citation the store hasn't answered for yet draws nothing and
/// isn't counted, and neither is one seen before in this answer.
fn answer(text: &str, cards: &Cards, out: &mut Vec<Shown>) -> usize {
    /// Ends a row of thread cards: with two or more to search for, `Open all` follows them.
    fn end_row(row: &mut Vec<String>, out: &mut Vec<Shown>) {
        let ids = std::mem::take(row);
        if ids.len() >= 2 {
            out.push(Shown::OpenAll(ids));
        }
    }
    let mut seen = HashSet::new();
    let mut missing = 0;
    // The `Message-ID`s of the thread cards in a row so far.
    let mut row = Vec::new();
    for piece in cite::split(text) {
        match piece {
            Piece::Text(text) => {
                let blocks = markdown::parse(text);
                if !blocks.is_empty() {
                    end_row(&mut row, out);
                    out.push(Shown::Text(blocks));
                }
            }
            Piece::Cite(cite) => {
                if !seen.insert(cite.clone()) {
                    continue;
                }
                match (&cite, cards.get(&cite)) {
                    (Cite::Thread(_), Some(Some(Card::Thread(card)))) => {
                        row.extend(card.message_id.clone());
                        out.push(Shown::Thread(card.clone()));
                    }
                    (Cite::Event { .. }, Some(Some(Card::Event(card)))) => {
                        end_row(&mut row, out);
                        out.push(Shown::Event(card.clone()));
                    }
                    // Not answered yet.
                    (_, None) => {}
                    (_, Some(_)) => missing += 1,
                }
            }
        }
    }
    end_row(&mut row, out);
    missing
}

/// A step's line, as the toolbox words it.
fn line_of(step: &ChatStep) -> String {
    let outcome = step
        .outcome
        .as_ref()
        .map(|ended| (ended.ok, ended.summary.as_str()));
    tools::step_line(&step.tool, &step.arguments, outcome)
}

/// Every step's line as one: joined with ` · `, the same line said `n` times as `… ×n` where
/// it was first said.
fn fold(lines: &[String]) -> String {
    let mut counted: Vec<(&str, usize)> = Vec::new();
    for line in lines {
        match counted.iter_mut().find(|(said, _)| *said == line.as_str()) {
            Some((_, times)) => *times += 1,
            None => counted.push((line, 1)),
        }
    }
    let said: Vec<String> = counted
        .into_iter()
        .map(|(line, times)| {
            if times > 1 {
                format!("{line} ×{times}")
            } else {
                line.to_owned()
            }
        })
        .collect();
    said.join(" · ")
}

/// The chip of a question that was sent with `context`: one thread, named by its subject once
/// the store has said it, or how many threads.
fn sent_with(context: &[ThreadId], cards: &Cards) -> Option<String> {
    match context {
        [] => None,
        [thread] => {
            let card = cards.get(&Cite::Thread(thread.as_str().to_owned()));
            Some(one_thread(match card {
                Some(Some(Card::Thread(card))) => Some(card.subject.as_str()),
                _ => None,
            }))
        }
        many => Some(format!("{} selected threads", many.len())),
    }
}

/// The chip for one thread, with its subject when that is known and isn't empty.
fn one_thread(subject: Option<&str>) -> String {
    match subject.map(str::trim).filter(|subject| !subject.is_empty()) {
        Some(subject) => format!("This thread: {subject}"),
        None => "This thread".to_owned(),
    }
}

/// Whether the failure the user reads as `sentence` is one the AI settings can fix: AI is off,
/// nothing is chosen, or what is chosen wasn't found or isn't signed in.
fn settings_can_fix(sentence: &str) -> bool {
    let mut fixable = [AiError::Off, AiError::NothingChosen].into_iter().chain(
        Choice::ALL
            .into_iter()
            .flat_map(|choice| [AiError::NotFound(choice), AiError::NotSignedIn(choice)]),
    );
    fixable.any(|error| error.to_string() == sentence)
}

/// How long `text` is, as a `Debug` shows it in place of the text.
fn characters(text: &str) -> String {
    format!("{} characters", text.chars().count())
}

#[cfg(test)]
mod tests {
    use exo_ai::Tool;
    use exo_store::StepOutcome;
    use serde_json::json;

    use super::*;

    /// The Figma thread of the mock's mailbox.
    const FIGMA: &str = "18c2a91f0b3d77e4";
    /// Lena Ortiz's thread.
    const LENA: &str = "18c3b07d5e1a9c42";
    /// A thread no mailbox has.
    const NOWHERE: &str = "ffffffffffffffff";
    /// What the user asks.
    const QUESTION: &str = "are there renewal emails I haven't responded to?";

    fn at() -> Timestamp {
        "2026-12-06T09:30:00Z".parse().expect("a time")
    }

    /// The user's message numbered `number`.
    fn asked(number: u32, text: &str) -> ChatMessage {
        ChatMessage {
            id: format!("{number:016x}"),
            number,
            role: ChatRole::User,
            text: text.to_owned(),
            context: Vec::new(),
            state: ChatState::Done,
            note: None,
            at: at(),
            steps: Vec::new(),
        }
    }

    /// The agent's message numbered `number`.
    fn said(number: u32, text: &str, state: ChatState, steps: Vec<ChatStep>) -> ChatMessage {
        ChatMessage {
            role: ChatRole::Assistant,
            state,
            steps,
            ..asked(number, text)
        }
    }

    /// A finished call of `tool`.
    fn step(number: u32, tool: &str, arguments: serde_json::Value, summary: &str) -> ChatStep {
        ChatStep {
            number,
            tool: tool.to_owned(),
            arguments,
            outcome: Some(StepOutcome {
                ok: true,
                summary: summary.to_owned(),
                cut_short: false,
            }),
        }
    }

    fn figma() -> ThreadCard {
        ThreadCard {
            id: FIGMA.to_owned(),
            sender: "Figma".to_owned(),
            subject: "Your plan renews Dec 14".to_owned(),
            date: at(),
            snippet: "Your Professional plan renews on Dec 14 for $180.".to_owned(),
            message_id: Some("renewal-1214@figma.com".to_owned()),
        }
    }

    fn lena() -> ThreadCard {
        ThreadCard {
            id: LENA.to_owned(),
            sender: "Lena Ortiz".to_owned(),
            subject: "Re: lease renewal".to_owned(),
            date: at(),
            snippet: "Can you confirm the new term by Friday?".to_owned(),
            message_id: Some("CAF3k9-lease@mail.ortizproperty.com".to_owned()),
        }
    }

    fn standup() -> EventCard {
        EventCard {
            key: "maya@brightmoor.co_4k2j9".to_owned(),
            day: jiff::civil::date(2026, 12, 8),
            title: "Lease walkthrough with Lena".to_owned(),
            when: "Tue, Dec 8, 10:00 AM – 11:00 AM".to_owned(),
            guests: 2,
        }
    }

    /// What the store said: the Figma and Lena threads, the walkthrough, and that it has no
    /// thread [`NOWHERE`].
    fn cards() -> Cards {
        let mut cards = Cards::default();
        cards.set(Cite::Thread(FIGMA.to_owned()), Some(Card::Thread(figma())));
        cards.set(Cite::Thread(LENA.to_owned()), Some(Card::Thread(lena())));
        cards.set(Cite::Thread(NOWHERE.to_owned()), None);
        let event = standup();
        cards.set(
            Cite::Event {
                day: event.day,
                key: event.key.clone(),
            },
            Some(Card::Event(event)),
        );
        cards
    }

    fn text(said: &str) -> Shown {
        Shown::Text(markdown::parse(said))
    }

    fn note(said: &str) -> Shown {
        Shown::Note(said.to_owned())
    }

    fn user(said: &str) -> Shown {
        Shown::User {
            text: said.to_owned(),
            chip: None,
        }
    }

    /// The blocks of a chat with [`QUESTION`] and one answer that is done.
    fn answered_with(answer: &str, cards: &Cards) -> Vec<Shown> {
        let messages = [asked(1, QUESTION), said(2, answer, ChatState::Done, vec![])];
        let mut shown = shown(&messages, cards, None);
        assert_eq!(shown.remove(0), user(QUESTION));
        shown
    }

    /// Whether any text a block shows holds `needle`.
    fn says(shown: &[Shown], needle: &str) -> bool {
        shown.iter().any(|block| match block {
            Shown::User { text, .. } | Shown::Note(text) => text.contains(needle),
            Shown::Steps { folded, lines, .. } => {
                folded.contains(needle) || lines.iter().any(|line| line.contains(needle))
            }
            Shown::Text(blocks) => markdown::plain(blocks).contains(needle),
            Shown::Thread(card) => card.subject.contains(needle) || card.snippet.contains(needle),
            Shown::Event(card) => card.title.contains(needle),
            Shown::OpenAll(_) | Shown::Buttons(_) | Shown::Suggestions => false,
        })
    }

    #[test]
    fn citations_draw_cards_only_for_what_the_store_has() {
        let answer = format!(
            "Three renewals are waiting on you:\n[[thread:{FIGMA}]]\n[[thread:{LENA}]]\n[[thread:{NOWHERE}]]"
        );
        let shown = answered_with(&answer, &cards());
        assert_eq!(
            shown,
            vec![
                text("Three renewals are waiting on you:"),
                Shown::Thread(figma()),
                Shown::Thread(lena()),
                Shown::OpenAll(vec![
                    "renewal-1214@figma.com".to_owned(),
                    "CAF3k9-lease@mail.ortizproperty.com".to_owned(),
                ]),
                note("1 item it named isn't in this mailbox."),
            ]
        );
        assert!(!says(&shown, "[["), "{shown:?}");

        // An id a mail's own text planted, and one the model made up: neither is a card.
        let answer = format!(
            "- [[thread:0000000000000000]]\n- [[thread:{NOWHERE}]]\n- [[event:2026-12-08:made-up]]"
        );
        let mut known = cards();
        known.set(Cite::Thread("0000000000000000".to_owned()), None);
        known.set(
            Cite::Event {
                day: jiff::civil::date(2026, 12, 8),
                key: "made-up".to_owned(),
            },
            None,
        );
        assert_eq!(
            answered_with(&answer, &known),
            vec![note("3 items it named aren't in this mailbox.")]
        );

        // Until the store has answered, nothing is drawn and nothing is called missing.
        let answer = format!("One renewal:\n[[thread:{FIGMA}]]");
        assert_eq!(
            answered_with(&answer, &Cards::default()),
            vec![text("One renewal:")]
        );
        // A card of the wrong kind for its citation is no card.
        let mut wrong = Cards::default();
        wrong.set(Cite::Thread(FIGMA.to_owned()), Some(Card::Event(standup())));
        assert_eq!(
            answered_with(&answer, &wrong),
            vec![
                text("One renewal:"),
                note("1 item it named isn't in this mailbox.")
            ]
        );
    }

    #[test]
    fn citations_repeated_draw_one_card() {
        let answer = format!(
            "Figma's renewal [[thread:{FIGMA}]] is due first.\n[[thread:{FIGMA}]]\n\nAgain: [[thread:{FIGMA}]] and [[thread:{NOWHERE}]] [[thread:{NOWHERE}]]"
        );
        assert_eq!(
            answered_with(&answer, &cards()),
            vec![
                text("Figma's renewal"),
                Shown::Thread(figma()),
                text("is due first."),
                text("Again:"),
                text("and"),
                note("1 item it named isn't in this mailbox."),
            ]
        );
    }

    #[test]
    fn one_card_has_no_open_all() {
        let open_alls = |answer: &str| {
            answered_with(answer, &cards())
                .into_iter()
                .filter(|block| matches!(block, Shown::OpenAll(_)))
                .count()
        };
        assert_eq!(open_alls(&format!("One renewal:\n[[thread:{FIGMA}]]")), 0);
        // Two that aren't in a row: text or an event stands between them.
        assert_eq!(
            open_alls(&format!(
                "[[thread:{FIGMA}]]\nand from Lena:\n[[thread:{LENA}]]"
            )),
            0
        );
        assert_eq!(
            open_alls(&format!(
                "[[thread:{FIGMA}]]\n[[event:2026-12-08:maya@brightmoor.co_4k2j9]]\n[[thread:{LENA}]]"
            )),
            0
        );
        // A citation that draws nothing doesn't break the row.
        assert_eq!(
            open_alls(&format!(
                "[[thread:{FIGMA}]]\n[[thread:{NOWHERE}]]\n[[thread:{LENA}]]"
            )),
            1
        );
        // A card with no `Message-ID` can't be searched for, so it isn't counted.
        let mut known = cards();
        known.set(
            Cite::Thread(LENA.to_owned()),
            Some(Card::Thread(ThreadCard {
                message_id: None,
                ..lena()
            })),
        );
        let shown = answered_with(&format!("[[thread:{FIGMA}]]\n[[thread:{LENA}]]"), &known);
        assert_eq!(shown.len(), 2, "two cards and no `Open all`: {shown:?}");
        // An event is a card too.
        assert_eq!(
            answered_with(
                "Tuesday:\n[[event:2026-12-08:maya@brightmoor.co_4k2j9]]",
                &cards()
            ),
            vec![text("Tuesday:"), Shown::Event(standup())]
        );
    }

    #[test]
    fn an_answer_built_on_cut_results_says_so() {
        let search = json!({ "query": "renewal", "limit": 1 });
        let mut cut = step(1, "search_mail", search, "1 thread, more available");
        cut.outcome.as_mut().expect("it ended").cut_short = true;
        let whole = step(2, "read_thread", json!({ "thread_id": FIGMA }), "1 message");
        let answer = format!("One renewal so far:\n[[thread:{FIGMA}]]");
        let messages = [
            asked(1, QUESTION),
            said(2, &answer, ChatState::Done, vec![cut, whole.clone()]),
        ];
        let shown = shown(&messages, &cards(), None);
        assert_eq!(
            shown[2..],
            [
                text("One renewal so far:"),
                Shown::Thread(figma()),
                note("Some results were cut short. Ask to continue for more."),
            ]
        );
        // Nothing is said when every result was whole.
        let messages = [
            asked(1, QUESTION),
            said(2, &answer, ChatState::Done, vec![whole]),
        ];
        assert!(!says(&super::shown(&messages, &cards(), None), "cut short"));
    }

    #[test]
    fn a_step_limit_offers_continue() {
        let steps: Vec<ChatStep> = (1..=40)
            .map(|number| {
                step(
                    number,
                    "search_mail",
                    json!({ "query": "renewal" }),
                    "3 threads",
                )
            })
            .collect();
        let messages = [
            asked(1, QUESTION),
            said(
                2,
                "Here is what I found so far.",
                ChatState::StepLimit,
                steps,
            ),
        ];
        let shown = shown(&messages, &cards(), None);
        assert_eq!(
            shown[2..],
            [
                text("Here is what I found so far."),
                note("Stopped after 40 steps. The answer may be incomplete."),
                Shown::Buttons(vec![("Continue", Action::Continue)]),
            ]
        );
    }

    #[test]
    fn a_stopped_run_keeps_its_text_and_offers_continue() {
        // Its last call never came back.
        let mut cut_off = step(1, "read_thread", json!({ "thread_id": LENA }), "");
        cut_off.outcome = None;
        let messages = [
            asked(1, QUESTION),
            said(
                2,
                "Looking at Lena's lease first.",
                ChatState::Stopped,
                vec![cut_off],
            ),
        ];
        let shown = shown(&messages, &cards(), None);
        assert_eq!(shown.len(), 5, "{shown:?}");
        assert!(
            matches!(&shown[1], Shown::Steps { live: false, lines, .. } if lines.len() == 1),
            "{shown:?}"
        );
        assert_eq!(
            shown[2..],
            [
                text("Looking at Lena's lease first."),
                note("Stopped."),
                Shown::Buttons(vec![("Continue", Action::Continue)]),
            ]
        );

        // Only the chat's last answer has buttons.
        let mut longer = messages.to_vec();
        longer.push(asked(3, "and Figma?"));
        longer.push(said(4, "Figma renews Dec 14.", ChatState::Done, vec![]));
        let shown = super::shown(&longer, &cards(), None);
        assert!(says(&shown, "Stopped."));
        assert!(
            !shown.iter().any(|block| matches!(block, Shown::Buttons(_))),
            "{shown:?}"
        );
    }

    #[test]
    fn a_failure_that_settings_can_fix_links_there() {
        let claude = Choice::Tool(Tool::Claude);
        let failed = |error: AiError| {
            let mut message = said(2, "", ChatState::Failed, vec![]);
            message.note = Some(error.to_string());
            let mut shown = shown(&[asked(1, QUESTION), message], &cards(), None);
            assert_eq!(shown.remove(0), user(QUESTION));
            shown
        };
        let try_again = ("Try again", Action::TryAgain);
        let settings = ("Open AI settings", Action::OpenSettings);
        for fixable in [
            AiError::Off,
            AiError::NothingChosen,
            AiError::NotFound(claude),
            AiError::NotSignedIn(claude),
        ] {
            assert_eq!(
                failed(fixable.clone()),
                vec![
                    note(&fixable.to_string()),
                    Shown::Buttons(vec![try_again.clone(), settings.clone()]),
                ],
                "{fixable:?}"
            );
        }
        for other in [
            AiError::Failed(claude, agent::WENT_QUIET.to_owned()),
            AiError::TimedOut(claude),
            AiError::TooLong,
        ] {
            assert_eq!(
                failed(other.clone()),
                vec![
                    note(&other.to_string()),
                    Shown::Buttons(vec![try_again.clone()]),
                ],
                "{other:?}"
            );
        }
        assert_eq!(
            failed(AiError::NotSignedIn(claude))[0],
            note("Claude Code isn't signed in. In Terminal, run: claude auth login")
        );
        // A failure that says nothing of why still says it failed.
        let messages = [asked(1, QUESTION), said(2, "", ChatState::Failed, vec![])];
        assert!(says(
            &super::shown(&messages, &cards(), None),
            "The agent couldn't answer."
        ));
    }

    #[test]
    fn an_empty_chat_shows_the_four_prompts() {
        assert_eq!(
            shown(&[], &Cards::default(), None),
            vec![Shown::Suggestions]
        );
        assert_eq!(
            SUGGESTIONS,
            [
                "What needs my reply?",
                "What am I waiting on?",
                "Prepare me for today's meetings",
                "What can I clear out?",
            ]
        );
        // A chat with a question in it has none.
        let shown = shown(&[asked(1, SUGGESTIONS[0])], &Cards::default(), None);
        assert_eq!(shown, vec![user(SUGGESTIONS[0])]);
    }

    #[test]
    fn repeated_steps_fold_into_one() {
        let search = json!({ "query": "renewal" });
        let read = json!({ "thread_id": FIGMA });
        let mut steps = vec![
            step(1, "search_mail", search.clone(), "3 threads"),
            step(2, "read_thread", read.clone(), "2 messages"),
            step(3, "search_mail", search.clone(), "3 threads"),
        ];
        steps.extend((4..=8).map(|number| step(number, "read_thread", read.clone(), "2 messages")));
        let searched = tools::step_line("search_mail", &search, Some((true, "3 threads")));
        let read = tools::step_line("read_thread", &read, Some((true, "2 messages")));
        let messages = [
            asked(1, QUESTION),
            said(2, "Two renewals.", ChatState::Done, steps),
        ];
        let shown = shown(&messages, &cards(), None);
        let Shown::Steps {
            folded,
            lines,
            live,
        } = &shown[1]
        else {
            panic!("no steps line: {shown:?}");
        };
        assert_eq!(*folded, format!("{searched} ×2 · {read} ×6"));
        assert_eq!(lines.len(), 8);
        assert_eq!((&lines[0], &lines[1]), (&searched, &read));
        assert!(!live);

        // Lines said once are said as they are, and an answer with no steps has no steps line.
        assert_eq!(
            fold(&[searched.clone(), read.clone()]),
            format!("{searched} · {read}")
        );
        let messages = [
            asked(1, QUESTION),
            said(2, "Two renewals.", ChatState::Done, vec![]),
        ];
        assert_eq!(
            super::shown(&messages, &cards(), None),
            vec![user(QUESTION), text("Two renewals.")]
        );
    }

    #[test]
    fn a_run_under_way_shows_its_last_step_as_working() {
        let search = json!({ "query": "renewal" });
        let searched = tools::step_line("search_mail", &search, Some((true, "3 threads")));
        let running = said(2, "", ChatState::Running, vec![]);
        let mut live = Live {
            message: Some(running.id.clone()),
            question: QUESTION.to_owned(),
            chip: None,
            text: format!("Looking for renewals.\n[[thread:{FIGMA}]]"),
            steps: vec![step(1, "search_mail", search, "3 threads")],
            waiting_for_place: false,
        };
        let messages = [asked(1, QUESTION), running];
        // What the page has is newer than what the store read: its text, its cards and its
        // steps, with the steps line last.
        assert_eq!(
            shown(&messages, &cards(), Some(&live)),
            vec![
                user(QUESTION),
                text("Looking for renewals."),
                Shown::Thread(figma()),
                Shown::Steps {
                    folded: searched.clone(),
                    lines: vec![searched],
                    live: true,
                },
            ]
        );

        // Before its first call, and while it waits for a place.
        live.steps.clear();
        live.text.clear();
        let working = |live: &Live| match shown(&messages, &cards(), Some(live)).pop() {
            Some(Shown::Steps {
                folded, live: true, ..
            }) => folded,
            other => panic!("no live steps line: {other:?}"),
        };
        assert_eq!(working(&live), "Thinking");
        live.waiting_for_place = true;
        assert_eq!(working(&live), "Waiting for another AI request to finish");

        // A question on its way into the store is shown at once, with its chip.
        live.message = None;
        live.chip = Some("This thread: Re: lease renewal".to_owned());
        assert_eq!(
            shown(&[], &cards(), Some(&live)),
            vec![
                Shown::User {
                    text: QUESTION.to_owned(),
                    chip: Some("This thread: Re: lease renewal".to_owned()),
                },
                Shown::Steps {
                    folded: "Starting".to_owned(),
                    lines: Vec::new(),
                    live: true,
                },
            ]
        );

        // A run this page doesn't have (the account's other tab) still reads as working.
        let shown = shown(&messages, &cards(), None);
        assert!(
            matches!(shown.last(), Some(Shown::Steps { live: true, .. })),
            "{shown:?}"
        );
        assert!(!shown.iter().any(|block| matches!(block, Shown::Buttons(_))));
    }

    #[test]
    fn a_question_sent_with_threads_says_so() {
        let mut one = asked(1, "what does she want?");
        one.context = vec![ThreadId::new(LENA)];
        let mut many = asked(3, "which of these can wait?");
        many.context = vec![
            ThreadId::new(LENA),
            ThreadId::new(FIGMA),
            ThreadId::new(NOWHERE),
        ];
        let chips = |cards: &Cards| -> Vec<Option<String>> {
            shown(&[one.clone(), many.clone()], cards, None)
                .into_iter()
                .map(|block| match block {
                    Shown::User { chip, .. } => chip,
                    other => panic!("not a question: {other:?}"),
                })
                .collect()
        };
        assert_eq!(
            chips(&cards()),
            [
                Some("This thread: Re: lease renewal".to_owned()),
                Some("3 selected threads".to_owned()),
            ]
        );
        // Until the store has said the thread's subject, the chip goes without it.
        assert_eq!(chips(&Cards::default())[0], Some("This thread".to_owned()));
        // The store is asked about a thread a question was sent with alone, and about every
        // citation, each once.
        let answer = said(
            2,
            &format!("[[thread:{FIGMA}]] [[thread:{LENA}]] [[thread:{FIGMA}]]"),
            ChatState::Done,
            vec![],
        );
        assert_eq!(
            cited(&[one.clone(), answer, many.clone()], None),
            vec![
                Cite::Thread(FIGMA.to_owned()),
                Cite::Thread(LENA.to_owned())
            ]
        );

        // The chip before sending names the one thread by its subject.
        let lease = (LENA.to_owned(), "Re: lease renewal".to_owned());
        let plan = (FIGMA.to_owned(), "Your plan renews Dec 14".to_owned());
        assert_eq!(chip_label(&[]), None);
        assert_eq!(
            chip_label(std::slice::from_ref(&lease)),
            Some("This thread: Re: lease renewal".to_owned())
        );
        assert_eq!(
            chip_label(&[lease, plan]),
            Some("2 selected threads".to_owned())
        );
        assert_eq!(
            chip_label(&[(LENA.to_owned(), " ".to_owned())]),
            Some("This thread".to_owned())
        );
    }

    #[test]
    fn a_title_is_the_question_cut_at_a_word() {
        assert_eq!(title_of(QUESTION), "are there renewal emails I haven't…");
        assert!(title_of(QUESTION).chars().count() <= 40);
        // A short question is its own title, on one line.
        assert_eq!(title_of("What needs my reply?"), "What needs my reply?");
        assert_eq!(
            title_of("  what did Lena\n\tsay about the lease? "),
            "what did Lena say about the lease?"
        );
        // Exactly 40 characters fit, and 41 don't.
        let forty = "what did Lena Ortiz say about the lease?";
        assert_eq!(forty.chars().count(), 40);
        assert_eq!(title_of(forty), forty);
        assert_eq!(
            title_of(&format!("{forty}?")),
            "what did Lena Ortiz say about the…"
        );
        // One word too long for a title is cut inside.
        let word = "é".repeat(60);
        assert_eq!(title_of(&word), format!("{}…", "é".repeat(39)));
        assert_eq!(title_of(" \n "), "");
    }

    #[test]
    fn a_question_is_trimmed_and_cut_to_4000_characters() {
        assert_eq!(question("  \n\t "), None);
        assert_eq!(
            question("  what did Lena say?\n"),
            Some("what did Lena say?".to_owned())
        );
        let long = "é".repeat(MAX_QUESTION + 500);
        assert_eq!(
            question(&long).map(|cut| cut.chars().count()),
            Some(MAX_QUESTION)
        );
        assert_eq!(MAX_QUESTION, 4_000);
    }

    #[test]
    fn the_turns_before_a_question_are_the_ones_that_said_something() {
        let mut failed = said(4, "", ChatState::Failed, vec![]);
        failed.note = Some("Claude Code failed: it went quiet".to_owned());
        let messages = [
            asked(1, QUESTION),
            said(
                2,
                &format!("One renewal is waiting:\n[[thread:{FIGMA}]]"),
                ChatState::Done,
                vec![step(
                    1,
                    "search_mail",
                    json!({ "query": "renewal" }),
                    "3 threads",
                )],
            ),
            asked(3, "and from Lena?"),
            failed,
            asked(5, "Try that again"),
            said(6, "", ChatState::Running, vec![]),
        ];
        let turns = turns(&messages, 5);
        let roles: Vec<agent::Role> = turns.iter().map(|turn| turn.role).collect();
        assert_eq!(
            roles,
            [agent::Role::User, agent::Role::Assistant, agent::Role::User]
        );
        assert_eq!(turns[0].text, QUESTION);
        assert_eq!(
            turns[1].text,
            format!("One renewal is waiting:\n[[thread:{FIGMA}]]")
        );
        assert_eq!(turns[2].text, "and from Lena?");
    }

    #[test]
    fn an_event_says_when_it_is() {
        let at = |written: &str| -> Zoned {
            written
                .parse::<jiff::civil::DateTime>()
                .expect("a time")
                .to_zoned(TimeZone::UTC)
                .expect("a time there")
        };
        assert_eq!(
            when(&at("2026-12-08T10:00"), &at("2026-12-08T11:00"), false),
            "Tue, Dec 8, 10:00 AM – 11:00 AM"
        );
        assert_eq!(
            when(&at("2026-12-08T22:30"), &at("2026-12-09T01:00"), false),
            "Tue, Dec 8, 10:30 PM – Wed, Dec 9, 1:00 AM"
        );
        assert_eq!(
            when(&at("2026-12-08T00:00"), &at("2026-12-09T00:00"), true),
            "Tue, Dec 8, all day"
        );
    }

    #[test]
    fn debug_shows_lengths_and_none_of_the_words() {
        let answer = format!("Lena's lease:\n[[thread:{LENA}]]\n[[thread:{FIGMA}]]");
        let mut failed = said(4, "", ChatState::Failed, vec![]);
        failed.note = Some(AiError::Off.to_string());
        let messages = [
            asked(1, QUESTION),
            said(
                2,
                &answer,
                ChatState::Done,
                vec![step(
                    1,
                    "search_mail",
                    json!({ "query": "lease" }),
                    "3 threads",
                )],
            ),
            asked(3, "and Tuesday?"),
            failed,
        ];
        let shown = format!(
            "{:?} {:?}",
            shown(&messages, &cards(), None),
            Card::Event(standup())
        );
        for word in [
            "renewal",
            "Lena",
            "lease",
            "Figma",
            "Dec",
            "Tuesday",
            "figma.com",
            "walkthrough",
            "search",
            "AI is off",
        ] {
            assert!(!shown.contains(word), "{word} in {shown}");
        }
        assert!(shown.contains("Open AI settings"), "{shown}");
    }
}
