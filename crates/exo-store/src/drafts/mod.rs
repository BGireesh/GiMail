//! Drafts: Exo's record of each draft, kept locally and mirrored to a Gmail draft, and the held
//! sends behind undo send.
//!
//! Compose saves with [`Store::save_draft`], a local write the UI sees at once.
//! [`Store::push_drafts`] then brings Gmail up to date: it creates or updates the Gmail draft,
//! deletes discarded ones, and sends (`drafts.send`) those whose hold is over. A draft being
//! typed in is written at most every 5 s (30 s with files), which coalesces its saves. Its latest
//! save goes once the pace allows. A save that Gmail already has, with its content unchanged,
//! isn't written at all. Like the outbox, a push that fails for a reason that retrying can fix
//! backs off and tries again. Held sends survive a restart and go out once due. A send Gmail
//! won't take is a failed draft until it's edited, sent again or discarded.

mod files;
mod marks;
mod model;
mod sync;

use jiff::Timestamp;

pub(crate) use marks::{EditableDraft, Marks, editable, marks};
pub(crate) use model::UNTIL_COMPLETE;
pub use model::{
    Address, AttachmentSource, Draft, DraftAction, DraftAttachment, DraftFailure, DraftRecord,
    DraftReminder, DraftReport, SendFailure, SendLater, SentDraft, StoredDraft, Upload, Uploads,
};
pub(crate) use sync::content;

use self::files::local_files;
use crate::db::{DraftRow, MessageRow};
use crate::error::Result;
use crate::ids::ThreadId;
use crate::ids::labels::{DRAFT, SENT};
use crate::store::{Store, reindex};

impl Store {
    /// Saves `draft` locally, to be written to Gmail by the next
    /// [`push_drafts`](Self::push_drafts) unless Gmail has its content already. Saving a
    /// discarded draft brings it back (undo discard), saving a held one keeps its hold, and a
    /// failed one is a draft again.
    ///
    /// # Errors
    /// On database failures.
    pub async fn save_draft(&self, draft: Draft) -> Result<()> {
        let Draft {
            id,
            thread,
            adopted,
            record,
            raw,
            complete,
            sending,
        } = draft;
        let not_before = (!complete).then_some(UNTIL_COMPLETE);
        let mut db = self.inner.db.clone();
        let mut write = self.inner.begin(&mut db).await?;
        let thread = thread.map(|thread| thread.as_str().to_owned());
        let files = local_files(&record);
        let thread = match DraftRow::filter_by_id(&id)
            .first()
            .exec(write.exec())
            .await?
        {
            Some(row) => {
                // When Gmail has this content already, the save is Gmail's too, with nothing to
                // write. A write of an older revision that's under way marks only that revision
                // as Gmail's when it ends, so this one is written after it.
                let unchanged =
                    complete && !sending && self.inner.gmail_has(&row) == Some(content(&raw));
                self.inner.note_draft(&row);
                if unchanged {
                    self.inner.set_gmail_files(&id, files);
                }
                let revision = row.revision + 1;
                let thread = thread.or(row.thread_id);
                DraftRow::update_by_id(&id)
                    .thread_id(thread.clone())
                    .record(record)
                    .raw(raw)
                    .revision(revision)
                    .pushed(if unchanged { revision } else { row.pushed })
                    .discarded(false)
                    .failures(0)
                    .not_before(not_before)
                    .failure(None)
                    .failed_at(None)
                    .exec(write.exec())
                    .await?;
                thread
            }
            None => {
                // Gmail has none of a new draft's files, and a draft Gmail refuses keeps them
                // waiting.
                self.inner.uploads.send_modify(|uploads| {
                    uploads.insert(id.clone(), Upload::default());
                });
                // A draft taken over holds the message it took over until its first push, which
                // keeps compose from taking that message over a second time.
                DraftRow::create()
                    .id(&id)
                    .thread_id(thread.clone())
                    .draft_id(None)
                    .message_id(adopted)
                    .record(record)
                    .raw(raw)
                    .revision(1)
                    .pushed(0)
                    .discarded(false)
                    .send_at(None)
                    .failures(0)
                    .not_before(not_before)
                    .failure(None)
                    .failed_at(None)
                    .exec(write.exec())
                    .await?;
                thread
            }
        };
        // The thread's search index has the draft's text, from its record. A failed draft that
        // becomes a draft again also changes the thread's lists and row.
        if let Some(thread) = &thread {
            reindex(write.exec(), thread, &self.inner.router()).await?;
        }
        write.publish().await
    }

