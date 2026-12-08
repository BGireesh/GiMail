//! The Agent view: a chat about this account's mail and calendar, beside Mail and Calendar.
//!
//! The user asks, Claude Code answers by calling read-only tools Exo serves
//! ([`exo_ai::agent`]), and every thread or event the answer names is a card drawn from the
//! account's store. Chats are kept in that store.
//!
//! This file holds what the rest of the app shares with the view: what it can be asked to do
//! ([`Action`]), its state on [`Mail`](crate::Mail) ([`Agent`]), and opening, closing and drawing
//! it. The view is an overlay on the page, as the week view is: it covers everything right of the
//! rail, and the list and the conversation under it are as they were when it closes. Its keys
//! are in `keys` and what it shows while the agent can't run in `gate`. Its tools are in
//! `tools`. A chat's messages become the blocks the view draws in `chat`, with `cite` and
//! `markdown`, and a question is run and kept in `runs`, with what the run is told in `prompt`.
//! The drawing is in `view`, with the list of chats in `chats_list`, the cards in `cards`, the
//! steps line in `steps` and the input box in `input`: `view` reports what the user did, and
//! [`Mail::agent_show`] carries it out. Opening a link on the web and deleting a chat are asked
//! about first ([`Prompt`]), in the app's alert, over the view.
//!
//! What the agent did or proposed is an act (`acts`): a row in the store, drawn as a card
//! under the answer it was made for (`act_cards`), whose buttons are carried out in `press`.
//! The tools that act are listed and run only when the user has let the agent act on this
//! device.
//!
//! What the view shows is read from the account's store, off the frame: [`Mail::agent_tick`]
//! asks for the list of chats, the messages of the chat that shows and a card for each thread
//! and event its answers cite, and each answer is taken in when it arrives. Only this tab's
//! account is ever read. The text of a store's error is never logged from here: it may repeat
//! what was being read or written.

mod act_cards;
mod acts;
mod cards;
mod chat;
mod chats_list;
mod cite;
mod gate;
mod input;
mod keys;
mod markdown;
mod press;
mod prompt;
mod runs;
mod steps;
mod tools;
mod view;

pub(crate) use keys::register;

use std::{
    cell::OnceCell,
    collections::{HashMap, HashSet},
    sync::{Arc, atomic::AtomicBool},
    time::{Duration, Instant},
};

use egui::{Order, Rect, Sense, UiBuilder};
use exo_ai::{
    Choice,
    agent::{IDLE_LIMIT, TOOL_LIMIT},
};
use exo_commands::{Region, Toast};
use exo_store::{ActId, ActState, Chat, ChatId, ChatMessage, ChatRole, ChatState, ThreadId};
use jiff::civil::Date;

pub(crate) use self::keys::Keys;
use self::{
    acts::Press,
    chat::{Cards, Found, Shown},
    cite::Cite,
    runs::Running,
};
use crate::{
    Mail, calendar, commands, settings,
    tabs::{Route, View},
};

/// How many times in a row the chat that shows may fail to be read before the view says so and
/// stops asking, until `Retry`.
const READ_TRIES: u8 = 3;

/// What the view says in place of a chat the store couldn't be read for.
const UNREAD: &str = "Couldn't load this chat.";

/// What the line under the input box says after a question couldn't be put in the store.
const UNSAVED: &str = "That couldn't be saved. Try again.";

/// What the line under the input box says while the chat that shows is being read.
const LOADING: &str = "Loading this chat…";

/// How often a chat is read again while its answer is being written by a run that isn't this
/// page's: this account's other tab's.
const POLL: Duration = Duration::from_secs(1);

/// How long an answer that another tab's run is writing may stay exactly as it is before this
/// page takes it as left behind, with no run working on it: as long as a run may go without
/// progress and one tool call may take, and half a minute more.
const LEFT_BEHIND: Duration = Duration::from_secs(IDLE_LIMIT.as_secs() + TOOL_LIMIT.as_secs() + 30);

/// What an answer that is being written looked like when it was read: enough to tell whether
/// it has changed since.
struct Seen {
    /// What it said.
    text: String,
    /// How many tool calls it had made.
    steps: usize,
    /// How many of them had ended.
    ended: usize,
}

impl Seen {
    /// How `message` looks now.
    fn of(message: &ChatMessage) -> Self {
        Self {
            text: message.text.clone(),
            steps: message.steps.len(),
            ended: Self::ended(message),
        }
    }

    /// Whether `message` still looks like this.
    fn is(&self, message: &ChatMessage) -> bool {
        self.steps == message.steps.len()
            && self.ended == Self::ended(message)
            && self.text == message.text
    }

    /// How many of `message`'s tool calls have ended.
    fn ended(message: &ChatMessage) -> usize {
        message
            .steps
            .iter()
            .filter(|step| step.outcome.is_some())
            .count()
    }
}

/// An answer another tab's run is writing in the chat that shows, as this page watches it.
struct Watched {
    /// The answer's message.
    message: String,
    /// What it looked like when it last changed.
    seen: Seen,
    /// When that was first read.
    since: Instant,
}

/// Something the Agent view does.
#[derive(Clone, PartialEq, Eq)]
pub(crate) enum Action {
    /// `3`, the rail's third row, `Open Agent`: show the view.
    Open,
    /// `1`, Escape, `Close Agent`: back to the page under it.
    Close,
    /// ⌘N, `+ New chat`: an empty chat.
    NewChat,
    /// Show this chat.
    Show(ChatId),
    /// Enter in the input box: send what's typed.
    Send,
    /// Escape while a run is under way, or its `Stop`: end the run.
    Stop,
    /// Enter or `/`: put the keyboard in the input box.
    FocusInput,
    /// Escape in the input box: give the keyboard back to the transcript.
    LeaveInput,
    /// Send the empty chat's suggested prompt at this index.
    Suggest(usize),
    /// A stopped or limited answer's `Continue`.
    Continue,
    /// A failed answer's `Try again`: answer the last question again.
    TryAgain,
    /// The chats list's `Rename`: edit this chat's title in place.
    Rename(ChatId),
    /// The chats list's `Delete`: ask whether to delete this chat.
    AskDelete(ChatId),
    /// Delete this chat, stopping its run first: what the answer to [`Action::AskDelete`] does.
    Delete(ChatId),
    /// A button of the view's prompt, by its place: `Open` or `Delete` is 0 and `Cancel` is 1.
    Answer(usize),
    /// An arrow key or Tab in the view's prompt: move its selection by this many buttons.
    PromptSelect(isize),
    /// A narrow window's `Chats`, and the palette's `Chats…`: show the list of chats over the
    /// view, or put it away.
    Chats,
    /// `Retry`, under a chat that couldn't be read: read it again.
    Retry,
    /// A thread card: open that conversation in Mail.
    OpenThread(ThreadId),
    /// An event card: open that event in the calendar.
    OpenEvent {
        /// The event's key.
        key: String,
        /// The day it is on.
        day: Date,
    },
    /// `Open all N as a search`: search Mail for the cards' messages, by their `Message-ID`s.
    OpenAll(Vec<String>),
    /// The context chip's `×`: the next question goes without it.
    DropChip,
    /// A gate's or a failure's `Open AI settings`.
    OpenSettings,
    /// A button on an act's card: `Undo`, or a proposal's `Approve` and the like.
    Act(ActId, Press),
    /// One of the follow-ups under the chat's last answer, by its place: send it.
    Next(usize),
    /// The header's `Read only` switch: let the agent act on this device, which is asked about
    /// first, or only look.
    MayAct(bool),
    /// A toast's `Open`, after a run ended while the user was elsewhere: show the view, and
    /// this chat in it.
    OpenChat(ChatId),
}

