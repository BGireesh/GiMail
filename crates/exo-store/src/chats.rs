//! The agent's chats: the questions the user asked about this account's mail and calendar, the
//! steps the agent took and what it answered. They are kept in the account's store, on this
//! device only, and never reach the mail server.
//!
//! A chat has messages, numbered from 1 in the order they were added, and an assistant's message
//! has the steps (tool calls) that led to it. They are in the tables `agent_chats`,
//! `agent_messages` and `agent_steps`, which Clear Cache and Restart keeps and signing out
//! deletes with the store. What the agent did or proposed in a chat is in [`crate::acts`].
//!
//! None of the writes here ticks [`Store::changes`], so the mail list doesn't load again for a
//! chat. A write to a message or step whose chat was deleted changes nothing, so a run that is
//! still going when its chat is deleted leaves nothing behind. A write to an answer that has
//! ended, or to a step of one, changes nothing either: the first ending wins, and the answer
//! keeps the text and steps it had then.
//!
//! An answer written as [`ChatState::Running`] carries a number the store makes each time it
//! opens. One that carries another open's number was cut off by a quit, and reads as
//! [`ChatState::Stopped`]. Nothing is rewritten when the store opens. Two tabs of one account
//! share the [`Store`], so a run in one reads as running in the other.
//!
//! A chat holds what the user typed and what their mail says, so every type here that holds such
//! text has a `Debug` that shows lengths and counts only.

use std::collections::HashMap;
use std::fmt;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use toasty::Json;

use crate::db::{self, AgentActRow, AgentChatRow, AgentMessageRow, AgentStepRow};
use crate::error::Result;
use crate::ids::ThreadId;
use crate::store::Store;

/// Where `kv` keeps the AI choice's word the user was last told about
/// ([`Store::agent_notice`]).
const AGENT_NOTICE: &str = "agent_notice";
/// The most characters a chat's title has.
const TITLE_LIMIT: usize = 80;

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

impl ChatRole {
    /// How it's stored: `user` or `assistant`.
    fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Assistant => "assistant",
        }
    }

    /// The role stored as `stored`. Anything unknown reads as the agent's, so nothing the user
    /// didn't type is shown as theirs.
    fn parse(stored: &str) -> Self {
        match stored {
            "user" => Self::User,
            _ => Self::Assistant,
        }
    }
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

impl ChatState {
    /// How it's stored: `done`, `running`, `stopped`, `failed` or `step_limit`.
    fn as_str(self) -> &'static str {
        match self {
            Self::Done => "done",
            Self::Running => "running",
            Self::Stopped => "stopped",
            Self::Failed => "failed",
            Self::StepLimit => "step_limit",
        }
    }

    /// The state stored as `stored`. Anything unknown reads as stopped: nothing is working on
    /// it, and nothing says it is whole.
    fn parse(stored: &str) -> Self {
        match stored {
            "done" => Self::Done,
            "running" => Self::Running,
            "failed" => Self::Failed,
            "step_limit" => Self::StepLimit,
            _ => Self::Stopped,
        }
    }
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

impl Store {
    /// The account's chats, the one last added to first.
    ///
    /// # Errors
    /// On database failures.
    pub async fn chats(&self) -> Result<Vec<Chat>> {
        let mut db = self.inner.db.clone();
        let mut rows = AgentChatRow::all().exec(&mut db).await?;
        rows.sort_by(|a, b| {
            (b.updated_at, b.created_at, &b.id).cmp(&(a.updated_at, a.created_at, &a.id))
        });
        Ok(rows
            .into_iter()
            .map(|row| Chat {
                id: ChatId(row.id),
                title: row.title,
                created: row.created_at,
                updated: row.updated_at,
            })
            .collect())
    }

    /// Starts a chat at `now`, with a new id of 16 lower-case hex digits. Its title is `title`
    /// on one line, cut to 80 characters.
    ///
    /// # Errors
    /// On database failures.
    pub async fn create_chat(&self, title: &str, now: Timestamp) -> Result<Chat> {
        let chat = Chat {
            id: ChatId(new_id()),
            title: clean_title(title),
            created: now,
            updated: now,
        };
        let mut db = self.inner.db.clone();
        let mut write = self.inner.begin(&mut db).await?;
        AgentChatRow::create()
            .id(&chat.id.0)
            .title(&chat.title)
            .created_at(now)
            .updated_at(now)
            .exec(write.exec())
            .await?;
        write.commit().await?;
        Ok(chat)
    }

