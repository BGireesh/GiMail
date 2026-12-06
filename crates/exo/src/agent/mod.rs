//! The Agent view: a chat about this account's mail and calendar, beside Mail and Calendar.
//!
//! The user asks, Claude Code answers by calling read-only tools Exo serves
//! ([`exo_ai::agent`]), and every thread or event the answer names is a card drawn from the
//! account's store. Chats are kept in that store.
//!
//! This file holds what the rest of the app shares with the view: what it can be asked to do
//! ([`Action`]) and its state on [`Mail`](crate::Mail) ([`Agent`]). Opening and closing it, its
//! keys and its gate are Task 3 of the mail agent plan
//! (`docs/superpowers/plans/2026-12-06-mail-agent-ask.md`), its tools Task 4, the chat model and
//! the run controller Task 5, and its drawing Task 6.

mod cards;
mod chat;
mod chats_list;
mod cite;
mod gate;
mod input;
mod keys;
mod markdown;
mod prompt;
mod runs;
mod steps;
mod tools;
mod view;

use exo_store::{ChatId, ThreadId};
use jiff::civil::Date;

/// Something the Agent view does.
#[derive(Clone, Debug, PartialEq, Eq)]
#[expect(
    dead_code,
    reason = "constructed from Tasks 3, 5 and 6 of the mail agent plan"
)]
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
    /// The chats list's `Rename`: edit this chat's title in place.
    Rename(ChatId),
    /// The chats list's `Delete`: delete this chat, stopping its run first.
    Delete(ChatId),
    /// A thread card: open that conversation in Mail.
    OpenThread(ThreadId),
    /// An event card: open that event in the calendar.
    OpenEvent {
        /// The event's key.
        key: String,
        /// The day it is on.
        day: Date,
    },
    /// `Open all N as a search`: search for the cards' messages, by their `Message-ID`s.
    OpenAll(Vec<String>),
    /// The context chip's `×`: the next question goes without it.
    DropChip,
    /// A gate's or a failure's `Open AI settings`.
    OpenSettings,
}

/// The Agent view's state on a page.
#[derive(Default)]
#[expect(
    dead_code,
    reason = "read from Task 3 of the mail agent plan (opening and closing the view)"
)]
pub(crate) struct Agent {
    /// Whether the view is up.
    pub(crate) open: bool,
    /// The chat it shows. `None` is a new chat nothing has been sent in.
    pub(crate) chat: Option<ChatId>,
}
