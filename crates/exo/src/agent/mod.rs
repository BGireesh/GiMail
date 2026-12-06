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
//! are in `keys` and what it shows while the agent can't run in `gate`. Its tools are Task 4 of
//! the mail agent plan (`docs/superpowers/plans/2026-12-06-mail-agent-ask.md`), the chat model
//! and the run controller Task 5, and the rest of its drawing Task 6.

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

pub(crate) use keys::register;

use egui::{Order, Rect, Sense, UiBuilder};
use exo_commands::Region;
use exo_store::{ChatId, ThreadId};
use jiff::civil::Date;

use crate::{Mail, calendar, commands, settings};

/// Something the Agent view does.
#[derive(Clone, Debug, PartialEq, Eq)]
#[expect(
    dead_code,
    reason = "the chat's own actions are constructed from Tasks 5 and 6 of the mail agent plan"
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
pub(crate) struct Agent {
    /// Whether the view is up.
    pub(crate) open: bool,
    /// The chat it shows. `None` is a new chat nothing has been sent in.
    pub(crate) chat: Option<ChatId>,
    /// Whether the input box has the keyboard, and not the transcript or the list of chats.
    input: bool,
    /// Where the gate's `Open AI settings` was drawn last frame, if it was.
    gate_button: Option<Rect>,
}

impl Mail {
    /// Carries out something the Agent view does. Opening and closing it, moving the keyboard
    /// in and out of its input box, showing a chat and opening the AI settings are here. What a
    /// chat itself does (sending, stopping, its cards and its list) is Tasks 5 and 6 of the mail
    /// agent plan, and does nothing until then.
    pub(crate) fn agent_run(&mut self, action: Action, now: f64) {
        match action {
            // Over the page as it is: a conversation open in Mail stays open under the view.
            // The week view closes first, an event's details with it, and so do the settings
            // menu and the folder drawer, which the view would cover. The keyboard goes to the
            // input box.
            Action::Open => {
                self.calendar_run(calendar::Action::CloseWeek);
                self.settings.hide();
                self.folders.close();
                self.agent.open = true;
                self.agent.input = true;
            }
            Action::Close => self.agent_close(),
            Action::NewChat => {
                self.agent.chat = None;
                self.agent.input = true;
            }
            // A chat the store doesn't have shows as a new one, once Task 5 reads it.
            Action::Show(chat) => self.agent.chat = Some(chat),
            Action::FocusInput => self.agent.input = true,
            Action::LeaveInput => self.agent.input = false,
            Action::OpenSettings => self.run(
                commands::Action::Settings(settings::Action::Open(settings::Dialog::Ai)),
                now,
            ),
            Action::Send
            | Action::Stop
            | Action::Suggest(_)
            | Action::Continue
            | Action::Rename(_)
            | Action::Delete(_)
            | Action::OpenThread(_)
            | Action::OpenEvent { .. }
            | Action::OpenAll(_)
            | Action::DropChip => {}
        }
    }

    /// Closes the Agent view, leaving the page under it as it was. Also for what opens over the
    /// whole page in its place (the week view).
    pub(crate) fn agent_close(&mut self) {
        self.agent.open = false;
        self.agent.input = false;
    }

    /// The region the Agent view gives the keyboard to while it's up: its input box while that
    /// has it, else the view itself.
    pub(crate) fn agent_region(&self) -> Option<Region> {
        self.agent.open.then_some(if self.agent.input {
            Region::AgentInput
        } else {
            Region::Agent
        })
    }

    /// Whether the Agent view is up.
    pub fn agent_open(&self) -> bool {
        self.agent.open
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

    /// The Agent view over `rect` (the window right of the rail, under the tab strip), when it's
    /// up, on its own layer, which takes the pointer from the page under it. This draws the
    /// view's background and, while the agent can't run, the gate. With a gate up nothing else
    /// is drawn and nothing is started. The chats, the transcript and the input box are Task 6
    /// of the mail agent plan.
    pub(crate) fn agent_show(&mut self, ui: &mut egui::Ui, rect: Rect) {
        self.agent.gate_button = None;
        if !self.agent.open {
            return;
        }
        let gate = gate::gate(self.ai.as_ref());
        let ctx = ui.ctx().clone();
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
                }
            });
        self.agent.gate_button = button.map(|(drawn, _)| drawn);
        if button.is_some_and(|(_, clicked)| clicked) {
            let now = ctx.input(|input| input.time);
            self.agent_run(Action::OpenSettings, now);
        }
    }
}