    /// Gives chat `id` the title `title`: trimmed, on one line, cut to 80 characters. An empty
    /// title is ignored, and so is a chat that isn't there.
    ///
    /// # Errors
    /// On database failures.
    pub async fn rename_chat(&self, id: &ChatId, title: &str) -> Result<()> {
        let title = clean_title(title);
        if title.is_empty() {
            return Ok(());
        }
        let mut db = self.inner.db.clone();
        let mut write = self.inner.begin(&mut db).await?;
        AgentChatRow::filter_by_id(&id.0)
            .update()
            .title(title)
            .exec(write.exec())
            .await?;
        write.commit().await
    }

    /// Deletes chat `id` with its messages, their steps and its acts
    /// ([`chat_acts`](Self::chat_acts)), all at once. What a run still going writes to it
    /// afterwards changes nothing. Deleting a chat that isn't there does nothing.
    ///
    /// # Errors
    /// On database failures.
    pub async fn delete_chat(&self, id: &ChatId) -> Result<()> {
        let mut db = self.inner.db.clone();
        let mut write = self.inner.begin(&mut db).await?;
        let messages: Vec<String> =
            AgentMessageRow::filter(AgentMessageRow::fields().chat_id().eq(id.0.as_str()))
                .select(AgentMessageRow::fields().id())
                .exec(write.exec())
                .await?;
        for chunk in messages.chunks(db::IN_LIST_CHUNK) {
            AgentStepRow::filter(AgentStepRow::fields().message_id().in_list(chunk))
                .delete()
                .exec(write.exec())
                .await?;
        }
        AgentMessageRow::filter(AgentMessageRow::fields().chat_id().eq(id.0.as_str()))
            .delete()
            .exec(write.exec())
            .await?;
        AgentActRow::filter(AgentActRow::fields().chat_id().eq(id.0.as_str()))
            .delete()
            .exec(write.exec())
            .await?;
        AgentChatRow::filter_by_id(&id.0)
            .delete()
            .exec(write.exec())
            .await?;
        write.commit().await
    }

    /// Chat `id`'s messages, oldest first, each with its steps in order. `None` when there is no
    /// such chat. An answer left running by an earlier launch reads as
    /// [`ChatState::Stopped`], with what it had said, and its unfinished steps have no outcome.
    ///
    /// # Errors
    /// On database failures.
    pub async fn chat_messages(&self, id: &ChatId) -> Result<Option<Vec<ChatMessage>>> {
        let mut db = self.inner.db.clone();
        // One snapshot, so a message is never read without the steps it had then.
        let mut tx = db.transaction().await?;
        if AgentChatRow::filter_by_id(&id.0)
            .first()
            .exec(&mut tx)
            .await?
            .is_none()
        {
            tx.commit().await?;
            return Ok(None);
        }
        let mut rows =
            AgentMessageRow::filter(AgentMessageRow::fields().chat_id().eq(id.0.as_str()))
                .exec(&mut tx)
                .await?;
        rows.sort_by(|a, b| (a.number, &a.id).cmp(&(b.number, &b.id)));
        let ids: Vec<&str> = rows.iter().map(|row| row.id.as_str()).collect();
        let mut steps: HashMap<String, Vec<ChatStep>> = HashMap::new();
        for chunk in ids.chunks(db::IN_LIST_CHUNK) {
            let found = AgentStepRow::filter(AgentStepRow::fields().message_id().in_list(chunk))
                .exec(&mut tx)
                .await?;
            for row in found {
                steps.entry(row.message_id).or_default().push(ChatStep {
                    number: row.number,
                    tool: row.tool,
                    arguments: row.arguments.0,
                    outcome: row.outcome.0,
                });
            }
        }
        tx.commit().await?;
        let session = self.inner.session;
        Ok(Some(
            rows.into_iter()
                .map(|row| {
                    let mut steps = steps.remove(&row.id).unwrap_or_default();
                    steps.sort_by_key(|step| step.number);
                    let state = match ChatState::parse(&row.state) {
                        ChatState::Running if row.session != Some(session) => ChatState::Stopped,
                        state => state,
                    };
                    ChatMessage {
                        id: row.id,
                        number: row.number,
                        role: ChatRole::parse(&row.role),
                        text: row.text,
                        context: row.context.0.into_iter().map(ThreadId::new).collect(),
                        state,
                        note: row.note,
                        at: row.created_at,
                        steps,
                    }
                })
                .collect(),
        ))
    }