/// Shows which action it is, and nothing it carries: a chat's id, a thread's, an event's key
/// and a search's `Message-ID`s all say something of the user's mail.
impl std::fmt::Debug for Action {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Open => "Open",
            Self::Close => "Close",
            Self::NewChat => "NewChat",
            Self::Show(_) => "Show",
            Self::Send => "Send",
            Self::Stop => "Stop",
            Self::FocusInput => "FocusInput",
            Self::LeaveInput => "LeaveInput",
            Self::Suggest(_) => "Suggest",
            Self::Continue => "Continue",
            Self::TryAgain => "TryAgain",
            Self::Rename(_) => "Rename",
            Self::AskDelete(_) => "AskDelete",
            Self::Delete(_) => "Delete",
            Self::Answer(_) => "Answer",
            Self::PromptSelect(_) => "PromptSelect",
            Self::Chats => "Chats",
            Self::Retry => "Retry",
            Self::OpenThread(_) => "OpenThread",
            Self::OpenEvent { .. } => "OpenEvent",
            Self::OpenAll(_) => "OpenAll",
            Self::DropChip => "DropChip",
            Self::OpenSettings => "OpenSettings",
            Self::Act(..) => "Act",
            Self::Next(_) => "Next",
            Self::MayAct(_) => "MayAct",
            Self::OpenChat(_) => "OpenChat",
        })
    }
}

/// What the view asks before it does something that can't be taken back, in the app's alert.
enum Prompt {
    /// A click on a link in an answer: whether to open this address in the browser.
    OpenLink {
        /// The address, whole.
        url: String,
        /// The selected button: `Open` is 0 and `Cancel` is 1.
        selected: usize,
    },
    /// The chats list's `Delete`: whether to delete this chat.
    DeleteChat {
        /// The chat.
        chat: ChatId,
        /// Its title.
        title: String,
        /// The selected button: `Delete` is 0 and `Cancel` is 1.
        selected: usize,
    },
    /// The `Read only` switch, turned off: whether to let the agent make changes.
    LetAct {
        /// The selected button: `Allow` is 0 and `Cancel` is 1.
        selected: usize,
    },
}

/// Shows which prompt it is and how long its text is, and no address or title.
impl std::fmt::Debug for Prompt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::OpenLink { url, selected } => f
                .debug_struct("OpenLink")
                .field("url", &url.chars().count())
                .field("selected", selected)
                .finish(),
            Self::DeleteChat {
                title, selected, ..
            } => f
                .debug_struct("DeleteChat")
                .field("title", &title.chars().count())
                .field("selected", selected)
                .finish_non_exhaustive(),
            Self::LetAct { selected } => f
                .debug_struct("LetAct")
                .field("selected", selected)
                .finish(),
        }
    }
}

impl Prompt {
    /// The link prompt's title and buttons.
    const OPEN: (&'static str, [&'static str; 2]) = ("Open this link?", ["Open", "Cancel"]);
    /// The delete prompt's title and buttons, and what it says under the chat's title.
    const DELETE: (&'static str, [&'static str; 2]) = ("Delete this chat?", ["Delete", "Cancel"]);
    const DELETE_TEXT: &'static str = "It can't be undone.";
    /// The title and buttons of the prompt that lets the agent act.
    const LET: (&'static str, [&'static str; 2]) =
        ("Let the agent make changes?", ["Allow", "Cancel"]);
    /// What that prompt says, a paragraph to a line.
    const LET_TEXT: [&'static str; 2] = [
        "It can label, snooze, star and mark mail, write drafts and add notes on its own. Each shows as a card you can undo.",
        "Sending, deleting and calendar changes always ask you first.",
    ];

    /// The selected button.
    fn selected(&self) -> usize {
        match self {
            Self::OpenLink { selected, .. }
            | Self::DeleteChat { selected, .. }
            | Self::LetAct { selected } => *selected,
        }
    }

    /// Moves the selection by `step` buttons, round the two.
    fn select(&mut self, step: isize) {
        match self {
            Self::OpenLink { selected, .. }
            | Self::DeleteChat { selected, .. }
            | Self::LetAct { selected } => {
                *selected = exo_ui::Alert::move_selection(*selected, 2, step, true);
            }
        }
    }

    /// The prompt's title, its buttons, and the paragraphs of its text. The first paragraph is
    /// the link's address or the chat's title, which may be one long word.
    fn says(&self) -> (&'static str, [&'static str; 2], Vec<&str>) {
        match self {
            Self::OpenLink { url, .. } => (Self::OPEN.0, Self::OPEN.1, vec![url.as_str()]),
            Self::DeleteChat { title, .. } => (
                Self::DELETE.0,
                Self::DELETE.1,
                vec![title.as_str(), Self::DELETE_TEXT],
            ),
            Self::LetAct { .. } => (Self::LET.0, Self::LET.1, Self::LET_TEXT.to_vec()),
        }
    }
}

/// The Agent view's state on a page.
#[derive(Default)]
pub(crate) struct Agent {
    /// Whether the view is up.
    pub(crate) open: bool,
    /// The chat it shows. `None` is a new chat nothing has been sent in.
    pub(crate) chat: Option<ChatId>,
    /// Whether the input box has the keyboard, and not the transcript or the list of chats.
    input: bool,
    /// Where the gate's `Open AI settings` was drawn last frame, if it was.
    gate_button: Option<Rect>,
    /// What is typed in the input box.
    typed: String,
    /// The threads the next question goes with, each an id and its subject: what the user was
    /// looking at when the view was opened.
    chip: Vec<(String, String)>,
    /// The account's chats, newest first, as the store last listed them.
    chats: Vec<Chat>,
    /// Raised whenever the list of chats may have changed.
    chats_version: u64,
    /// The version of the list the store was last asked for.
    chats_asked: Option<u64>,
    /// The version of the list the store last answered for, with the list or with an error.
    chats_read: Option<u64>,
    /// The messages of the chat `held` names.
    messages: Vec<ChatMessage>,
    /// The chat `messages` is of. Not the chat that shows while that one is being read.
    held: Option<ChatId>,
    /// Raised whenever what was read of the chat that shows is older than what is known here.
    messages_version: u64,
    /// The chat and the version the store was last asked for.
    messages_asked: Option<(ChatId, u64)>,
    /// When the chat that shows was last read again for another tab's run.
    polled: Option<Instant>,
    /// The answer another tab's run is writing in the chat that shows, and since when it has
    /// been as it is.
    watched: Option<Watched>,
    /// How long such an answer may stay as it is, when that isn't [`LEFT_BEHIND`] (for tests).
    left_behind_after: Option<Duration>,
    /// The answers the store has as running that this page takes as stopped, by their
    /// messages' ids: `None` for one of this page's own runs whose ending couldn't be written,
    /// and for one that stayed as it was for too long, what it looked like then. One that has
    /// changed since is running after all.
    left_behind: HashMap<String, Option<Seen>>,
    /// When the chat that shows may be asked for again, after the store couldn't be read.
    messages_retry: Option<Instant>,
    /// How many times in a row the store couldn't be read for the chat that shows. At
    /// [`READ_TRIES`] the view says so and asks no more, until `Retry`.
    failed_reads: u8,
    /// What the line under the input box says of a question that couldn't be put in the store,
    /// until the next is sent or another chat shows.
    unsent: Option<&'static str>,
    /// What the view is asking, over itself: whether to open a link, to delete a chat, or to
    /// let the agent act.
    prompt: Option<Prompt>,
    /// The chats a run of this page's ended in while the user wasn't looking, or left something
    /// to approve in, until each is shown. Kept here and nowhere else: a relaunch forgets them.
    unseen: HashSet<ChatId>,
    /// How many runs have ended whose chats the store is still being read for, to tell whether
    /// each is one the user hasn't seen.
    ending: usize,
    /// Raised whenever the chat that shows, its run or its cards may have changed.
    stamp: u64,
    /// The [`stamp`](Self::stamp) the chat's citations were last looked through at.
    cited_at: Option<u64>,
    /// What the store said of the citations of the chat that shows.
    cards: Cards,
    /// Raised when `cards` is emptied, so an answer for another chat's citation is dropped.
    cards_version: u64,
    /// The citations the store is being asked about.
    looking: HashSet<Cite>,
    /// This page's runs, by their numbers. A chat has at most one.
    runs: HashMap<u64, Running>,
    /// The next run's number.
    next_run: u64,
    /// The run that is making the new chat that shows, until the store has the chat.
    new_run: Option<u64>,
    /// The AI choice's word the user was last told mail is sent to, once the store has said:
    /// `Some(None)` when they never were.
    notice: Option<Option<String>>,
    /// Whether the store has been asked for `notice`.
    notice_asked: bool,
    /// The acts of the chat that shows, and the presses of their cards' buttons in flight.
    acts: press::Acts,
    /// Whether the user lets the agent act on this device: the account's word, shared with the
    /// account's other pages and read by the task of each run when the run starts, taken up
    /// the first time the page needs it (`runs`).
    may_act: OnceCell<Arc<AtomicBool>>,
    /// How the view looks: its scroll, its unfolded steps, the title being edited.
    view: view::State,
}

