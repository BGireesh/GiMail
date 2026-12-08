//! The agent's acts: each change it made to this account's mail or calendar, and each one it
//! proposed for the user to decide on. They are kept in the account's store, on this device
//! only, and never reach the mail server.
//!
//! An act belongs to a chat and to the answer that made it, and is numbered from 1 in the order
//! the chat's acts were made. It is in the table `agent_acts`, which Clear Cache and Restart
//! keeps and signing out deletes with the store. Deleting a chat deletes its acts with it
//! ([`Store::delete_chat`]).
//!
//! An act's state says where it stands ([`ActState`]), and moves only through
//! [`Store::move_act`], which checks the state it moves from in the same write. So of two
//! presses of one button, in two tabs or one after the other, one moves the act and the other is
//! told it didn't.
//!
//! None of the writes here ticks [`Store::changes`], so the mail list doesn't load again for an
//! act. A write to an act whose chat was deleted changes nothing.
//!
//! An act's payload holds what the user's mail says and what the agent wrote, so every type here
//! that holds such text has a `Debug` that shows lengths only.

use std::fmt;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use toasty::Json;

use crate::chats::{ChatId, characters, new_id, next};
use crate::db::{AgentActRow, AgentChatRow, AgentMessageRow};
use crate::error::Result;
use crate::store::Store;

/// The most bytes an act's payload has, written as JSON: 256 KiB.
const PAYLOAD_LIMIT: usize = 256 * 1024;

/// An act's id: 16 lower-case hex digits, made when the act is.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ActId(pub String);

/// Where an act stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ActState {
    /// The change is being made. One left like this may not have finished.
    Doing,
    /// The change was made.
    Done,
    /// The change was made and then taken back.
    Undone,
    /// The agent proposed it, and the user hasn't decided.
    Proposed,
    /// The user said yes, and it was carried out or is about to be.
    Approved,
    /// The user said no.
    Declined,
    /// It couldn't be done. The act's note says why.
    Failed,
}

impl ActState {
    /// How it's stored: `doing`, `done`, `undone`, `proposed`, `approved`, `declined` or
    /// `failed`.
    fn as_str(self) -> &'static str {
        match self {
            Self::Doing => "doing",
            Self::Done => "done",
            Self::Undone => "undone",
            Self::Proposed => "proposed",
            Self::Approved => "approved",
            Self::Declined => "declined",
            Self::Failed => "failed",
        }
    }

    /// The state stored as `stored`. Anything unknown reads as failed: nothing can be approved
    /// or taken back from it, and nothing says it was done.
    fn parse(stored: &str) -> Self {
        match stored {
            "doing" => Self::Doing,
            "done" => Self::Done,
            "undone" => Self::Undone,
            "proposed" => Self::Proposed,
            "approved" => Self::Approved,
            "declined" => Self::Declined,
            _ => Self::Failed,
        }
    }
}

/// One thing the agent did, or proposed.
#[derive(Clone, PartialEq)]
pub struct Act {
    /// The act's id.
    pub id: ActId,
    /// The chat it was made in.
    pub chat: ChatId,
    /// The id of the answer that made it.
    pub message: String,
    /// Its number within the chat, from 1, in the order the chat's acts were made.
    pub number: u32,
    /// What it does, like `star` or `send`.
    pub kind: String,
    /// Where it stands.
    pub state: ActState,
    /// What it changed or would change, and everything its card shows.
    pub payload: serde_json::Value,
    /// What is said on its card: how it ended, or why it failed.
    pub note: Option<String>,
    /// When it was made.
    pub created: Timestamp,
    /// When its state last moved, or `None` if it never has.
    pub decided: Option<Timestamp>,
}

/// Shows where it stands and how long each part is, and none of its words. The payload is the
/// user's mail and what the agent wrote about it.
impl fmt::Debug for Act {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Act")
            .field("id", &self.id)
            .field("chat", &self.chat)
            .field("message", &self.message)
            .field("number", &self.number)
            .field("kind", &characters(&self.kind))
            .field("state", &self.state)
            .field(
                "payload",
                &format_args!("{} bytes", self.payload.to_string().len()),
            )
            .field("note", &self.note.as_deref().map(characters))
            .field("created", &self.created)
            .field("decided", &self.decided)
            .finish()
    }
}