    /// The draft `id`, unless discarded.
    ///
    /// # Errors
    /// On database failures.
    pub async fn draft(&self, id: &str) -> Result<Option<StoredDraft>> {
        let mut db = self.inner.db.clone();
        let row = DraftRow::filter_by_id(id).first().exec(&mut db).await?;
        Ok(row
            .filter(|row| !row.discarded)
            .inspect(|row| self.inner.note_draft(row))
            .map(StoredDraft::from))
    }

    /// What the store shows of the end of draft `id`, whose message has the Message-ID
    /// `rfc822_id`, once [`draft`](Self::draft) no longer has it. `Some(true)` when it was sent:
    /// a stored message that isn't a draft and that the mail server filed as sent has that
    /// Message-ID. `Some(false)` when it was discarded: its row says so. `None` when the store
    /// shows neither, which is so for a draft that is still there, for a discarded draft whose
    /// row has gone with its Gmail draft, and for a sent one whose message isn't stored yet.
    ///
    /// A draft's row goes when it is sent, and also once a discard reaches the mail server or the
    /// draft is deleted elsewhere, so a row that is gone doesn't say the mail went.
    ///
    /// The draft's row is read first, by its id, and a draft that is still there is answered
    /// from it alone. The sent message is looked for only after that: among the messages of
    /// `thread` when the draft has one, which is what a reply's caller gives, and otherwise
    /// among all the stored messages, which no index helps with, so a caller that asks often
    /// gives a thread or asks rarely. With an empty `rfc822_id` no message is looked for at
    /// all, and only a discard shows.
    ///
    /// # Errors
    /// On database failures.
    pub async fn draft_went(
        &self,
        id: &str,
        rfc822_id: &str,
        thread: Option<&ThreadId>,
    ) -> Result<Option<bool>> {
        let mut db = self.inner.db.clone();
        let row = DraftRow::filter_by_id(id).first().exec(&mut db).await?;
        let discarded = match row {
            Some(row) if !row.discarded => return Ok(None),
            Some(_) => true,
            None => false,
        };
        if !rfc822_id.is_empty() {
            let messages = match thread {
                Some(thread) => {
                    MessageRow::filter_by_thread_id(thread.as_str())
                        .exec(&mut db)
                        .await?
                }
                None => {
                    MessageRow::filter(MessageRow::fields().rfc822_id().eq(rfc822_id))
                        .exec(&mut db)
                        .await?
                }
            };
            let sent = messages.into_iter().any(|message| {
                let has = |label: &str| message.label_ids.iter().any(|held| held == label);
                message.rfc822_id.as_deref() == Some(rfc822_id) && has(SENT) && !has(DRAFT)
            });
            if sent {
                return Ok(Some(true));
            }
        }
        Ok(discarded.then_some(false))
    }

    /// Every draft compose has, discarded ones aside.
    ///
    /// # Errors
    /// On database failures.
    pub async fn drafts(&self) -> Result<Vec<StoredDraft>> {
        let mut db = self.inner.db.clone();
        let rows = DraftRow::all().exec(&mut db).await?;
        Ok(rows
            .into_iter()
            .filter(|row| !row.discarded)
            .inspect(|row| self.inner.note_draft(row))
            .map(StoredDraft::from)
            .collect())
    }

    /// Discards draft `id`. It's gone from reads at once, and its Gmail draft is deleted on the
    /// next push. [`save_draft`](Self::save_draft) brings it back.
    ///
    /// # Errors
    /// On database failures.
    pub async fn discard_draft(&self, id: &str) -> Result<()> {
        let mut db = self.inner.db.clone();
        let mut write = self.inner.begin(&mut db).await?;
        let Some(row) = DraftRow::filter_by_id(id)
            .first()
            .exec(write.exec())
            .await?
        else {
            return write.commit().await;
        };
        DraftRow::update_by_id(id)
            .discarded(true)
            .send_at(None)
            .failures(0)
            .not_before(None)
            .failure(None)
            .failed_at(None)
            .exec(write.exec())
            .await?;
        if let Some(thread) = &row.thread_id {
            reindex(write.exec(), thread, &self.inner.router()).await?;
        }
        write.publish().await
    }