impl Mail {
    /// Carries out something the Agent view does. Opening and closing it, moving the keyboard
    /// in and out of its input box, showing a chat, renaming one, opening what a card names
    /// and opening the AI settings are here, and sending, stopping and deleting are in `runs`.
    pub(crate) fn agent_run(&mut self, action: Action, now: f64) {
        match action {
            // Over the page as it is: a conversation open in Mail stays open under the view.
            // The week view closes first, an event's details with it, and so do the settings
            // menu and the folder drawer, which the view would cover. The keyboard goes to the
            // input box. What the user was looking at goes with the next question.
            Action::Open => {
                if !self.agent.open {
                    self.agent.chip = self.agent_looking_at();
                }
                self.calendar_run(calendar::Action::CloseWeek);
                self.settings.hide();
                self.folders.close();
                self.agent.open = true;
                self.agent.input = true;
            }
            Action::Close => self.agent_close(),
            Action::NewChat => {
                self.agent_show_chat(None);
                self.agent.unsent = None;
                self.agent.view.put_list_away();
                self.agent.input = true;
            }
            // A chat the store doesn't have shows as a new one, once the store has said so. A
            // narrow window's list of chats is put away once one is picked.
            Action::Show(chat) => {
                self.agent_show_chat(Some(chat));
                self.agent.unsent = None;
                self.agent.view.put_list_away();
            }
            Action::Chats => self.agent.view.toggle_list(),
            Action::Retry => {
                self.agent.failed_reads = 0;
                self.agent.messages_retry = None;
                self.agent.messages_asked = None;
                self.agent.messages_version += 1;
            }
            Action::FocusInput => {
                self.agent.view.list.renaming = None;
                self.agent.input = true;
            }
            // Escape while a title is being edited leaves the title as it was, and no more.
            Action::LeaveInput => {
                if self.agent.view.list.renaming.take().is_none() {
                    self.agent.input = false;
                }
            }
            Action::OpenSettings => self.run(
                commands::Action::Settings(settings::Action::Open(settings::Dialog::Ai)),
                now,
            ),
            // What isn't sent stays typed. What is sent shows: the transcript goes back to its
            // end, wherever it was scrolled.
            Action::Send => {
                let typed = self.agent.typed.clone();
                if self.agent_send(&typed, true) {
                    self.agent.typed.clear();
                    self.agent.view.follow();
                }
            }
            // A click on a prompt or a button took the keyboard from the box, as a click
            // anywhere outside it does. It goes back, for the next question.
            Action::Suggest(at) => {
                if let Some(prompt) = chat::SUGGESTIONS.get(at)
                    && self.agent_send(prompt, false)
                {
                    self.agent.view.follow();
                }
                self.agent.input = true;
            }
            // Not with what the user is looking at: that belongs to the next question they
            // type, and stays for it.
            Action::Continue => {
                if self.agent_ask(runs::CONTINUE, Vec::new(), false) {
                    self.agent.view.follow();
                }
                self.agent.input = true;
            }
            // The question is in the chat already, with the threads it went with.
            Action::TryAgain => {
                if self.agent_ask_again() {
                    self.agent.view.follow();
                }
                self.agent.input = true;
            }
            Action::Stop => self.agent_stop(),
            // Asked first, with the chat's title: a deleted chat can't be brought back.
            Action::AskDelete(chat) => {
                let title = self
                    .agent
                    .chats
                    .iter()
                    .find(|listed| listed.id == chat)
                    .map(|listed| listed.title.clone());
                if let Some(title) = title {
                    self.agent.prompt = Some(Prompt::DeleteChat {
                        chat,
                        title,
                        selected: 0,
                    });
                }
            }
            Action::Delete(chat) => {
                self.agent.unseen.remove(&chat);
                self.agent_delete(&chat);
            }
            Action::Answer(button) => match (self.agent.prompt.take(), button) {
                (Some(Prompt::OpenLink { url, .. }), 0) => self.open_url(&url),
                (Some(Prompt::DeleteChat { chat, .. }), 0) => {
                    self.agent_run(Action::Delete(chat), now);
                }
                // The next question's run may act. One under way goes on as it began.
                (Some(Prompt::LetAct { .. }), 0) => {
                    self.account
                        .update_device_settings(|device| device.agent_may_act = true);
                    self.agent_note_may_act();
                }
                // `Cancel`, and an answer to a prompt that is gone.
                _ => {}
            },
            Action::PromptSelect(step) => {
                if let Some(prompt) = self.agent.prompt.as_mut() {
                    prompt.select(step);
                }
            }
            Action::DropChip => self.agent.chip.clear(),
            // The title is edited in the chat's row, which has the keyboard until Enter or
            // Escape.
            Action::Rename(chat) => {
                let title = self
                    .agent
                    .chats
                    .iter()
                    .find(|listed| listed.id == chat)
                    .map(|listed| listed.title.clone());
                if let Some(title) = title {
                    self.agent.input = false;
                    self.agent.view.list.rename(chat, &title);
                }
            }
            // The conversation opens in Mail, over the list that is there. The chat stays the
            // view's, for `3` to come back to.
            Action::OpenThread(thread) => {
                self.agent_close();
                self.open_thread(thread.as_str().to_owned());
            }
            // The week view takes the view's place, on the event's day, with its details.
            Action::OpenEvent { key, day } => {
                self.agent_close();
                self.calendar_open_event_link(&key, Some(day));
            }
            Action::OpenAll(ids) => {
                if let Some((query, _)) = cards::search(&ids) {
                    self.agent_search(query);
                }
            }
            // The keyboard stays where it was: a card's button is pressed with the pointer.
            Action::Act(id, press) => {
                let at = self.clock.now().timestamp();
                self.agent_press(id, press, at);
            }
            // Sent as it is offered, and not with what the user is looking at, which stays for
            // the next question they type, as it does for `Continue`.
            Action::Next(at) => {
                let asked = self
                    .agent_shown()
                    .into_iter()
                    .find_map(|block| match block {
                        Shown::Next(mut labels) if at < labels.len() => {
                            Some(labels.swap_remove(at))
                        }
                        _ => None,
                    });
                if let Some(asked) = asked
                    && self.agent_ask(&asked, Vec::new(), false)
                {
                    self.agent.view.follow();
                }
                self.agent.input = true;
            }
            // Letting the agent act is asked about first, with `Cancel` selected, so Enter
            // changes nothing. Going back to only looking is not: it takes nothing from the
            // user. Either way the setting is read for the runs that start from now on: the
            // next question's, and one that was sent already and is still waiting for a place.
            Action::MayAct(may) => {
                if may {
                    self.agent.prompt = Some(Prompt::LetAct { selected: 1 });
                } else {
                    self.account
                        .update_device_settings(|device| device.agent_may_act = false);
                    self.agent_note_may_act();
                }
                self.agent.input = true;
            }
            Action::OpenChat(chat) => {
                if !self.agent.open {
                    self.agent_run(Action::Open, now);
                }
                self.agent_run(Action::Show(chat), now);
            }
        }
    }

