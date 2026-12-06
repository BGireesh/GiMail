//! The agent's chats: the questions the user asked about this account's mail and calendar, the
//! steps the agent took and what it answered. They are kept in the account's store, on this
//! device only, and never reach the mail server.
//!
//! This file holds the types. The tables, and the functions on [`Store`](crate::Store) that read
//! and write them, are Task 1 of the mail agent plan
//! (`docs/superpowers/plans/2026-12-06-mail-agent-ask.md`).
//!
//! A chat holds what the user typed and what their mail says, so every type here that holds such
//! text has a `Debug` that shows lengths and counts only.

use std::fmt;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::ids::ThreadId;

/// A chat's id: 16 lower-case hex digits, made when the chat is.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ChatId(pub String);

/// A chat, as the list of chats shows it.
#[derive(Clone, PartialEq, Eq)]
pub struct Chat {
    /// The chat's id.
    pub id: ChatId,
    /// Its title: its first question cut short, until the user renames it.
    pub title: String,
    /// When it was started.
    pub created: Timestamp,
    /// When a message was last added to it.
    pub updated: Timestamp,
}

/// Shows the id, the times and how long the title is. The title is the user's own words.
impl fmt::Debug for Chat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Chat")
            .field("id", &self.id)
            .field("title", &characters(&self.title))
            .field("created", &self.created)
            .field("updated", &self.updated)
            .finish()
    }
}

/// Who a chat's message is from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ChatRole {
    /// The user.
    User,
    /// The agent.
    Assistant,
}

/// How far an assistant's message has got. A user's message is always [`ChatState::Done`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ChatState {
    /// The answer is whole.
    Done,
    /// The agent is still working on it.
    Running,
    /// The user stopped it, or the app quit while it ran.
    Stopped,
    /// The run failed. The message's note says why.
    Failed,
    /// The run made every tool call it may, so the answer may be incomplete.
    StepLimit,
}

/// One tool call the agent made on the way to an answer.
#[derive(Clone, PartialEq)]
pub struct ChatStep {
    /// The step's number within its message, from 1.
    pub number: u32,
    /// The tool's name, like `search_mail`.
    pub tool: String,
    /// What the tool was called with.
    pub arguments: serde_json::Value,
    /// How the call ended. `None` while it runs, and for one that never finished.
    pub outcome: Option<StepOutcome>,
}

/// Shows the step's number and how long its tool's name, arguments and summary are. The
/// arguments are the agent's words about the user's mail.
impl fmt::Debug for ChatStep {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ChatStep")
            .field("number", &self.number)
            .field("tool", &characters(&self.tool))
            .field(
                "arguments",
                &format_args!("{} bytes", self.arguments.to_string().len()),
            )
            .field(
                "outcome",
                &self
                    .outcome
                    .as_ref()
                    .map(|outcome| (outcome.ok, characters(&outcome.summary), outcome.cut_short)),
            )
            .finish()
    }
}

/// How a tool call ended.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepOutcome {
    /// Whether it worked.
    pub ok: bool,
    /// A few words on what it found, like `3 threads`.
    pub summary: String,
    /// Whether its result left out something there was more of.
    pub cut_short: bool,
}

/// Shows whether it worked and how long its summary is.
impl fmt::Debug for StepOutcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StepOutcome")
            .field("ok", &self.ok)
            .field("summary", &characters(&self.summary))
            .field("cut_short", &self.cut_short)
            .finish()
    }
}

/// One message of a chat, with the steps that led to it.
#[derive(Clone, PartialEq)]
pub struct ChatMessage {
    /// The message's id.
    pub id: String,
    /// Its number within the chat, from 1.
    pub number: u32,
    /// Who it is from.
    pub role: ChatRole,
    /// What it says. For an assistant's message still running, what it says so far.
    pub text: String,
    /// The threads the user was looking at when they sent it.
    pub context: Vec<ThreadId>,
    /// How far it has got.
    pub state: ChatState,
    /// What is said under it: why the run failed, when it did.
    pub note: Option<String>,
    /// When it was added.
    pub at: Timestamp,
    /// The tool calls made for it, in order.
    pub steps: Vec<ChatStep>,
}

/// Shows who it is from, where it stands and how long each part is, and none of its words.
impl fmt::Debug for ChatMessage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ChatMessage")
            .field("id", &self.id)
            .field("number", &self.number)
            .field("role", &self.role)
            .field("text", &characters(&self.text))
            .field("context", &format_args!("{} threads", self.context.len()))
            .field("state", &self.state)
            .field("note", &self.note.as_deref().map(characters))
            .field("at", &self.at)
            .field("steps", &format_args!("{} steps", self.steps.len()))
            .finish()
    }
}

/// A message to add to a chat.
#[derive(Clone, PartialEq, Eq)]
pub struct NewChatMessage {
    /// Who it is from.
    pub role: ChatRole,
    /// What it says.
    pub text: String,
    /// The threads the user was looking at when they sent it.
    pub context: Vec<ThreadId>,
    /// How far it has got: [`ChatState::Running`] for an answer about to be worked on.
    pub state: ChatState,
}

/// Shows who it is from, where it stands and how long it is, and none of its words.
impl fmt::Debug for NewChatMessage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NewChatMessage")
            .field("role", &self.role)
            .field("text", &characters(&self.text))
            .field("context", &format_args!("{} threads", self.context.len()))
            .field("state", &self.state)
            .finish()
    }
}

/// How long `text` is, as a `Debug` shows it in place of the text.
pub(crate) fn characters(text: &str) -> Characters {
    Characters(text.chars().count())
}

/// A count of characters, shown as `12 characters`.
pub(crate) struct Characters(usize);

impl fmt::Debug for Characters {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} characters", self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_of_a_chat_and_its_messages_shows_none_of_their_words() {
        let at: Timestamp = "2026-12-06T09:30:00Z".parse().expect("a time");
        let chat = Chat {
            id: ChatId("7f3a9c2e41d05b68".to_owned()),
            title: "Renewals to answer".to_owned(),
            created: at,
            updated: at,
        };
        let step = ChatStep {
            number: 1,
            tool: "search_mail".to_owned(),
            arguments: serde_json::json!({"query": "lease renewal"}),
            outcome: Some(StepOutcome {
                ok: true,
                summary: "3 threads from Lena".to_owned(),
                cut_short: false,
            }),
        };
        let message = ChatMessage {
            id: "c41d05b687f3a9c2".to_owned(),
            number: 2,
            role: ChatRole::Assistant,
            text: "Lena Ortiz is waiting on the lease renewal.".to_owned(),
            context: vec![ThreadId::new("18c2a91f0b3d77e4")],
            state: ChatState::Failed,
            note: Some("Claude Code failed: the lease quote".to_owned()),
            at,
            steps: vec![step.clone()],
        };
        let new = NewChatMessage {
            role: ChatRole::User,
            text: "are there renewal emails I haven't responded to?".to_owned(),
            context: vec![ThreadId::new("18c2a91f0b3d77e4")],
            state: ChatState::Done,
        };
        let shown = format!("{chat:?} {step:?} {:?} {message:?} {new:?}", step.outcome);
        for word in [
            "enewal",
            "Lena",
            "lease",
            "search_mail",
            "query",
            "18c2a91f0b3d77e4",
            "Claude",
        ] {
            assert!(!shown.contains(word), "{word} in {shown}");
        }
        assert!(
            shown.contains("18 characters"),
            "the title's length: {shown}"
        );
        assert!(
            shown.contains("1 threads") && shown.contains("1 steps"),
            "{shown}"
        );
    }
}