/// An act to record.
#[derive(Clone, PartialEq)]
pub struct NewAct {
    /// The chat it is made in.
    pub chat: ChatId,
    /// The id of the answer that makes it.
    pub message: String,
    /// What it does, like `star` or `send`.
    pub kind: String,
    /// Where it starts: [`ActState::Doing`] for a change about to be made,
    /// [`ActState::Proposed`] for one the user decides on.
    pub state: ActState,
    /// What it changes or would change, and everything its card shows.
    pub payload: serde_json::Value,
}

/// Shows where it starts and how long each part is, and none of its words.
impl fmt::Debug for NewAct {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NewAct")
            .field("chat", &self.chat)
            .field("message", &self.message)
            .field("kind", &characters(&self.kind))
            .field("state", &self.state)
            .field(
                "payload",
                &format_args!("{} bytes", self.payload.to_string().len()),
            )
            .finish()
    }
}

impl Store {
    /// Records `new` at `now`, with a new id of 16 lower-case hex digits and the number after
    /// the highest of its chat's acts. `None`, with nothing written, when the chat is gone, when
    /// the answer is gone or isn't the chat's, or when the payload written as JSON is over
    /// 256 KiB.
    ///
    /// # Errors
    /// On database failures.
    pub async fn add_act(&self, new: NewAct, now: Timestamp) -> Result<Option<Act>> {
        if new.payload.to_string().len() > PAYLOAD_LIMIT {
            return Ok(None);
        }
        let mut db = self.inner.db.clone();
        let mut write = self.inner.begin(&mut db).await?;
        let chat = AgentChatRow::filter_by_id(&new.chat.0)
            .first()
            .exec(write.exec())
            .await?;
        let message = AgentMessageRow::filter_by_id(&new.message)
            .first()
            .exec(write.exec())
            .await?;
        if chat.is_none() || message.is_none_or(|row| row.chat_id != new.chat.0) {
            write.commit().await?;
            return Ok(None);
        }
        let numbers: Vec<u32> =
            AgentActRow::filter(AgentActRow::fields().chat_id().eq(new.chat.0.as_str()))
                .select(AgentActRow::fields().number())
                .exec(write.exec())
                .await?;
        let act = Act {
            id: ActId(new_id()),
            chat: new.chat,
            message: new.message,
            number: next(&numbers),
            kind: new.kind,
            state: new.state,
            payload: new.payload,
            note: None,
            created: now,
            decided: None,
        };
        AgentActRow::create()
            .id(&act.id.0)
            .chat_id(&act.chat.0)
            .message_id(&act.message)
            .number(act.number)
            .kind(&act.kind)
            .state(act.state.as_str())
            .payload(Json(act.payload.clone()))
            .note(None::<String>)
            .created_at(now)
            .decided_at(None::<Timestamp>)
            .exec(write.exec())
            .await?;
        write.commit().await?;
        Ok(Some(act))
    }

    /// Chat `chat`'s acts, in the order they were made. None for a chat that isn't there.
    ///
    /// # Errors
    /// On database failures.
    pub async fn chat_acts(&self, chat: &ChatId) -> Result<Vec<Act>> {
        let mut db = self.inner.db.clone();
        let mut rows = AgentActRow::filter(AgentActRow::fields().chat_id().eq(chat.0.as_str()))
            .exec(&mut db)
            .await?;
        rows.sort_by(|a, b| (a.number, &a.id).cmp(&(b.number, &b.id)));
        Ok(rows.into_iter().map(act_of).collect())
    }

    /// Act `id`, or `None` when there is no such act: it was never made, or its chat was
    /// deleted.
    ///
    /// # Errors
    /// On database failures.
    pub async fn act(&self, id: &ActId) -> Result<Option<Act>> {
        let mut db = self.inner.db.clone();
        Ok(AgentActRow::filter_by_id(&id.0)
            .first()
            .exec(&mut db)
            .await?
            .map(act_of))
    }