    /// Adds `new` to the end of `chat` at `now`, which moves the chat to the top of
    /// [`chats`](Self::chats). `None` when the chat is gone, and then nothing is written.
    ///
    /// `None` too, with nothing written, while the chat's last message is an answer that a run
    /// of this open of the store is still writing: a chat has one answer under way at most, so a
    /// second tab that hasn't read the first's question yet can't send into the middle of it.
    /// The chat is still there then, and [`chat_messages`](Self::chat_messages) says so. An
    /// answer left running by an earlier open is in nobody's way.
    ///
    /// # Errors
    /// On database failures.
    pub async fn add_chat_message(
        &self,
        chat: &ChatId,
        new: NewChatMessage,
        now: Timestamp,
    ) -> Result<Option<ChatMessage>> {
        let mut db = self.inner.db.clone();
        let mut write = self.inner.begin(&mut db).await?;
        if AgentChatRow::filter_by_id(&chat.0)
            .first()
            .exec(write.exec())
            .await?
            .is_none()
        {
            write.commit().await?;
            return Ok(None);
        }
        let numbers: Vec<u32> =
            AgentMessageRow::filter(AgentMessageRow::fields().chat_id().eq(chat.0.as_str()))
                .select(AgentMessageRow::fields().number())
                .exec(write.exec())
                .await?;
        // The answers still being written, which are few, and of them the chat's last message
        // when this open's own run is the one writing it.
        let fields = AgentMessageRow::fields();
        let running = AgentMessageRow::filter(
            fields
                .chat_id()
                .eq(chat.0.as_str())
                .and(fields.state().eq(ChatState::Running.as_str())),
        )
        .exec(write.exec())
        .await?;
        let last = numbers.iter().copied().max();
        let answering = running.iter().any(|row| {
            Some(row.number) == last
                && row.role == ChatRole::Assistant.as_str()
                && row.session == Some(self.inner.session)
        });
        if answering {
            write.commit().await?;
            return Ok(None);
        }
        let message = ChatMessage {
            id: new_id(),
            number: next(&numbers),
            role: new.role,
            text: new.text,
            context: new.context,
            state: new.state,
            note: None,
            at: now,
            steps: Vec::new(),
        };
        let context: Vec<String> = message
            .context
            .iter()
            .map(|thread| thread.as_str().to_owned())
            .collect();
        AgentMessageRow::create()
            .id(&message.id)
            .chat_id(&chat.0)
            .number(message.number)
            .role(message.role.as_str())
            .text(&message.text)
            .context(Json(context))
            .state(message.state.as_str())
            .note(None::<String>)
            .session(self.session_of(message.state))
            .created_at(now)
            .exec(write.exec())
            .await?;
        AgentChatRow::filter_by_id(&chat.0)
            .update()
            .updated_at(now)
            .exec(write.exec())
            .await?;
        write.commit().await?;
        Ok(Some(message))
    }

    /// Replaces what message `message` says, as an answer's text arrives. A message that is gone
    /// (its chat was deleted) is left gone, and one that has ended is left as it ended, so a
    /// late write from a stopped run changes nothing.
    ///
    /// # Errors
    /// On database failures.
    pub async fn set_chat_text(&self, message: &str, text: &str) -> Result<()> {
        let mut db = self.inner.db.clone();
        let mut write = self.inner.begin(&mut db).await?;
        let running = AgentMessageRow::filter_by_id(message)
            .first()
            .exec(write.exec())
            .await?
            .is_some_and(|row| row.state == ChatState::Running.as_str());
        if !running {
            return write.commit().await;
        }
        AgentMessageRow::filter_by_id(message)
            .update()
            .text(text)
            .exec(write.exec())
            .await?;
        write.commit().await
    }