    /// Holds draft `id` for sending at `at`, when a later push sends it. A held draft's hold
    /// moves to `at`, and a failed one is sent again. A draft due now is tried on the next push,
    /// even while its saves back off (Instant Send, quitting, Google signing the account out).
    ///
    /// # Errors
    /// On database failures.
    pub async fn send_draft(&self, id: &str, at: Timestamp) -> Result<()> {
        let mut db = self.inner.db.clone();
        let mut write = self.inner.begin(&mut db).await?;
        if let Some(row) = DraftRow::filter_by_id(id)
            .first()
            .exec(write.exec())
            .await?
        {
            let not_before = if at <= Timestamp::now() {
                row.not_before.filter(|at| *at == UNTIL_COMPLETE)
            } else {
                row.not_before
            };
            DraftRow::update_by_id(id)
                .send_at(Some(at))
                .not_before(not_before)
                .failure(None)
                .failed_at(None)
                .exec(write.exec())
                .await?;
            if let Some(thread) = &row.thread_id {
                reindex(write.exec(), thread, &self.inner.router()).await?;
            }
        }
        write.publish().await?;
        self.inner.give_reminder(id).await?;
        Ok(())
    }

    /// Schedules draft `id` for its Send later time. It's held until then, as a Gmail draft
    /// meanwhile, and the push sends it once due (at the next launch if Exo isn't running then).
    /// The thread's messages are recorded, so a reply that calls off an `if no reply` send can be
    /// told apart. A draft without a time isn't touched.
    ///
    /// # Errors
    /// On database failures.
    pub async fn schedule_draft(&self, id: &str) -> Result<()> {
        let mut db = self.inner.db.clone();
        let mut write = self.inner.begin(&mut db).await?;
        let Some(row) = DraftRow::filter_by_id(id)
            .first()
            .exec(write.exec())
            .await?
        else {
            return write.commit().await;
        };
        let mut record = row.record.0;
        let Some(later) = record.send_later.as_mut() else {
            return write.commit().await;
        };
        later.current_message_ids = match &row.thread_id {
            Some(thread) => {
                MessageRow::filter_by_thread_id(thread)
                    .select(MessageRow::fields().id())
                    .exec(write.exec())
                    .await?
            }
            None => Vec::new(),
        };
        let at = later.at;
        let not_before = if at <= Timestamp::now() {
            row.not_before.filter(|at| *at == UNTIL_COMPLETE)
        } else {
            row.not_before
        };
        DraftRow::update_by_id(id)
            .record(record)
            .send_at(Some(at))
            .not_before(not_before)
            .failure(None)
            .failed_at(None)
            .exec(write.exec())
            .await?;
        if let Some(thread) = &row.thread_id {
            reindex(write.exec(), thread, &self.inner.router()).await?;
        }
        write.publish().await?;
        self.inner.give_reminder(id).await?;
        Ok(())
    }

    /// Makes failed draft `id` a draft again, to edit (`Edit Message`). Its first edit is
    /// written at once, not at the pace of the write its send just made.
    ///
    /// # Errors
    /// On database failures.
    pub async fn recover_draft(&self, id: &str) -> Result<()> {
        self.inner
            .written
            .lock()
            .expect("never poisoned")
            .remove(id);
        let mut db = self.inner.db.clone();
        let mut write = self.inner.begin(&mut db).await?;
        if let Some(row) = DraftRow::filter_by_id(id)
            .first()
            .exec(write.exec())
            .await?
            .filter(|row| row.failure.is_some())
        {
            DraftRow::update_by_id(id)
                .failure(None)
                .failed_at(None)
                .exec(write.exec())
                .await?;
            if let Some(thread) = &row.thread_id {
                reindex(write.exec(), thread, &self.inner.router()).await?;
            }
        }
        write.publish().await
    }

    /// Gives held draft `id` `reminder` (or takes it off), and its thread with it. This is Remind
    /// me picked for a message just sent (`Set reminder` in the follow-up hint, and its Undo).
    /// Returns whether it was still unsent, so `false` means it already went (or isn't there).
    ///
    /// # Errors
    /// On database failures.
    pub async fn remind_draft(&self, id: &str, reminder: Option<DraftReminder>) -> Result<bool> {
        // A send in flight finishes first, as for undo send.
        let sending = self.inner.sending.lock().await;
        let mut db = self.inner.db.clone();
        let mut write = self.inner.begin(&mut db).await?;
        let Some(row) = DraftRow::filter_by_id(id)
            .first()
            .exec(write.exec())
            .await?
            .filter(|row| row.send_at.is_some() && !row.discarded)
        else {
            write.commit().await?;
            return Ok(false);
        };
        let mut record = row.record.0;
        record.reminder = reminder;
        DraftRow::update_by_id(id)
            .record(record)
            .exec(write.exec())
            .await?;
        write.publish().await?;
        drop(sending);
        if reminder.is_some() {
            self.inner.give_reminder(id).await?;
        } else {
            self.inner.take_back_reminder(id).await?;
        }
        Ok(true)
    }