    /// Closes the view and shows `query` as a search in Mail, over the list that is there.
    fn agent_search(&mut self, query: String) {
        self.agent_close();
        let route = Route {
            thread: None,
            view: View::Search(Some(query)),
            ..self.route()
        };
        self.go_to_route(&route);
    }

    /// Gives `chat` the title `title`, here and in the store.
    fn agent_rename(&mut self, chat: ChatId, title: String) {
        if let Some(listed) = self.agent.chats.iter_mut().find(|listed| listed.id == chat) {
            listed.title.clone_from(&title);
        }
        // A list the store was asked for before this has the old title: it is dropped.
        self.agent.chats_version += 1;
        let (store, ui) = (self.account.loader().store, self.ui_sender());
        self.account.runtime().spawn(async move {
            if store.rename_chat(&chat, &title).await.is_err() {
                log::warn!("agent: a chat couldn't be renamed in the store");
            }
            ui.send(|mail| mail.agent.chats_version += 1);
        });
    }

    /// Takes a click on a link of an answer. A `mailto` address starts a new message to it, as
    /// a click on one in a mail does, and the message shows who it is to before anything is
    /// sent. An address on the web is asked about first, with the whole of it to read
    /// ([`Prompt::OpenLink`]): what an answer says a link is and where the link goes are both
    /// the agent's words, and the agent has read mail anyone may have sent. The link is one an
    /// answer may have ([`markdown`]), so it is one of the two.
    fn agent_open_link(&mut self, url: &str) {
        if url
            .get(..7)
            .is_some_and(|scheme| scheme.eq_ignore_ascii_case("mailto:"))
        {
            self.agent_close();
            self.compose_mailto(url, false);
        } else {
            // `Cancel` is selected, so Enter opens nothing.
            self.agent.prompt = Some(Prompt::OpenLink {
                url: url.to_owned(),
                selected: 1,
            });
        }
    }

    /// Sends `typed` with what the user was looking at, which then belongs to that question
    /// and no later one. `by_hand` is whether the user typed it, and not a prompt's row.
    /// Returns whether it was sent.
    fn agent_send(&mut self, typed: &str, by_hand: bool) -> bool {
        let sent = self.agent_ask(typed, self.agent.chip.clone(), by_hand);
        if sent {
            self.agent.chip.clear();
        }
        sent
    }

    /// What the user is looking at as the view opens over it: the conversation that is open,
    /// or else the threads that are selected. Each is an id and its subject.
    fn agent_looking_at(&self) -> Vec<(String, String)> {
        if let Some(open) = &self.thread {
            // A conversation whose mail hasn't been read yet has its row's subject.
            let subject = match open.detail() {
                Some(detail) => detail.subject.clone(),
                None => self
                    .inbox
                    .threads()
                    .iter()
                    .find(|row| row.id == open.id())
                    .map(|row| row.subject.clone())
                    .unwrap_or_default(),
            };
            return vec![(open.id().to_owned(), subject)];
        }
        if !self.inbox.is_selecting() {
            return Vec::new();
        }
        crate::actionable(None, &self.inbox)
            .into_iter()
            .map(|row| (row.id.clone(), row.subject.clone()))
            .collect()
    }

    /// Shows `chat`, or a new chat for `None`. What was read for the chat that showed is
    /// dropped, and a run in it goes on.
    fn agent_show_chat(&mut self, chat: Option<ChatId>) {
        if chat.is_some() && self.agent.chat == chat {
            return;
        }
        self.agent.chat = chat;
        self.agent.new_run = None;
        self.agent.messages.clear();
        self.agent.held = None;
        // A chat shown again is read again: what was asked for it before was dropped above.
        self.agent.messages_version += 1;
        self.agent.polled = None;
        self.agent.watched = None;
        self.agent.messages_retry = None;
        self.agent.failed_reads = 0;
        self.agent.stamp += 1;
        self.agent.cards.clear();
        self.agent.cards_version += 1;
        self.agent.looking.clear();
        // The acts held are another chat's until this one's are read, and draw nothing.
        self.agent.acts.changed();
    }

    /// The messages of the chat that shows, as far as they have been read: none for a new chat,
    /// and none while a chat is being read.
    fn agent_messages(&self) -> &[ChatMessage] {
        if self.agent.chat.is_some() && self.agent.held == self.agent.chat {
            &self.agent.messages
        } else {
            &[]
        }
    }

    /// Whether the chat that shows is a stored one whose messages haven't been read yet.
    fn agent_unread(&self) -> bool {
        self.agent.chat.is_some() && self.agent.held != self.agent.chat
    }

    /// Whether the store couldn't be read for the chat that shows, [`READ_TRIES`] times in a
    /// row, and isn't asked again until `Retry`.
    fn agent_unreadable(&self) -> bool {
        self.agent_unread() && self.agent.failed_reads >= READ_TRIES
    }

    /// The chat that shows, as the blocks the view draws. Empty while a chat is being read, and
    /// for one that couldn't be read a line that says so over `Retry`.
    pub(crate) fn agent_shown(&self) -> Vec<Shown> {
        if self.agent_unreadable() {
            return vec![
                Shown::Note(UNREAD.to_owned()),
                Shown::Buttons(vec![("Retry", Action::Retry)]),
            ];
        }
        if self.agent_unread() {
            return Vec::new();
        }
        let (messages, cards) = (self.agent_messages(), &self.agent.cards);
        let acts = self.agent.acts.of(self.agent.chat.as_ref());
        // The acts' cards are drawn as of now, and drawn again when one of them is due to
        // say something else.
        let now = self.agent_acts_now(acts);
        let mut shown = match self.agent_starting_again() {
            // The question being answered again is in the chat already. Until its new answer
            // is in the store, only the line that says a run is starting is added.
            Some(live) => {
                let mut shown = chat::shown_with(messages, cards, acts, None, now);
                shown.extend(chat::shown(&[], cards, Some(live)).pop());
                shown
            }
            None => chat::shown_with(messages, cards, acts, self.agent_live(), now),
        };
        // An answer's buttons send, and nothing can be sent here while a run of this page's is
        // under way: the answer before a question on its way into the store has none.
        // The follow-ups under the last answer send too, and go with the buttons.
        if self.agent_live().is_some() {
            shown.retain(|block| !matches!(block, Shown::Buttons(_) | Shown::Next(_)));
        }
        // A card that asks for a yes has no buttons while the chat's run is under way. That
        // is seen to where the blocks are made, but for the line added above.
        chat::hold(&mut shown);
        // A card whose button was pressed has none until the press has ended, so that it
        // can't be pressed again while what it does is under way.
        for block in &mut shown {
            if let Shown::Act { card, buttons } = block
                && self.agent.acts.pressing(&card.id)
            {
                *buttons = false;
            }
        }
        shown
    }

    /// Asks the account's store for what the view shows and doesn't have yet: the list of
    /// chats, the messages of the chat that shows, a card for each citation, and what the user
    /// was last told about where mail is sent. Called each frame the view is drawn. It does
    /// nothing while the view is closed or the agent can't run.
    pub(crate) fn agent_tick(&mut self) {
        if !self.agent.open || gate::gate(self.ai.as_ref()).is_some() {
            return;
        }
        // The chat that shows is seen.
        if let Some(chat) = &self.agent.chat {
            self.agent.unseen.remove(chat);
        }
        self.agent_read_chats();
        self.agent_read_messages();
        self.agent_read_acts();
        self.agent_read_cards();
        self.agent_read_notice();
    }