    /// Ends message `message` at `now`: how it ended, what it says in the end, and the note
    /// under it (why the run failed, when it did). Its chat moves to the top of
    /// [`chats`](Self::chats). A message that is gone (its chat was deleted) is left gone, and
    /// one that has already ended is left as it ended: the first ending wins.
    ///
    /// # Errors
    /// On database failures.
    pub async fn finish_chat_message(
        &self,
        message: &str,
        state: ChatState,
        text: &str,
        note: Option<&str>,
        now: Timestamp,
    ) -> Result<()> {
        let mut db = self.inner.db.clone();
        let mut write = self.inner.begin(&mut db).await?;
        let Some(row) = AgentMessageRow::filter_by_id(message)
            .first()
            .exec(write.exec())
            .await?
        else {
            return write.commit().await;
        };
        if row.state != ChatState::Running.as_str() {
            return write.commit().await;
        }
        AgentMessageRow::filter_by_id(message)
            .update()
            .state(state.as_str())
            .text(text)
            .note(note.map(str::to_owned))
            .session(self.session_of(state))
            .exec(write.exec())
            .await?;
        AgentChatRow::filter_by_id(&row.chat_id)
            .update()
            .updated_at(now)
            .exec(write.exec())
            .await?;
        write.commit().await
    }

    /// Records that the agent called `tool` with `arguments` for message `message`, and returns
    /// the step's number within the message, from 1. `None` when the message is gone (its chat
    /// was deleted) or has ended (the user stopped it, say), and then nothing is written: an
    /// answer that has ended gains no step, so a tool call a stopped run still had queued
    /// leaves nothing behind.
    ///
    /// # Errors
    /// On database failures.
    pub async fn start_chat_step(
        &self,
        message: &str,
        tool: &str,
        arguments: &serde_json::Value,
    ) -> Result<Option<u32>> {
        let mut db = self.inner.db.clone();
        let mut write = self.inner.begin(&mut db).await?;
        let running = AgentMessageRow::filter_by_id(message)
            .first()
            .exec(write.exec())
            .await?
            .is_some_and(|row| row.state == ChatState::Running.as_str());
        if !running {
            write.commit().await?;
            return Ok(None);
        }
        let numbers: Vec<u32> =
            AgentStepRow::filter(AgentStepRow::fields().message_id().eq(message))
                .select(AgentStepRow::fields().number())
                .exec(write.exec())
                .await?;
        let number = next(&numbers);
        AgentStepRow::create()
            .message_id(message)
            .number(number)
            .tool(tool)
            .arguments(Json(arguments.clone()))
            .outcome(Json(None::<StepOutcome>))
            .exec(write.exec())
            .await?;
        write.commit().await?;
        Ok(Some(number))
    }

    /// Records how step `number` of message `message` ended. A step that is gone (its chat was
    /// deleted) is left gone. One whose message has ended is left as it was when the message
    /// ended: a step the user's Stop cut off stays without an outcome, however its tool call
    /// comes back afterwards, so a stopped answer reads the same from then on.
    ///
    /// # Errors
    /// On database failures.
    pub async fn finish_chat_step(
        &self,
        message: &str,
        number: u32,
        outcome: StepOutcome,
    ) -> Result<()> {
        let mut db = self.inner.db.clone();
        let mut write = self.inner.begin(&mut db).await?;
        let running = AgentMessageRow::filter_by_id(message)
            .first()
            .exec(write.exec())
            .await?
            .is_some_and(|row| row.state == ChatState::Running.as_str());
        if !running {
            return write.commit().await;
        }
        let fields = AgentStepRow::fields();
        AgentStepRow::filter(
            fields
                .message_id()
                .eq(message)
                .and(fields.number().eq(number)),
        )
        .update()
        .outcome(Json(Some(outcome)))
        .exec(write.exec())
        .await?;
        write.commit().await
    }