    /// Undo send, which takes back a held send ([`cancel_send`](Self::cancel_send)) and the
    /// reminder it put on its thread. The thread gets back the reminder it had. Returns whether
    /// the send was still unsent.
    ///
    /// # Errors
    /// On database failures.
    pub async fn undo_send(&self, id: &str) -> Result<bool> {
        let held = self.cancel_send(id).await?;
        if held {
            self.inner.take_back_reminder(id).await?;
        }
        Ok(held)
    }

    /// Takes back a held send, or one that failed meanwhile, leaving the reminder it put on its
    /// thread (`Edit Message` on a scheduled send). [`undo_send`](Self::undo_send) takes that
    /// reminder back too. Returns whether it was still unsent, so `false` means it already went
    /// (or isn't there).
    ///
    /// # Errors
    /// On database failures.
    pub async fn cancel_send(&self, id: &str) -> Result<bool> {
        // A send in flight finishes first, after which it either went (the row is gone) or
        // didn't.
        let _sending = self.inner.sending.lock().await;
        let mut db = self.inner.db.clone();
        let mut write = self.inner.begin(&mut db).await?;
        let row = DraftRow::filter_by_id(id)
            .first()
            .exec(write.exec())
            .await?;
        let held = row
            .as_ref()
            .is_some_and(|row| (row.send_at.is_some() || row.failure.is_some()) && !row.discarded);
        if held {
            DraftRow::update_by_id(id)
                .send_at(None)
                .failure(None)
                .failed_at(None)
                .exec(write.exec())
                .await?;
            if let Some(thread) = row.and_then(|row| row.thread_id) {
                reindex(write.exec(), &thread, &self.inner.router()).await?;
            }
        }
        write.publish().await?;
        Ok(held)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Maya's reply to Lena Ortiz about the lease, as compose saves it.
    fn reply(id: &str, rfc822_id: &str) -> Draft {
        Draft {
            id: id.to_owned(),
            thread: None,
            adopted: None,
            record: DraftRecord {
                action: DraftAction::Reply,
                from: None,
                to: vec![Address {
                    name: Some("Lena Ortiz".to_owned()),
                    email: "lena@ortizproperty.com".to_owned(),
                }],
                cc: Vec::new(),
                bcc: Vec::new(),
                subject: "Re: lease renewal".to_owned(),
                body: "<div>Friday works for me.</div>".to_owned(),
                quoted_content: None,
                quoted_inlined: false,
                in_reply_to: Some("18c3b07d5e1a9c43".to_owned()),
                in_reply_to_rfc822: Some("lease-2@ortizproperty.com".to_owned()),
                references: Vec::new(),
                rfc822_id: rfc822_id.to_owned(),
                fingerprint: String::new(),
                attachments: Vec::new(),
                send_later: None,
                reminder: None,
            },
            raw: format!(
                "Message-ID: <{rfc822_id}>\r\nSubject: Re: lease renewal\r\n\r\nFriday works for me."
            ),
            complete: true,
            sending: false,
        }
    }

    /// Stores the message `id` with the Message-ID `rfc822_id` and `labels`, as a sync does.
    async fn store_message(store: &Store, id: &str, rfc822_id: &str, labels: &[&str]) {
        let mut row = crate::view::tests::message(
            id,
            1_796_742_020_000,
            "maya@brightmoor.co",
            &["lena@ortizproperty.com"],
            labels,
        );
        row.thread_id = "18c3b07d5e1a9c42".to_owned();
        row.rfc822_id = Some(rfc822_id.to_owned());
        let mut db = store.inner.db.clone();
        MessageRow::create()
            .id(row.id)
            .thread_id(row.thread_id)
            .version(row.version)
            .internal_date(row.internal_date)
            .label_ids(row.label_ids)
            .subject(row.subject)
            .snippet(row.snippet)
            .sender(row.sender)
            .sender_raw(row.sender_raw)
            .to(row.to)
            .cc(row.cc)
            .bcc(row.bcc)
            .reply_to(row.reply_to)
            .rfc822_id(row.rfc822_id)
            .in_reply_to(row.in_reply_to)
            .references(row.references)
            .list_id(row.list_id)
            .list_unsubscribe(row.list_unsubscribe)
            .list_unsubscribe_post(row.list_unsubscribe_post)
            .headers(row.headers)
            .size(row.size)
            .has_attachments(row.has_attachments)
            .exec(&mut db)
            .await
            .expect("the message is stored");
    }

    #[tokio::test]
    async fn a_draft_that_is_gone_went_only_when_its_sent_message_is_stored() {
        let dir = std::env::temp_dir().join(format!("exo-store-draft-went-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = Store::open(
            &dir,
            "maya@brightmoor.co",
            crate::Remote::gmail(
                gmail::Endpoints::google(),
                gmail::StaticToken("unused".into()),
            ),
        )
        .await
        .expect("opens");
        let (kept, discarded, sent) = ("draft-kept", "draft-discarded", "draft-sent");
        let rfc = |id: &str| format!("{id}.m4k2c9@brightmoor.co");

        // A draft that is still there: nothing is said of how it ended.
        store
            .save_draft(reply(kept, &rfc(kept)))
            .await
            .expect("saves");
        assert!(store.draft(kept).await.expect("reads").is_some());
        assert_eq!(
            store
                .draft_went(kept, &rfc(kept), None)
                .await
                .expect("reads"),
            None
        );
        // Nor while it is held to be sent: held is not sent.
        store
            .send_draft(kept, Timestamp::now() + jiff::SignedDuration::from_secs(20))
            .await
            .expect("holds");
        assert_eq!(
            store
                .draft_went(kept, &rfc(kept), None)
                .await
                .expect("reads"),
            None
        );
        // Its Gmail draft's message, which has the same Message-ID, is no sent mail.
        store_message(&store, "18c3b07d5e1a9d00", &rfc(kept), &[DRAFT]).await;
        assert_eq!(
            store
                .draft_went(kept, &rfc(kept), None)
                .await
                .expect("reads"),
            None
        );

        // A discarded draft reads as gone, as a sent one does, and is told apart from it.
        store
            .save_draft(reply(discarded, &rfc(discarded)))
            .await
            .expect("saves");
        store.discard_draft(discarded).await.expect("discards");
        assert_eq!(store.draft(discarded).await.expect("reads"), None);
        assert_eq!(
            store
                .draft_went(discarded, &rfc(discarded), None)
                .await
                .expect("reads"),
            Some(false)
        );

        // A draft with no row and no sent message: the store can't say what became of it.
        assert_eq!(store.draft(sent).await.expect("reads"), None);
        assert_eq!(
            store
                .draft_went(sent, &rfc(sent), None)
                .await
                .expect("reads"),
            None
        );
        assert_eq!(store.draft_went(sent, "", None).await.expect("reads"), None);
        // Another mail the user sent, and one that only came in with that Message-ID, say
        // nothing of this draft.
        store_message(
            &store,
            "18c3b07d5e1a9d01",
            &rfc(kept).replace("kept", "other"),
            &[SENT],
        )
        .await;
        store_message(&store, "18c3b07d5e1a9d02", &rfc(sent), &["INBOX"]).await;
        assert_eq!(
            store
                .draft_went(sent, &rfc(sent), None)
                .await
                .expect("reads"),
            None
        );
        // Once its sent message is stored, it went.
        store_message(&store, "18c3b07d5e1a9d03", &rfc(sent), &[SENT]).await;
        assert_eq!(
            store
                .draft_went(sent, &rfc(sent), None)
                .await
                .expect("reads"),
            Some(true)
        );
        // Looked for in its thread alone, it is found there and in no other thread, and it
        // isn't looked for at all without its Message-ID.
        let its = ThreadId::new("18c3b07d5e1a9c42");
        assert_eq!(
            store
                .draft_went(sent, &rfc(sent), Some(&its))
                .await
                .expect("reads"),
            Some(true)
        );
        let other = ThreadId::new("18c3b07d5e1a9c99");
        assert_eq!(
            store
                .draft_went(sent, &rfc(sent), Some(&other))
                .await
                .expect("reads"),
            None
        );
        assert_eq!(
            store.draft_went(sent, "", Some(&its)).await.expect("reads"),
            None
        );
        // Another mail of that thread, sent too, is not this draft's.
        assert_eq!(
            store
                .draft_went("draft-other", &rfc("draft-never"), Some(&its))
                .await
                .expect("reads"),
            None
        );
        // A draft that is still there is answered from its row, whatever is stored beside it.
        store_message(&store, "18c3b07d5e1a9d04", &rfc(kept), &[SENT]).await;
        assert_eq!(
            store
                .draft_went(kept, &rfc(kept), None)
                .await
                .expect("reads"),
            None
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
