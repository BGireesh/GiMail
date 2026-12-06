//! The Agent view's commands and keys.
//!
//! [`register`] gives the palette `Open Agent`, and while the view is up `New Chat`,
//! `Close Agent` and, in a window too narrow for the list of chats, `Chats…`, and binds the
//! view's keys. `3` opens it from Mail and from the week. With the
//! transcript or the chats list holding the keyboard ([`Region::Agent`]), `1` and Escape close
//! it, `2` goes on to the week, Enter and `/` put the keyboard in the input box, and ⌘N starts a
//! new chat. In the input box ([`Region::AgentInput`]) only Escape and ⌘N are bound, so every
//! other key types, `1`, `2` and `3` included.
//!
//! While the chat that shows has a run under way, Escape stops the run, in the input box and
//! out of it, and does nothing else: `1` still closes the view, and the next Escape does what
//! it does without a run.
//!
//! While the view asks something in its prompt ([`Region::Alert`]), the keys are an alert's:
//! Enter answers with the selected button, Escape with `Cancel`, and the arrows and Tab move
//! the selection.

use exo_commands::{Command, Commands, Region};

use super::Action;
use crate::{calendar, commands};

/// Where the view's own keys work: its transcript and its list of chats.
const VIEW: &[Region] = &[Region::Agent];
/// The view's input box.
const INPUT: &[Region] = &[Region::AgentInput];
/// Anywhere in the view.
const ANYWHERE: &[Region] = &[Region::Agent, Region::AgentInput];

/// The palette rows' icon: the sparkle the editor's AI button has.
const ICON: &str = "ai/sparkle";

/// The prompt's `Cancel`, which is its second button.
const CANCEL: usize = 1;

/// What the view's commands are registered for, this frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Keys {
    /// Whether the view is up.
    pub open: bool,
    /// Whether a draft has the keyboard, where `3` types and the palette's row shows no key.
    pub compose: bool,
    /// Whether the chat that shows has a run under way, which Escape then stops.
    pub running: bool,
    /// The selected button of the view's prompt, while the prompt has the keyboard.
    pub prompt: Option<usize>,
    /// Whether the window is too narrow for the list of chats, which the palette then offers.
    pub narrow: bool,
}

/// Registers the Agent view's commands for this frame.
pub(crate) fn register(commands: &mut Commands<commands::Action>, keys: Keys) {
    let Keys {
        open,
        compose,
        running,
        prompt,
        narrow,
    } = keys;
    let action = commands::Action::Agent;
    commands.add(
        Command::shortcut("OPEN_AGENT", action(Action::Open))
            .key("3")
            .regions(calendar::MAIL_AND_WEEK),
    );
    if !open {
        commands.add(
            Command::new("AGENT_VIEW", "Open Agent", action(Action::Open))
                .aliases(["Ask AI", "Mail Agent", "Agent", "Chat with AI"])
                .key_code(if compose { Vec::new() } else { vec!["3"] })
                .icon(ICON),
        );
        return;
    }
    commands.add(
        Command::new("AGENT_NEW_CHAT", "New Chat", action(Action::NewChat))
            .key_code(["⌘", "N"])
            .icon(ICON),
    );
    commands.add(
        Command::shortcut("AGENT_NEW_CHAT_KEY", action(Action::NewChat))
            .key("mod+n")
            .regions(ANYWHERE),
    );
    if narrow {
        commands.add(Command::new("AGENT_CHATS", "Chats…", action(Action::Chats)).icon(ICON));
    }
    if let Some(selected) = prompt {
        crate::notice::register_alert_keys(
            commands,
            action(Action::Answer(selected)),
            action(Action::Answer(CANCEL)),
            |step| action(Action::PromptSelect(step)),
        );
    }
    commands.add(
        Command::new("AGENT_CLOSE", "Close Agent", action(Action::Close))
            .key_code(["1"])
            .icon(ICON),
    );
    commands.add(
        Command::shortcut("AGENT_CLOSE_KEY", action(Action::Close))
            .keys(if running { vec!["1"] } else { vec!["1", "esc"] })
            .regions(VIEW),
    );
    // Opening the week closes the view.
    commands.add(
        Command::shortcut(
            "AGENT_OPEN_WEEK",
            commands::Action::Calendar(calendar::Action::OpenWeek),
        )
        .key("2")
        .regions(VIEW),
    );
    commands.add(
        Command::shortcut("AGENT_FOCUS_INPUT", action(Action::FocusInput))
            .keys(["enter", "/"])
            .regions(VIEW),
    );
    if running {
        commands.add(
            Command::shortcut("AGENT_STOP", action(Action::Stop))
                .key("esc")
                .regions(ANYWHERE),
        );
        return;
    }
    // Without a run, Escape in the box gives the keyboard back to the transcript.
    commands.add(
        Command::shortcut("AGENT_LEAVE_INPUT", action(Action::LeaveInput))
            .key("esc")
            .regions(INPUT),
    );
}