    /// Moves act `id` to `to` at `now`, but only if its state is one of `from`, and says whether
    /// it did. The check and the move are one write, so of two callers moving one act from the
    /// same state, one is told `true` and the other `false`. A move replaces the act's note with
    /// `note` when there is one, and keeps the note it had otherwise. `false`, with nothing
    /// written, when the act is in another state or is gone (its chat was deleted).
    ///
    /// # Errors
    /// On database failures.
    pub async fn move_act(
        &self,
        id: &ActId,
        from: &[ActState],
        to: ActState,
        note: Option<&str>,
        now: Timestamp,
    ) -> Result<bool> {
        let mut db = self.inner.db.clone();
        let mut write = self.inner.begin(&mut db).await?;
        let movable = AgentActRow::filter_by_id(&id.0)
            .first()
            .exec(write.exec())
            .await?
            .is_some_and(|row| from.contains(&ActState::parse(&row.state)));
        if !movable {
            write.commit().await?;
            return Ok(false);
        }
        let mut update = AgentActRow::filter_by_id(&id.0)
            .update()
            .state(to.as_str())
            .decided_at(Some(now));
        if let Some(note) = note {
            update = update.note(Some(note.to_owned()));
        }
        update.exec(write.exec()).await?;
        write.commit().await?;
        Ok(true)
    }

    /// Replaces act `id`'s payload, as a change records what it found before it was made. An
    /// act that is gone (its chat was deleted) is left gone. A payload that written as JSON is
    /// over 256 KiB is not stored, and the act keeps the one it had.
    ///
    /// # Errors
    /// On database failures.
    pub async fn set_act_payload(&self, id: &ActId, payload: &serde_json::Value) -> Result<()> {
        if payload.to_string().len() > PAYLOAD_LIMIT {
            return Ok(());
        }
        let mut db = self.inner.db.clone();
        let mut write = self.inner.begin(&mut db).await?;
        AgentActRow::filter_by_id(&id.0)
            .update()
            .payload(Json(payload.clone()))
            .exec(write.exec())
            .await?;
        write.commit().await
    }
}

/// The act `row` holds.
fn act_of(row: AgentActRow) -> Act {
    Act {
        id: ActId(row.id),
        chat: ChatId(row.chat_id),
        message: row.message_id,
        number: row.number,
        kind: row.kind,
        state: ActState::parse(&row.state),
        payload: row.payload.0,
        note: row.note,
        created: row.created_at,
        decided: row.decided_at,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_of_an_act_shows_none_of_its_words() {
        let at: Timestamp = "2026-12-08T09:30:00Z".parse().expect("a time");
        let payload = serde_json::json!({
            "to": ["lena@ortizproperty.com"],
            "subject": "Re: Lease renewal",
            "body": "Thursday works for the walkthrough."
        });
        let act = Act {
            id: ActId("7f3a9c2e41d05b68".to_owned()),
            chat: ChatId("c41d05b687f3a9c2".to_owned()),
            message: "05b687f3a9c2c41d".to_owned(),
            number: 3,
            kind: "send".to_owned(),
            state: ActState::Failed,
            payload: payload.clone(),
            note: Some("Gmail refused the lease reply".to_owned()),
            created: at,
            decided: Some(at),
        };
        let new = NewAct {
            chat: act.chat.clone(),
            message: act.message.clone(),
            kind: "send".to_owned(),
            state: ActState::Proposed,
            payload: payload.clone(),
        };
        let shown = format!("{act:?} {new:?}");
        for word in [
            "lena", "ortiz", "ease", "Thursday", "subject", "send", "Gmail",
        ] {
            assert!(!shown.contains(word), "{word} in {shown}");
        }
        assert!(
            shown.contains(&format!("{} bytes", payload.to_string().len())),
            "the payload's size: {shown}"
        );
        assert!(
            shown.contains("29 characters") && shown.contains("4 characters"),
            "the note's and the kind's lengths: {shown}"
        );
        assert!(
            shown.contains("Failed") && shown.contains("Proposed") && shown.contains("number: 3"),
            "where it stands: {shown}"
        );
    }

    #[test]
    fn states_are_stored_by_name_and_an_unknown_one_reads_as_failed() {
        for (state, stored) in [
            (ActState::Doing, "doing"),
            (ActState::Done, "done"),
            (ActState::Undone, "undone"),
            (ActState::Proposed, "proposed"),
            (ActState::Approved, "approved"),
            (ActState::Declined, "declined"),
            (ActState::Failed, "failed"),
        ] {
            assert_eq!(state.as_str(), stored);
            assert_eq!(ActState::parse(stored), state);
        }
        // What a later Exo might write: never done, never still to approve or take back.
        for stored in ["sending", "Done", "PROPOSED", "", " approved"] {
            assert_eq!(ActState::parse(stored), ActState::Failed, "{stored:?}");
        }
    }
}