    /// The AI choice's word (like `claude`) the user was last told the agent runs with, or
    /// `None` if they were never told.
    ///
    /// # Errors
    /// On database failures.
    pub async fn agent_notice(&self) -> Result<Option<String>> {
        let mut db = self.inner.db.clone();
        db::kv_get(&mut db, AGENT_NOTICE).await
    }

    /// Records that the user was told the agent runs with the AI choice whose word is `word`.
    ///
    /// # Errors
    /// On database failures.
    pub async fn set_agent_notice(&self, word: &str) -> Result<()> {
        let mut db = self.inner.db.clone();
        let mut write = self.inner.begin(&mut db).await?;
        db::kv_set(write.exec(), AGENT_NOTICE, &word).await?;
        write.commit().await
    }

    /// What a message in `state` stores as its session: this open's number while it runs, and
    /// nothing once it has ended.
    fn session_of(&self, state: ChatState) -> Option<i64> {
        (state == ChatState::Running).then_some(self.inner.session)
    }
}

/// The number after the highest of `numbers`, from 1.
pub(crate) fn next(numbers: &[u32]) -> u32 {
    numbers
        .iter()
        .max()
        .map_or(1, |last| last.saturating_add(1))
}

/// A number for one open of a store, random each time ([`Store::chat_messages`]).
pub(crate) fn new_session() -> i64 {
    i64::from_ne_bytes(random())
}

/// A new id for a chat, a message or an act: 16 lower-case hex digits.
pub(crate) fn new_id() -> String {
    format!("{:016x}", u64::from_ne_bytes(random()))
}

/// Eight random bytes.
fn random() -> [u8; 8] {
    let mut bytes = [0u8; 8];
    getrandom::fill(&mut bytes).expect("the system has a source of randomness");
    bytes
}

/// `title` as a chat keeps it: on one line, with single spaces, trimmed, and cut to
/// [`TITLE_LIMIT`] characters.
fn clean_title(title: &str) -> String {
    let line = title.split_whitespace().collect::<Vec<_>>().join(" ");
    let cut: String = line.chars().take(TITLE_LIMIT).collect();
    cut.trim_end().to_owned()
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

    #[test]
    fn a_title_is_cleaned_to_one_short_line() {
        assert_eq!(clean_title("Renewals\nto answer"), "Renewals to answer");
        assert_eq!(
            clean_title("  Renewals\r\n\tto   answer before Friday \n"),
            "Renewals to answer before Friday"
        );
        assert_eq!(clean_title(&"é".repeat(200)), "é".repeat(80));
        // The cut lands after a space, which doesn't stay at the end.
        let cut = clean_title(&format!("{} & Lena Ortiz", "renewal".repeat(11)));
        assert_eq!(cut, format!("{} &", "renewal".repeat(11)));
        assert_eq!(cut.chars().count(), 79);
        assert_eq!(clean_title(" \n\t "), "");
    }

    #[test]
    fn ids_are_16_lower_case_hex_digits_and_differ() {
        let (one, other) = (new_id(), new_id());
        for id in [&one, &other] {
            assert_eq!(id.len(), 16, "{id}");
            assert!(
                id.chars()
                    .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c)),
                "{id}"
            );
        }
        assert_ne!(one, other);
        assert_ne!(new_session(), new_session());
    }

    #[test]
    fn roles_and_states_are_stored_by_name_and_unknown_ones_read_safely() {
        for role in [ChatRole::User, ChatRole::Assistant] {
            assert_eq!(ChatRole::parse(role.as_str()), role);
        }
        for state in [
            ChatState::Done,
            ChatState::Running,
            ChatState::Stopped,
            ChatState::Failed,
            ChatState::StepLimit,
        ] {
            assert_eq!(ChatState::parse(state.as_str()), state);
        }
        // What a later Exo might write: never the user's words, never still running.
        assert_eq!(ChatRole::parse("tool"), ChatRole::Assistant);
        assert_eq!(ChatState::parse("waiting_for_a_yes"), ChatState::Stopped);
    }

    #[test]
    fn numbers_go_on_from_the_highest() {
        assert_eq!(next(&[]), 1);
        assert_eq!(next(&[2, 1]), 3);
    }
}