    /// Asks for the list of chats when it may have changed since it was last asked for.
    fn agent_read_chats(&mut self) {
        let version = self.agent.chats_version;
        if self.agent.chats_asked == Some(version) {
            return;
        }
        self.agent.chats_asked = Some(version);
        let (store, ui) = (self.account.loader().store, self.ui_sender());
        self.account.runtime().spawn(async move {
            match store.chats().await {
                Ok(chats) => ui.send(move |mail| {
                    mail.agent.chats_read = Some(version);
                    if mail.agent.chats_version == version {
                        // A chat that is gone, deleted in this account's other tab, has
                        // nothing left to see.
                        mail.agent
                            .unseen
                            .retain(|unseen| chats.iter().any(|chat| &chat.id == unseen));
                        mail.agent.chats = chats;
                    }
                }),
                Err(_) => {
                    log::warn!("agent: the chats couldn't be read from the store");
                    // The read is over, though it has nothing to show.
                    ui.send(move |mail| mail.agent.chats_read = Some(version));
                }
            }
        });
    }

    /// Asks for the messages of the chat that shows when they haven't been read, or what was
    /// read is older than what is known here. A chat whose answer another tab's run is writing
    /// is read again every [`POLL`], until the answer ends or is taken as left behind. After
    /// the store couldn't be read, it is asked again a [`POLL`] later.
    fn agent_read_messages(&mut self) {
        let Some(chat) = self.agent.chat.clone() else {
            return;
        };
        if self.agent_unreadable() {
            return;
        }
        if self.agent_watch_theirs() {
            if self.agent.polled.is_none_or(|at| at.elapsed() >= POLL) {
                self.agent.polled = Some(Instant::now());
                self.agent.messages_version += 1;
            }
            self.ctx.request_repaint_after(POLL);
        }
        if self
            .agent
            .messages_retry
            .is_some_and(|at| Instant::now() < at)
        {
            self.ctx.request_repaint_after(POLL);
            return;
        }
        let version = self.agent.messages_version;
        let wanted = (chat, version);
        if self.agent.messages_asked.as_ref() == Some(&wanted) {
            return;
        }
        self.agent.messages_asked = Some(wanted.clone());
        let (chat, _) = wanted;
        let (store, ui) = (self.account.loader().store, self.ui_sender());
        self.account.runtime().spawn(async move {
            match store.chat_messages(&chat).await {
                Ok(found) => ui.send(move |mail| mail.agent_messages_read(&chat, version, found)),
                Err(_) => {
                    log::warn!("agent: a chat couldn't be read from the store");
                    ui.send(move |mail| mail.agent_messages_failed(&chat, version));
                }
            }
        });
    }

    /// Whether the last answer of the chat that shows is being written by a run that isn't this
    /// page's, which is this account's other tab's, and so is to be read again.
    ///
    /// A run that is alive changes its answer or ends it within [`LEFT_BEHIND`]. An answer that
    /// has stayed exactly as it is for that long has no run: its tab went away while the row
    /// was being written, or its ending couldn't be written. This page then takes it as
    /// stopped, which offers `Continue` and lets a question be sent, and stops reading it
    /// again. The store keeps it as running until the app is next opened.
    fn agent_watch_theirs(&mut self) -> bool {
        let theirs = if self.agent_live().is_some() {
            None
        } else {
            self.agent_messages()
                .last()
                .filter(|last| last.role == ChatRole::Assistant && last.state == ChatState::Running)
        };
        let Some(last) = theirs else {
            self.agent.watched = None;
            return false;
        };
        let waited = self
            .agent
            .watched
            .as_ref()
            .filter(|watched| watched.message == last.id && watched.seen.is(last))
            .map(|watched| watched.since.elapsed());
        let (message, seen) = (last.id.clone(), Seen::of(last));
        let limit = self.agent.left_behind_after.unwrap_or(LEFT_BEHIND);
        match waited {
            Some(waited) if waited < limit => return true,
            Some(_) => {}
            // New, or changed since it was last read.
            None => {
                self.agent.watched = Some(Watched {
                    message,
                    seen,
                    since: Instant::now(),
                });
                return true;
            }
        }
        self.agent.watched = None;
        if let Some(last) = self.agent.messages.last_mut() {
            last.state = ChatState::Stopped;
        }
        self.agent.left_behind.insert(message, Some(seen));
        false
    }

    /// Takes in that the store couldn't be read for `chat`: when that read is still the one
    /// wanted, it is asked for again a [`POLL`] from now. After [`READ_TRIES`] in a row the
    /// view says the chat couldn't be loaded and offers `Retry`, so a chat is never left
    /// looking as if it were still on its way.
    pub(super) fn agent_messages_failed(&mut self, chat: &ChatId, version: u64) {
        let wanted = self
            .agent
            .messages_asked
            .as_ref()
            .is_some_and(|(asked, at)| asked == chat && *at == version);
        if wanted {
            self.agent.messages_asked = None;
            self.agent.messages_retry = Some(Instant::now() + POLL);
            self.agent.failed_reads = self.agent.failed_reads.saturating_add(1);
        }
    }

    /// Takes in the messages the store has for `chat`, unless another chat shows by now or
    /// something newer is known here. A chat the store doesn't have becomes a new one. An
    /// answer the store has as running that this page took as left behind reads as stopped,
    /// unless it has changed since.
    fn agent_messages_read(
        &mut self,
        chat: &ChatId,
        version: u64,
        found: Option<Vec<ChatMessage>>,
    ) {
        if self.agent.chat.as_ref() != Some(chat) || self.agent.messages_version != version {
            return;
        }
        self.agent.failed_reads = 0;
        self.agent.stamp += 1;
        match found {
            Some(mut messages) => {
                for message in &mut messages {
                    if message.state != ChatState::Running {
                        continue;
                    }
                    let changed = match self.agent.left_behind.get(&message.id) {
                        None => continue,
                        Some(None) => false,
                        Some(Some(seen)) => !seen.is(message),
                    };
                    if changed {
                        // A run is writing it after all.
                        self.agent.left_behind.remove(&message.id);
                    } else {
                        message.state = ChatState::Stopped;
                    }
                }
                // Whoever wrote what is new here may have acted too. A chat read again and
                // found as it was, as one another tab's run is writing is every second, has
                // nothing new.
                if self.agent.held.as_ref() != Some(chat) || self.agent.messages != messages {
                    self.agent.acts.changed();
                }
                self.agent.messages = messages;
                self.agent.held = Some(chat.clone());
            }
            None => self.agent_show_chat(None),
        }
    }

    /// Asks the store about each citation of the chat that shows that it hasn't been asked
    /// about: the answers', the run's so far, and the thread a question was sent with. The
    /// chat is looked through only when it, its run or its cards have changed since it last
    /// was ([`Agent::stamp`]): an answer may be a megabyte, and most frames change nothing.
    fn agent_read_cards(&mut self) {
        if self.agent.cited_at == Some(self.agent.stamp) {
            return;
        }
        self.agent.cited_at = Some(self.agent.stamp);
        let wanted: Vec<Cite> = chat::cited(self.agent_messages(), self.agent_live())
            .into_iter()
            .filter(|cite| !self.agent.cards.knows(cite) && !self.agent.looking.contains(cite))
            .collect();
        if wanted.is_empty() {
            return;
        }
        let calendars = Arc::new(
            self.account
                .settings()
                .calendars_where(|calendar| calendar.show),
        );
        let zone = self.now.time_zone().clone();
        let version = self.agent.cards_version;
        for cite in wanted {
            self.agent.looking.insert(cite.clone());
            let (store, ui) = (self.account.loader().store, self.ui_sender());
            let (calendars, zone) = (calendars.clone(), zone.clone());
            self.account.runtime().spawn(async move {
                let found = chat::find(&store, &calendars, &zone, &cite).await;
                if matches!(found, Found::Failed) {
                    // Asked again, but not on the very next frame.
                    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                }
                ui.send(move |mail| mail.agent_card_read(version, cite, found));
            });
        }
    }

