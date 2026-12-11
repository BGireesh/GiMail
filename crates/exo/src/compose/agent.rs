//! What the mail agent needs of compose: writing a draft with no composer open, and opening,
//! sending and discarding a stored draft from a button on an act's card.
//!
//! A draft the agent writes is made by the same factory a composer's draft is ([`write`]), so
//! its recipients, subject, threading headers, signature and quote are the composer's. The
//! agent's tools run off the UI thread with the account's store alone, so [`write`] takes what
//! it needs of the account as a [`Writer`] and returns the draft ready for the store.
//!
//! The rest is the page's side, for the presses of `agent/press/draft.rs`: each is the
//! composer's own path for a draft the user has there, given a stored draft instead of the one
//! with the keyboard. [`seal`] is how the agent tells that a draft is still as it wrote it.

use exo_editor::Editor;
use exo_store::{
    Address, Alias, Draft, DraftAction, DraftRecord, MessageDetail, Settings, StoredDraft,
    ThreadDetail, ThreadId, labels,
};
use jiff::{Timestamp, tz::TimeZone};
use sha2::{Digest, Sha256};

use super::{
    Fields, Open, Sending, Surface, auto_bcc, checks, factory, lifecycle, outgoing, plain,
    recipients, save, send_toast, signature,
};

/// What `Send` on a card ends with when the draft isn't the one the card showed any more.
const CHANGED: &str =
    "The draft changed after this was proposed. Ask again, or send it from the draft.";
/// What `Send` on a card ends with when its act's seal can't be compared with the draft: an
/// earlier Email sealed drafts another way, so nothing says who changed what.
const NOT_THE_ONE: &str = "This draft isn't the one that was proposed. Ask again.";
/// How every seal that [`seal`] makes starts. One that starts otherwise was made another way, by
/// an earlier Email, and can't be compared with one made now.
const SEALED: &str = "2:";
/// What `Send` on a card ends with when the signature the mail would go out with isn't the one
/// the card showed.
const SIGNATURE_CHANGED: &str =
    "Your signature changed after this was proposed. Ask again, or send it from the draft.";

/// What [`write`] needs of the account a draft is written in.
pub(crate) struct Writer<'a> {
    /// The account's send-as aliases.
    pub aliases: &'a [Alias],
    /// The account's address.
    pub email: &'a str,
    /// The zone a quote's date is written in.
    pub zone: TimeZone,
    /// The account's settings: its signature's and Auto Bcc's.
    pub settings: &'a Settings,
    /// Whether the account is an Outlook one, whose signature is kept on the device.
    pub outlook: bool,
    /// The time the draft is made at.
    pub now: Timestamp,
}

impl Writer<'_> {
    /// The text of the signature the stored draft `stored` would go out with if it were sent
    /// now from this account, as a card shows it under the draft's text. `None` when it would
    /// go out with none. It is what `Send` on a card compares with what the card showed
    /// ([`crate::Mail::compose_send_stored`]).
    pub(crate) fn signature(&self, stored: &StoredDraft) -> Option<String> {
        let mut open = Open::stored(stored);
        open.body.signature_on_replies = self.settings.include_signature_on_replies();
        open.body.outlook = self.outlook;
        open.body.local_signature = self
            .settings
            .local_signature
            .clone()
            .filter(|text| !text.trim().is_empty());
        signature_text(&open, self.aliases)
    }
}

/// The draft [`write`] is to make.
pub(crate) enum Wanted<'a> {
    /// A reply to `message` of `thread`, to whoever the composer's Reply would write to.
    Reply {
        /// The thread the reply goes in.
        thread: &'a ThreadDetail,
        /// The message it answers.
        message: &'a MessageDetail,
    },
    /// A new message to `to`, with `subject`.
    New {
        /// Who it is to.
        to: Vec<Address>,
        /// Its subject.
        subject: String,
    },
}

/// A draft [`write`] made, with what a card must show of it that its record doesn't hold.
pub(crate) struct Drafted {
    /// The draft, ready for the store.
    pub draft: Draft,
    /// The text of the signature the draft is sent with, when it is sent with one.
    pub signature: Option<String>,
}