    /// Takes in what the store has for `cite`, unless another chat shows by now.
    fn agent_card_read(&mut self, version: u64, cite: Cite, found: Found) {
        if self.agent.cards_version != version {
            return;
        }
        self.agent.looking.remove(&cite);
        self.agent.cards.set(cite, found);
        // One that couldn't be read is asked about again.
        self.agent.stamp += 1;
    }

    /// Asks the store, once, which AI choice the user was last told mail is sent to.
    fn agent_read_notice(&mut self) {
        if self.agent.notice_asked {
            return;
        }
        self.agent.notice_asked = true;
        let (store, ui) = (self.account.loader().store, self.ui_sender());
        self.account.runtime().spawn(async move {
            match store.agent_notice().await {
                Ok(told) => ui.send(move |mail| {
                    // A question sent since is newer than what the store had.
                    if mail.agent.notice.is_none() {
                        mail.agent.notice = Some(told);
                    }
                }),
                Err(_) => {
                    log::warn!("agent: what the user was told couldn't be read from the store");
                }
            }
        });
    }

    /// Takes in that a run of this page's has ended in `chat`, with `message` its answer, in
    /// any way but the user's `Stop`. When the view isn't up, or the run left something for
    /// the user to approve, the chat is one they haven't seen: the rail's Agent row gets a dot
    /// until it is shown, and when the view isn't up a toast says so, with `Open`.
    ///
    /// Whether anything was left to approve and what the chat is called are the store's to
    /// say, so it is read first, and [`Mail::agent_busy`] holds until it has been.
    pub(super) fn agent_run_ended(&mut self, chat: ChatId, message: String) {
        let closed = !self.agent.open;
        self.agent.ending += 1;
        let (store, ui) = (self.account.loader().store, self.ui_sender());
        self.account.runtime().spawn(async move {
            let waiting = match store.chat_acts(&chat).await {
                Ok(acts) => acts
                    .iter()
                    .any(|act| act.message == message && act.state == ActState::Proposed),
                Err(_) => {
                    log::warn!("agent: an ended run's acts couldn't be read from the store");
                    false
                }
            };
            // A chat deleted since has no title, and nothing to see.
            let title = match store.chats().await {
                Ok(chats) => chats
                    .into_iter()
                    .find(|listed| listed.id == chat)
                    .map(|listed| listed.title),
                Err(_) => {
                    log::warn!("agent: an ended run's chat couldn't be read from the store");
                    None
                }
            };
            ui.send(move |mail| mail.agent_ended_unseen(chat, title, closed, waiting));
        });
    }

    /// Marks `chat` as one the user hasn't seen, after a run ended in it: `closed` is whether
    /// the view was closed when it did, and `waiting` whether it left something to approve.
    /// `title` is the chat's, or `None` when the store no longer has it. Nothing is marked
    /// when the user is looking at the chat by now.
    fn agent_ended_unseen(
        &mut self,
        chat: ChatId,
        title: Option<String>,
        closed: bool,
        waiting: bool,
    ) {
        self.agent.ending = self.agent.ending.saturating_sub(1);
        self.ctx.request_repaint();
        let Some(title) = title else {
            return;
        };
        let looking = self.agent.open && self.agent.chat.as_ref() == Some(&chat);
        if looking || !(closed || waiting) {
            return;
        }
        self.agent.unseen.insert(chat.clone());
        if closed && !self.agent.open {
            let title = chat::short_title(&title);
            let says = if waiting {
                format!("Agent is waiting for you: {title}")
            } else {
                format!("Agent finished: {title}")
            };
            self.commands.toast(Toast::new(says).action(
                "Open",
                None,
                commands::Action::Agent(Action::OpenChat(chat)),
            ));
        }
    }

    /// Closes the Agent view, leaving the page under it as it was. Also for what opens over the
    /// whole page in its place (the week view).
    pub(crate) fn agent_close(&mut self) {
        self.agent.open = false;
        self.agent.input = false;
        self.agent.prompt = None;
    }

    /// The region the Agent view gives the keyboard to while it's up: its prompt while it asks
    /// something, its input box while that has the keyboard, else the view itself. While the
    /// agent can't run there is no box, so the view has it: `1`, `2` and one Escape leave.
    pub(crate) fn agent_region(&self) -> Option<Region> {
        if !self.agent.open {
            return None;
        }
        if self.agent.prompt.is_some() {
            return Some(Region::Alert);
        }
        // A title being edited has the keyboard as the box has it: every key types.
        let typing = (self.agent.input || self.agent.view.list.renaming.is_some())
            && gate::gate(self.ai.as_ref()).is_none();
        Some(if typing {
            Region::AgentInput
        } else {
            Region::Agent
        })
    }

    /// What the Agent view's keys are bound for this frame ([`keys::register`]). `prompt` is
    /// whether the view's own prompt is what has the keyboard, with nothing of the app's over
    /// it.
    pub(crate) fn agent_keys(&self, compose: bool, prompt: bool) -> Keys {
        Keys {
            open: self.agent.open,
            compose,
            // While a chat's title is being edited, Escape leaves the title and stops nothing.
            running: self.agent_running() && self.agent.view.list.renaming.is_none(),
            prompt: self
                .agent
                .prompt
                .as_ref()
                .filter(|_| prompt)
                .map(Prompt::selected),
            narrow: self.agent.view.narrow && gate::gate(self.ai.as_ref()).is_none(),
        }
    }

    /// Whether the Agent view is asking something in its prompt.
    pub(crate) fn agent_asking(&self) -> bool {
        self.agent.open && self.agent.prompt.is_some()
    }

    /// Whether the Agent view is up.
    pub fn agent_open(&self) -> bool {
        self.agent.open
    }

    /// Whether the agent can only look on this device: the header's `Read only` switch is on.
    pub fn agent_read_only(&self) -> bool {
        !self.account.device_settings().agent_may_act
    }

    /// How many chats have a run's ending the user hasn't seen.
    pub fn agent_unseen(&self) -> usize {
        self.agent.unseen.len()
    }

    /// Whether the rail's Agent row has its dot: a run ended in a chat the user hasn't seen.
    pub fn agent_dot(&self) -> bool {
        !self.agent.unseen.is_empty()
    }

    /// What the empty input box said it is for last frame (for tests).
    pub fn agent_hint(&self) -> String {
        self.agent.view.input.hint.to_owned()
    }

    /// Whether the agent has something under way, for [`Mail::is_idle`]: a run of this page's,
    /// in any chat, or something [`Mail::agent_tick`] reads that is due or not yet answered
    /// (the list of chats, the messages and the acts of the chat that shows, a citation's
    /// card, what the user was last told), or a press of a button on an act's card. Nothing is read while the view is closed or the agent can't run, so
    /// nothing is waited for then. A chat another tab's run is writing is read again and again,
    /// and isn't waited for either.
    pub(crate) fn agent_busy(&self) -> bool {
        // A press goes on whether or not the view is up.
        if !self.agent.runs.is_empty() || self.agent.acts.pressed() || self.agent.ending > 0 {
            return true;
        }
        if !self.agent.open || gate::gate(self.ai.as_ref()).is_some() {
            return false;
        }
        self.agent.chats_read != Some(self.agent.chats_version)
            || (self.agent_unread() && !self.agent_unreadable())
            // A chat that couldn't be read shows nothing, its acts included.
            || (self.agent.acts.unread(self.agent.chat.as_ref()) && !self.agent_unreadable())
            || !self.agent.looking.is_empty()
            || self.agent.notice.is_none()
    }

    /// What the Agent view says in place of the chat while the agent can't run, if the view is
    /// up and it can't (for tests).
    pub fn agent_gate(&self) -> Option<String> {
        if !self.agent.open {
            return None;
        }
        gate::gate(self.ai.as_ref()).map(|gate| gate.sentence())
    }

    /// Where the gate's `Open AI settings` was drawn last frame, if it was (for tests).
    pub fn agent_gate_button(&self) -> Option<Rect> {
        self.agent.gate_button
    }

    /// The titles of the account's chats, newest first, as the store last listed them (for
    /// tests).
    pub fn agent_chats(&self) -> Vec<String> {
        self.agent
            .chats
            .iter()
            .map(|chat| chat.title.clone())
            .collect()
    }

    /// The title of the chat that shows, once the store has listed it. `None` for a new chat.
    pub fn agent_title(&self) -> Option<String> {
        let shown = self.agent.chat.as_ref()?;
        let chat = self.agent.chats.iter().find(|chat| &chat.id == shown)?;
        Some(chat.title.clone())
    }

    /// The chat that shows, a line to a block (for tests): a question as it was typed, with
    /// ` [chip]` after it when it went with one; `steps: …` and, for a run under way,
    /// `working: …`; `text: …`; `card: {sender} <{address}> · {subject}`, with ` [Spam]` or
    /// ` [Trash]` after it; `event: {title} · {when}`;
    /// `open all: {n}`; `act: {title} | {status or "-"} | {the buttons it is drawn with, joined
    /// by ", "}`;
    /// `note: …`; `buttons: …`; `next: a | b | c`; and `suggestions` for an empty chat.
    pub fn agent_transcript(&self) -> Vec<String> {
        self.agent_shown()
            .iter()
            .map(|block| match block {
                Shown::User { text, chip } => match chip {
                    Some(chip) => format!("{text} [{chip}]"),
                    None => text.clone(),
                },
                Shown::Steps { folded, live, .. } => {
                    if *live {
                        format!("working: {folded}")
                    } else {
                        format!("steps: {folded}")
                    }
                }
                Shown::Text(blocks) => {
                    format!("text: {}", markdown::plain(blocks).replace('\n', " "))
                }
                Shown::Thread(card) => format!(
                    "card: {} <{}> · {}{}",
                    card.sender,
                    card.sender_address,
                    card.subject,
                    card.flag
                        .map(|flag| format!(" [{flag}]"))
                        .unwrap_or_default()
                ),
                Shown::Event(card) => format!("event: {} · {}", card.title, card.when),
                Shown::OpenAll(ids) => format!("open all: {}", ids.len()),
                Shown::Act { card, buttons } => {
                    let labels: Vec<&str> = card
                        .buttons
                        .iter()
                        .filter(|_| *buttons)
                        .map(|button| button.label.as_str())
                        .collect();
                    format!(
                        "act: {} | {} | {}",
                        card.title,
                        card.status.as_deref().unwrap_or("-"),
                        labels.join(", ")
                    )
                }
                Shown::Note(note) => format!("note: {note}"),
                Shown::Buttons(buttons) => {
                    let says: Vec<&str> = buttons.iter().map(|(says, _)| *says).collect();
                    format!("buttons: {}", says.join(", "))
                }
                Shown::Next(asks) => format!("next: {}", asks.join(" | ")),
                Shown::Suggestions => "suggestions".to_owned(),
            })
            .collect()
    }

    /// The title of the `n`th act card from the top of the chat that shows, counted from 0, and
    /// then each of its lines, as the card has them (for tests). `None` when there is no such
    /// card. On a card that asks for a yes each of them is wrapped and drawn whole, which
    /// [`Mail::agent_laid_out`] shows: it then has every one of them as a text of its own.
    pub fn agent_act_lines(&self, n: usize) -> Option<Vec<String>> {
        let shown = self.agent_shown();
        let mut cards = shown.iter().filter_map(|block| match block {
            Shown::Act { card, .. } => Some(card),
            _ => None,
        });
        let card = cards.nth(n)?;
        let mut lines = vec![card.title.clone()];
        lines.extend(card.lines.iter().cloned());
        Some(lines)
    }

    /// The acts of the chat that shows, in the order they were made, each as its kind and
    /// where it stands: `("star", "done")` (for tests).
    pub fn agent_acts(&self) -> Vec<(String, String)> {
        self.agent
            .acts
            .of(self.agent.chat.as_ref())
            .iter()
            .map(|act| {
                let state = match act.state {
                    ActState::Doing => "doing",
                    ActState::Done => "done",
                    ActState::Undone => "undone",
                    ActState::Proposed => "proposed",
                    ActState::Approved => "approved",
                    ActState::Declined => "declined",
                    ActState::Failed => "failed",
                };
                (act.kind.clone(), state.to_owned())
            })
            .collect()
    }

    /// Whether this page has a run under way in the chat that shows.
    pub fn agent_running(&self) -> bool {
        self.agent_live().is_some()
    }

    /// What the chip above the input box says: what the next question goes with.
    pub fn agent_chip(&self) -> Option<String> {
        chat::chip_label(&self.agent.chip)
    }

    /// The line under the input box that says where the mail the agent reads is sent, while
    /// the user hasn't sent a question since that was last what it is now.
    pub fn agent_notice(&self) -> Option<String> {
        if !self.agent.open || gate::gate(self.ai.as_ref()).is_some() {
            return None;
        }
        let choice = self.ai.as_ref()?.default()?;
        let told = self.agent.notice.as_ref()?;
        (told.as_deref() != Some(choice.word())).then(|| match choice {
            Choice::Tool(tool) => {
                format!(
                    "Mail the agent reads is sent to {} on this Mac.",
                    tool.name()
                )
            }
            Choice::Key(provider) => {
                format!("Mail the agent reads is sent to {}.", provider.name())
            }
        })
    }

    /// Puts `text` in the input box, as typing it does.
    pub fn agent_set_input(&mut self, text: &str) {
        text.clone_into(&mut self.agent.typed);
    }

    /// What is typed in the input box (for tests).
    pub fn agent_input(&self) -> String {
        self.agent.typed.clone()
    }

    /// What the line under the input box said last frame, if there was one (for tests): that
    /// the chat is being read, that a question couldn't be saved, or how long what is typed is.
    pub fn agent_input_line(&self) -> Option<String> {
        self.agent.view.input.said.clone()
    }

    /// Whether the send button was drawn last frame as one a click sends with (for tests).
    pub fn agent_can_send(&self) -> bool {
        self.agent.view.input.lit
    }

    /// What the view's prompt asks, if it is up (for tests): its title, and its text with a
    /// line to a paragraph.
    pub fn agent_prompt(&self) -> Option<(String, String)> {
        let prompt = self.agent.prompt.as_ref().filter(|_| self.agent.open)?;
        let (title, _, paragraphs) = prompt.says();
        Some((title.to_owned(), paragraphs.join("\n")))
    }

    /// The address of the link the pointer was on last frame (for tests), which the view shows
    /// at its bottom left.
    pub fn agent_hovered_link(&self) -> Option<String> {
        self.agent.view.hovered.clone()
    }

    /// The transcript's text as it is laid out, a text to a string, in no order (for tests):
    /// the text that wraps, which is an answer's, a question's, a note's, a card's preview,
    /// the line that says where a card's act stands, and the title and each line of a card
    /// that asks for a yes. A line that is cut to one row where it is painted isn't among them.
    pub fn agent_laid_out(&self) -> Vec<String> {
        self.agent.view.laid_out()
    }

    /// How tall the input box was drawn last frame (for tests).
    pub fn agent_input_height(&self) -> f32 {
        self.agent.view.input.height
    }