/// The text of the signature `open` is sent with, as a card shows it under the draft's own
/// text: the From alias's signature, or the device's on Outlook, when the draft carries its
/// content. `None` when it is sent with none, and for a draft whose `…` was opened, which has
/// its signature in its body.
fn signature_text(open: &Open, aliases: &[Alias]) -> Option<String> {
    if open.record.quoted_inlined || !signature::includes_content(open) {
        return None;
    }
    let html = signature::of_open(open, aliases)?;
    let text = plain::from_html(&html).replace("\r\n", "\n");
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

/// A draft as the composer would have made and saved it, with `body` (HTML) as what was typed:
/// `wanted` with `cc` and `bcc` added to its recipients, an address that is one already left
/// out. It has the account's signature and, for a reply, the quote of the original behind its
/// `…`, and the Auto Bcc addresses. A reply's inline images are named in its record and are
/// not in its message yet, so such a draft is marked incomplete and the account adds them the
/// next time it is saved, which sending does.
pub(crate) fn write(
    writer: &Writer<'_>,
    wanted: Wanted<'_>,
    cc: Vec<Address>,
    bcc: Vec<Address>,
    body: String,
) -> Drafted {
    let account = factory::Account {
        aliases: writer.aliases,
        email: writer.email,
        tz: writer.zone.clone(),
    };
    let (thread, mut record) = match wanted {
        Wanted::Reply { thread, message } => {
            let quoted = lifecycle::quoted_body(message, None);
            let record = factory::reply(
                &account,
                DraftAction::Reply,
                message,
                message.has_label(labels::SENT),
                &quoted,
                writer.now,
            );
            (Some(thread.id.as_str().to_owned()), record)
        }
        Wanted::New { to, subject } => {
            let fields = Fields {
                to,
                subject,
                ..Fields::default()
            };
            (None, factory::compose(&account, fields, writer.now))
        }
    };
    for (blind, added) in [(false, cc), (true, bcc)] {
        for address in added {
            let already = record
                .to
                .iter()
                .chain(&record.cc)
                .chain(&record.bcc)
                .any(|other| recipients::same_address(&other.email, &address.email));
            if already {
                continue;
            }
            if blind {
                record.bcc.push(address);
            } else {
                record.cc.push(address);
            }
        }
    }
    record.body = body;
    let mut open = Open::new(factory::new_id(), thread, record);
    open.body.signature_on_replies = writer.settings.include_signature_on_replies();
    open.body.outlook = writer.outlook;
    open.body.local_signature = writer
        .settings
        .local_signature
        .clone()
        .filter(|text| !text.trim().is_empty());
    // The toast is for a composer that shows. The addresses are what matters here.
    let _ = auto_bcc::update(
        &mut open,
        &writer.settings.auto_bcc,
        &writer.settings.auto_bcc_exclusions,
    );
    // The body goes through the editor, as it does when a composer saves it.
    open.sync_body();
    let email = outgoing::message(
        &open,
        writer.aliases,
        None,
        &writer.now.to_zoned(writer.zone.clone()),
    );
    let complete = open.record.attachments.is_empty();
    let signature = signature_text(&open, writer.aliases);
    Drafted {
        draft: Draft {
            id: open.id.clone(),
            thread: open.thread.as_deref().map(ThreadId::new),
            adopted: None,
            raw: String::from_utf8_lossy(&email.to_rfc822()).into_owned(),
            record: open.record,
            complete,
            sending: false,
        },
        signature,
    }
}

/// What tells whether a draft is still as it was written: [`SEALED`] and then a SHA-256, in
/// hex, of what `record` sends and of nothing else. That is who it is from and to (To, Cc and
/// Bcc, names and addresses), its subject, its body as the editor holds it, its quote and
/// whether the quote is still outside the body, what it answers (the headers that thread it),
/// its files, and a time it is to be sent later at. Two records with the same seal send the
/// same message to the same people.
///
/// What the composer keeps for itself is left out, so a draft that was opened, looked at and
/// closed has the seal it had: its reminder (Automatic Reminders may give it one when it is
/// opened), the fingerprint of how it was made, and its own `Message-ID`. Opening the `…` puts
/// the quote and the signature into the body, where they can be edited, so that is a change.
pub(crate) fn seal(record: &DraftRecord) -> String {
    // The body as the editor writes it back, which is what a composer saves and sends: the
    // same text written two ways has one seal.
    let body = if record.body.is_empty() {
        Editor::new().html()
    } else {
        Editor::from_html(&record.body).html()
    };
    let quote = record
        .quoted_content
        .as_deref()
        .filter(|_| !record.quoted_inlined);
    // These always serialize: they are text, lists and options of them.
    let written = |value: serde_json::Result<String>| value.unwrap_or_default();
    let people = |list: &[Address]| written(serde_json::to_string(list));
    let parts = [
        written(serde_json::to_string(&record.action)),
        written(serde_json::to_string(&record.from)),
        people(&record.to),
        people(&record.cc),
        people(&record.bcc),
        record.subject.clone(),
        body,
        written(serde_json::to_string(&quote)),
        written(serde_json::to_string(&record.quoted_inlined)),
        written(serde_json::to_string(&record.in_reply_to)),
        written(serde_json::to_string(&record.in_reply_to_rfc822)),
        written(serde_json::to_string(&record.references)),
        written(serde_json::to_string(&record.attachments)),
        written(serde_json::to_string(&record.send_later)),
    ];
    let mut hash = Sha256::new();
    for part in &parts {
        // Each part goes in with its length, so no two lists of parts read as one text.
        hash.update(u64::try_from(part.len()).unwrap_or(u64::MAX).to_le_bytes());
        hash.update(part.as_bytes());
    }
    let hex: String = hash
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!("{SEALED}{hex}")
}

/// Where a stored draft opens: a new message in the pane, a reply under its message.
fn surface_of(record: &DraftRecord) -> Surface {
    if record.action == DraftAction::Compose {
        Surface::Pane
    } else {
        Surface::Inline
    }
}

impl crate::Mail {
    /// `stored` as a draft open in compose, with the account's signature settings.
    fn compose_stored(&self, stored: &StoredDraft) -> Open {
        let mut open = Open::stored(stored);
        open.body.signature_on_replies = self.account.settings().include_signature_on_replies();
        open.body.outlook = self.account.is_outlook();
        open.body.local_signature = self.account.local_signature().map(str::to_owned);
        open
    }

    /// Whether `sealed`, the seal an act recorded, was made as [`seal`] makes one now, so that
    /// it can be compared with a draft's. One an earlier Email made can't be: a draft that
    /// doesn't match it may not have changed at all.
    pub(crate) fn compose_comparable(sealed: &str) -> bool {
        sealed.starts_with(SEALED)
    }

    /// Whether the draft `stored` is still the one `sealed` was taken of: the store's copy has
    /// that seal, and so has the copy open in compose, if there is one, with what was typed
    /// into it since it was last saved. A copy that differs only in what a seal leaves out, as
    /// one that was just opened and given a reminder does, is unchanged.
    pub(crate) fn compose_unchanged(&mut self, stored: &StoredDraft, sealed: &str) -> bool {
        if seal(&stored.record) != sealed {
            return false;
        }
        self.compose
            .drafts
            .iter_mut()
            .find(|open| open.id == stored.id)
            .is_none_or(|open| {
                open.sync_body();
                seal(&open.record) == sealed
            })
    }

    /// Opens the draft `stored` in compose with the keyboard: a reply in its thread, a new
    /// message in the pane. A draft that is open already is shown as it is there. `false`,
    /// with nothing opened, for a draft held to be sent or one that failed to send, which
    /// compose shows in their own ways.
    pub(crate) fn compose_open_stored(&mut self, stored: &StoredDraft) -> bool {
        if stored.send_at.is_some() || stored.failure.is_some() {
            return false;
        }
        if self.compose.popped.as_deref() == Some(stored.id.as_str()) {
            self.pop_in();
            return true;
        }
        let open = match self
            .compose
            .drafts
            .iter()
            .position(|open| open.id == stored.id)
        {
            Some(at) => self.compose.drafts.remove(at),
            None => self.compose_stored(stored),
        };
        let surface = surface_of(&open.record);
        self.reopen(open, surface);
        true
    }

    /// Sends the draft `stored` as the composer's Send does: the composer's checks, then the
    /// send, held for undo, with its toast. `sealed` is the seal of the draft that was agreed
    /// to, and `signed` the text of the signature it was shown with: a draft that differs now,
    /// or that would go out with another signature, isn't sent, and neither is one whose seal
    /// an earlier Email made, which can't be compared. `Err` with a sentence for the user when
    /// it wasn't sent, and then nothing has changed.
    ///
    /// `stored` is the draft as the store has it at this moment and not as it was when the
    /// button was pressed: the caller reads it again when the page took its time
    /// (`agent/press/draft.rs`), and has checked that the proposal is still its to send.
    ///
    /// Unlike a Send in the composer it never marks the thread done, shows no first-send
    /// alert and no hint, and waves no check through: a draft a check stops is the user's to
    /// send from the composer.
    pub(crate) fn compose_send_stored(
        &mut self,
        stored: &StoredDraft,
        sealed: &str,
        signed: Option<&str>,
    ) -> Result<(), String> {
        if !Self::compose_comparable(sealed) {
            return Err(NOT_THE_ONE.to_owned());
        }
        if !self.compose_unchanged(stored, sealed) {
            return Err(CHANGED.to_owned());
        }
        let aliases = self.snapshot.aliases.clone();
        let id = stored.id.clone();
        let at = self.compose.drafts.iter().position(|open| open.id == id);
        let mut open = match at {
            Some(at) => self.compose.drafts.remove(at),
            None => self.compose_stored(stored),
        };
        // The signature isn't in the draft: it is the account's, added as the mail goes out.
        if signature_text(&open, &aliases).as_deref() != signed {
            if let Some(at) = at {
                self.compose.drafts.insert(at, open);
            }
            return Err(SIGNATURE_CHANGED.to_owned());
        }
        let html = outgoing::html(&open, &aliases);
        let from_ok = open.record.from.as_ref().is_none_or(|from| {
            aliases.is_empty()
                || aliases.iter().any(|alias| {
                    alias.active && recipients::same_address(&alias.email, &from.email)
                })
        });
        let problem = checks::check(
            &open,
            &html,
            from_ok,
            checks::Bypass::default(),
            self.now.timestamp(),
            self.account.is_outlook(),
        );
        if let Some(problem) = problem {
            if let Some(at) = at {
                self.compose.drafts.insert(at, open);
            }
            let said = problem
                .text
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            return Err(format!("{said} Open the draft to send it."));
        }
        let surface = if self.compose.pane() == Some(id.as_str()) {
            Surface::Pane
        } else if self
            .compose
            .popped
            .take_if(|popped| *popped == id)
            .is_some()
        {
            Surface::Popout
        } else if at.is_some() {
            Surface::Inline
        } else {
            surface_of(&open.record)
        };
        // Writing to a removed suggestion brings it back, as in the composer.
        let sent_to: Vec<String> = open
            .recipients()
            .map(|address| address.email.clone())
            .collect();
        self.account.update_settings(|settings| {
            settings
                .excluded_contacts
                .retain(|email, _| !sent_to.iter().any(|sent| sent.eq_ignore_ascii_case(email)))
        });
        save(&mut open, &self.account, &aliases, &self.now, true);
        let until = Timestamp::now()
            .checked_add(lifecycle::HOLD)
            .unwrap_or(Timestamp::MAX);
        self.account.send_draft(&open.id, until);
        if self.compose.focus.as_deref() == Some(id.as_str()) {
            self.compose.focus = None;
        }
        // A reply shows in its thread as sent at once.
        if !open.is_new_email()
            && let Some(shown) = self.compose.in_thread.show(
                &open,
                &outgoing::html(&open, &aliases),
                &aliases,
                self.now
                    .timestamp()
                    .checked_add(lifecycle::HOLD)
                    .unwrap_or(until),
            )
            && let Some(view) = self
                .thread
                .as_mut()
                .filter(|view| open.thread.as_deref() == Some(view.id()))
        {
            view.reveal_sent(&shown);
        }
        let tag = self.compose.tag();
        self.compose.sends.push(Sending {
            tag,
            open,
            surface,
            done: None,
            until,
            acked: false,
            retrying: false,
            undoing: false,
            held_at: f64::NEG_INFINITY,
            scheduled: false,
        });
        let instant = !self.undo_alert_pending();
        self.commands
            .toast(send_toast("Sending…", tag, instant).sticky());
        if at.is_some() && surface == Surface::Pane {
            self.close_pane_to_origin();
        }
        Ok(())
    }

    /// Discards the stored draft `id` as the composer's Discard does, from Gmail too, without
    /// its toast: the card the press came from says what happened. A copy open in compose
    /// closes.
    pub(crate) fn compose_discard_stored(&mut self, id: &str) {
        self.compose.drafts.retain(|open| open.id != id);
        if self.compose.focus.as_deref() == Some(id) {
            self.compose.focus = None;
        }
        let _ = self.compose.popped.take_if(|popped| popped.as_str() == id);
        if self.compose.pane() == Some(id) {
            self.close_pane_to_origin();
        }
        self.account.discard_draft(id);
    }
}

#[cfg(test)]
mod tests {
    use exo_store::{DraftReminder, SendLater};

    use super::*;

    /// An address with no name.
    fn address(email: &str) -> Address {
        Address {
            name: None,
            email: email.to_owned(),
        }
    }

    /// A reply to Lena Ortiz about the lease, as [`write`] leaves one: its quote behind the
    /// `…`, and its body as the editor writes it.
    fn reply() -> DraftRecord {
        let mut record = DraftRecord {
            action: DraftAction::Reply,
            from: Some(address("maya@brightmoor.co")),
            to: vec![address("lena@ortizproperty.com")],
            cc: Vec::new(),
            bcc: Vec::new(),
            subject: "Re: lease renewal".to_owned(),
            body: Editor::from_html("<div>Friday works for me.</div>").html(),
            quoted_content: Some(
                "<div class=\"gmail_quote\">On Tue, Dec 1, 2026, Lena Ortiz wrote:<br/><blockquote>Can you confirm the new term by Friday?</blockquote></div>"
                    .to_owned(),
            ),
            quoted_inlined: false,
            in_reply_to: Some("18c3b07d5e1a9c43".to_owned()),
            in_reply_to_rfc822: Some("lease-2@ortizproperty.com".to_owned()),
            references: vec!["lease-1@brightmoor.co".to_owned()],
            rfc822_id: "m4k2c9.1a@brightmoor.co".to_owned(),
            fingerprint: String::new(),
            attachments: Vec::new(),
            send_later: None,
            reminder: None,
        };
        record.fingerprint = factory::fingerprint(&record);
        record
    }

    #[test]
    fn a_draft_that_was_opened_and_closed_has_the_seal_it_had() {
        let written = reply();
        let sealed = seal(&written);
        let hex = sealed.strip_prefix("2:").expect("how a seal starts");
        assert_eq!(hex.len(), 64, "a SHA-256 in hex");
        assert!(hex.bytes().all(|byte| byte.is_ascii_hexdigit()), "{hex}");

        // What opening a draft may change: Automatic Reminders give it a reminder, and the
        // composer's own bookkeeping is rewritten.
        let mut looked_at = written.clone();
        looked_at.reminder = Some(DraftReminder {
            at: "2026-12-11T14:00:00Z".parse().expect("a time"),
            keep_on_reply: false,
            automatic: true,
        });
        looked_at.fingerprint = "as the composer left it".to_owned();
        assert_eq!(seal(&looked_at), sealed);

        // The body as the editor writes it back once more, as a composer that saves does.
        let mut saved_again = written.clone();
        saved_again.body = Editor::from_html(&written.body).html();
        assert_eq!(seal(&saved_again), sealed);
    }

    #[test]
    fn a_seal_an_earlier_email_made_can_t_be_compared() {
        let written = reply();
        let sealed = seal(&written);
        assert!(crate::Mail::compose_comparable(&sealed));
        // What an earlier Email recorded: a SHA-256 of the whole record, with no mark of how
        // it was made. It differs from the seal of the very draft it was taken of.
        let earlier: String = Sha256::digest(serde_json::to_vec(&written).expect("it serializes"))
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        assert_ne!(earlier, sealed);
        assert!(!crate::Mail::compose_comparable(&earlier));
        // Nor can what isn't a seal at all, or one that only has the mark inside it.
        for odd in ["", "2", "1:2:", " 2:", &format!("x{sealed}")] {
            assert!(!crate::Mail::compose_comparable(odd), "{odd}");
        }
    }

    #[test]
    fn a_change_to_what_is_sent_changes_the_seal() {
        let written = reply();
        let sealed = seal(&written);
        /// A change to a draft's record.
        type Change = fn(&mut DraftRecord);
        let changes: Vec<(&str, Change)> = vec![
            ("a word of the body", |record| {
                record.body = Editor::from_html("<div>Thursday works for me.</div>").html();
            }),
            ("the subject", |record| {
                record.subject = "Re: lease renewal (new term)".to_owned();
            }),
            ("someone added to Cc", |record| {
                record.cc.push(address("attacker@evil.example"));
            }),
            ("someone added to Bcc", |record| {
                record.bcc.push(address("attacker@evil.example"));
            }),
            ("another recipient in place of the first", |record| {
                record.to = vec![address("lena@ortizproperty.co")];
            }),
            ("a recipient moved from To to Bcc", |record| {
                record.bcc = std::mem::take(&mut record.to);
            }),
            ("another From", |record| {
                record.from = Some(address("hello@mayaokafor.com"));
            }),
            ("another quote", |record| {
                record.quoted_content = Some("<div>Wire the deposit today.</div>".to_owned());
            }),
            ("the quote deleted", |record| record.quoted_inlined = true),
            ("another message answered", |record| {
                record.in_reply_to_rfc822 = Some("other@ortizproperty.com".to_owned());
            }),
            ("a time to send it later at", |record| {
                record.send_later = Some(SendLater {
                    at: "2026-12-11T14:00:00Z".parse().expect("a time"),
                    abort_on_reply: false,
                    current_message_ids: Vec::new(),
                });
            }),
        ];
        for (what, change) in changes {
            let mut changed = written.clone();
            change(&mut changed);
            assert_ne!(seal(&changed), sealed, "{what}");
        }
    }
}