    /// Where the view's button called `name` was drawn last frame, if it was (for tests):
    /// `send` or `stop`, `input`, `new-chat`, `may-act` for the `Read only` switch, `chats` in a
    /// narrow window, `chip-x`, `notice-settings`, `suggest-N`, `steps-N` and `steps-stop`,
    /// `next-N` for the Nth follow-up under the last answer, `open-all`, `continue`,
    /// `try-again`, `retry`, `open-ai-settings`, `chat-N` and `chat-menu-N` for the Nth chat of
    /// the list, the open menu's `chat-rename` and `chat-delete`, and `act-N-undo` and the like
    /// for a button of the Nth act card from the top of the chat, counted from 0.
    pub fn agent_button(&self, name: &str) -> Option<Rect> {
        let buttons = &self.agent.view.buttons;
        buttons
            .iter()
            .find(|(drawn, _)| drawn == name)
            .map(|(_, rect)| *rect)
    }

    /// Where the card of the thread with the id `id`, or of the event with the key `id`, was
    /// drawn last frame, if it was in view (for tests).
    pub fn agent_card(&self, id: &str) -> Option<Rect> {
        let cards = &self.agent.view.cards;
        cards
            .iter()
            .find(|(drawn, _)| drawn == id)
            .map(|(_, rect)| *rect)
    }

    /// The addresses of the links in view last frame, in order (for tests).
    pub fn agent_links(&self) -> Vec<String> {
        let links = &self.agent.view.links;
        links.iter().map(|(url, _)| url.clone()).collect()
    }

    /// Where the link to `url` was drawn last frame, if it was in view (for tests).
    pub fn agent_link(&self, url: &str) -> Option<Rect> {
        let links = &self.agent.view.links;
        links
            .iter()
            .find(|(drawn, _)| drawn == url)
            .map(|(_, rect)| *rect)
    }

    /// Whether the list of chats was drawn last frame: the window is wide enough for it, or it
    /// was asked for over a narrow one (for tests).
    pub fn agent_chats_listed(&self) -> bool {
        self.agent.view.listed
    }

    /// The title being edited in the list of chats, as it is typed (for tests).
    pub fn agent_renaming(&self) -> Option<String> {
        let renaming = self.agent.view.list.renaming.as_ref()?;
        Some(renaming.title.clone())
    }

    /// How many of the chat's steps lines are unfolded (for tests).
    pub fn agent_steps_unfolded(&self) -> usize {
        self.agent.view.unfolded.len()
    }

    /// How far the transcript is scrolled, and the furthest it can be (for tests).
    pub fn agent_scroll(&self) -> (f32, f32) {
        (self.agent.view.scroll, self.agent.view.most)
    }

    /// The Agent view over `rect` (the window right of the rail, under the tab strip), when it's
    /// up, on its own layer, which takes the pointer from the page under it. While the agent
    /// can't run this draws the gate and nothing else, and nothing is started or read: a run
    /// that was under way is ended, whether the view is up or not. Otherwise it draws the
    /// chats, the transcript and the input box ([`view::show`]), and its prompt over them when
    /// it asks something, and carries out what the user did in them.
    pub(crate) fn agent_show(&mut self, ui: &mut egui::Ui, rect: Rect) {
        self.agent.gate_button = None;
        // A run that waits to start reads this when it does, whether or not the view is up.
        self.agent_note_may_act();
        let gate = gate::gate(self.ai.as_ref());
        if gate.is_some() && !self.agent.runs.is_empty() {
            // The run that shows is stopped as `Stop` stops it. Dropping the others ends them,
            // and each writes its answer as stopped.
            self.agent_stop();
            self.agent.runs.clear();
            self.agent.new_run = None;
            self.agent.messages_version += 1;
            self.agent.chats_version += 1;
            self.agent.stamp += 1;
        }
        if !self.agent.open {
            return;
        }
        self.agent_tick();
        let ctx = ui.ctx().clone();
        let now = ctx.input(|input| input.time);
        // What the view draws, taken before the layer is: the chat's blocks are made from the
        // page, and the view's own state is lent to the drawing and put back after it.
        let shown = if gate.is_none() {
            self.agent_shown()
        } else {
            Vec::new()
        };
        let region = self.commands.region();
        let keys = matches!(region, Region::Agent | Region::AgentInput);
        let renaming = self.agent.view.list.renaming.is_some();
        let (chip, notice) = (self.agent_chip(), self.agent_notice());
        let last_question = self.agent_last_question();
        let running = self.agent_live().is_some();
        // Nothing is sent in a chat that is still being read, that couldn't be, or whose answer
        // another tab's run is writing. The transcript says the last two itself.
        let unread = self.agent_unread();
        let elsewhere = shown.iter().any(|block| {
            matches!(
                block,
                Shown::Steps {
                    elsewhere: true,
                    ..
                }
            )
        });
        let says = if unread && !self.agent_unreadable() {
            Some(LOADING)
        } else {
            self.agent.unsent
        };
        let mut state = std::mem::take(&mut self.agent.view);
        let mut typed = std::mem::take(&mut self.agent.typed);
        let mut did = Vec::new();
        let mut button = None;
        egui::Area::new(exo_ui::id(&ctx, "agent-view"))
            .order(Order::Middle)
            .fixed_pos(rect.min)
            .constrain(false)
            .show(&ctx, |ui| {
                // The layer is the view's size, so the pointer anywhere on it is over it.
                ui.expand_to_include_rect(rect);
                let mut ui = ui.new_child(UiBuilder::new().max_rect(rect));
                let ui = &mut ui;
                ui.set_clip_rect(rect);
                // Swallow the pointer everywhere on the view.
                let _ = ui.interact(rect, exo_ui::id(&ctx, "agent-view-page"), Sense::click());
                let palette = exo_ui::palette(&ctx);
                ui.painter()
                    .rect_filled(rect, 0.0, palette.background_base_default);
                if let Some(gate) = gate {
                    button = gate::show(ui, rect, gate);
                    return;
                }
                let frame = view::Frame {
                    shown: &shown,
                    chats: &self.agent.chats,
                    chat: self.agent.chat.as_ref(),
                    running,
                    cannot_send: unread || elsewhere,
                    says,
                    typing: self.agent.input && keys && !renaming,
                    reading: keys && !self.agent.input && !renaming,
                    renaming,
                    keys,
                    chip: chip.as_deref(),
                    notice: notice.as_deref(),
                    last_question: last_question.as_deref(),
                    now: &self.now,
                    time: now,
                    may_act: self.account.device_settings().agent_may_act,
                };
                did = view::show(ui, rect, &mut state, &mut typed, &frame);
            });
        if gate.is_some() {
            // Nothing of the view is drawn under a gate, so nothing of it takes a click, and
            // it asks nothing.
            state.under_gate();
            self.agent.prompt = None;
        }
        self.agent.view = state;
        self.agent.typed = typed;
        self.agent.gate_button = button.map(|(drawn, _)| drawn);
        if button.is_some_and(|(_, clicked)| clicked) {
            self.agent_run(Action::OpenSettings, now);
        }
        // The prompt, over the view and under whatever of the app's is over that. One a click
        // raised this frame is drawn from the next, so the click that raised it can't answer
        // it.
        let answered = self.agent.prompt.as_ref().and_then(|prompt| {
            let (title, buttons, paragraphs) = prompt.says();
            // The window under the tab strip, which the alert is in the middle of.
            let window = ctx.content_rect();
            let area = Rect::from_min_max(egui::pos2(window.left(), rect.top()), window.max);
            view::prompt(&ctx, area, title, &buttons, prompt.selected(), &paragraphs)
        });
        for done in did {
            match done {
                view::Did::Run(action) => self.agent_run(action, now),
                view::Did::Link(url) => self.agent_open_link(&url),
                view::Did::Renamed(chat, title) => self.agent_rename(chat, title),
            }
        }
        if let Some(button) = answered {
            self.agent_run(Action::Answer(button), now);
        }
    }
}
