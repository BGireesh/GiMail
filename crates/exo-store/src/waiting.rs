//! Who is waiting on whom: the threads whose last message is someone else's and that the user
//! hasn't answered, and the threads where the user wrote last and nobody has replied.
//!
//! [`Store::waiting`] works the answer out from the stored threads as the user sees them, with
//! the changes not yet sent applied. It reads a thread by its last message that isn't a draft:
//! - It waits on them when that message is the user's (what the `SH_NO_REPLY` list means), the
//!   thread isn't in Trash or Spam or muted, and the message has a recipient who isn't the user.
//! - It waits on the user when that message is someone else's with the user in its To or Cc, and
//!   the thread isn't in Trash or Spam or muted. Unless asked, a newsletter or a no-reply
//!   sender's mail doesn't count, and neither does a thread the user marked done.
//!
//! A thread whose last message that isn't a draft is alone in Trash or Spam, with older messages
//! still in the mailbox, waits on nobody: it is read by that message and by no older one, so
//! throwing away the last thing said ends the waiting, whoever said it.
//!
//! It looks through at most [`SCAN_LIMIT`] threads, newest first, and no further back than All
//! Mail is stored, and the page says when either cut the answer short.

use std::cmp::Reverse;
use std::fmt;

use jiff::Timestamp;

use crate::chats::characters;
use crate::db::{self, ListEntry};
use crate::entities::unescape_html;
use crate::error::Result;
use crate::ids::labels::{INBOX, SENT, SH_ALL, SH_NO_REPLY, SH_SNOOZED, SPAM, TRASH, UNREAD};
use crate::ids::{ListId, ThreadId};
use crate::model::Contact;
use crate::store::{Store, read_views};
use crate::view::{Identity, ThreadView, ViewMessage};

/// The most threads one [`Store::waiting`] looks through.
const SCAN_LIMIT: usize = 3000;
/// How many threads it reads at a time.
const SCAN_PAGE: usize = 200;
/// The local parts of the addresses that mail nobody is meant to answer comes from.
const NO_REPLY_SENDERS: [&str; 6] = [
    "noreply",
    "no-reply",
    "donotreply",
    "do-not-reply",
    "notifications",
    "mailer-daemon",
];

/// Which side a thread is waiting on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Waiting {
    /// The last message is someone else's, to the user, and the user hasn't answered.
    OnMe,
    /// The last message is the user's, and nobody has replied.
    OnThem,
}

/// What to look for in [`WaitingPage`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WaitingQuery {
    /// Which side the threads wait on.
    pub who: Waiting,
    /// Threads whose last message is older than this are left out.
    pub since: Timestamp,
    /// The most threads to return.
    pub limit: usize,
    /// Whether newsletters and mail from no-reply senders count as waiting on the user.
    pub include_bulk: bool,
    /// Whether threads the user marked done count as waiting on the user.
    pub include_done: bool,
}

/// A thread that is waiting, by its last message.
#[derive(Clone, PartialEq, Eq)]
pub struct WaitingThread {
    /// The thread's id.
    pub id: ThreadId,
    /// Its subject, as its last message has it (`Re: lease renewal`).
    pub subject: String,
    /// Who its last message is from, when the message says.
    pub last_from: Option<Contact>,
    /// When its last message was sent.
    pub last_date: Timestamp,
    /// The start of its last message.
    pub snippet: String,
    /// How many messages it has, drafts aside.
    pub messages: usize,
    /// Whether any of them is unread.
    pub unread: bool,
}

/// Shows the dates and counts and how long the subject and snippet are, and none of the mail's
/// words or who it is from.
impl fmt::Debug for WaitingThread {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WaitingThread")
            .field("id", &format_args!("{} characters", self.id.as_str().len()))
            .field("subject", &characters(&self.subject))
            .field(
                "last_from",
                &self.last_from.as_ref().map(|from| characters(&from.email)),
            )
            .field("last_date", &self.last_date)
            .field("snippet", &characters(&self.snippet))
            .field("messages", &self.messages)
            .field("unread", &self.unread)
            .finish()
    }
}

/// The threads that are waiting, newest first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WaitingPage {
    /// The threads found, at most the query's limit.
    pub threads: Vec<WaitingThread>,
    /// Whether there may be more: the limit was reached, or the search stopped early.
    pub more: bool,
    /// How far back was looked. It is later than the query's `since` when less mail than that
    /// is stored.
    pub since: Timestamp,
}

impl Store {
    /// The threads waiting on the side `query` names, by their last message that isn't a draft,
    /// newest first, at most `query.limit` of them.
    ///
    /// The page's `since` is how far back it looked: `query.since`, or later when less mail than
    /// that is stored. Its `more` says there may be more: more threads were waiting than the
    /// limit, the search stopped at [`SCAN_LIMIT`] threads, or no mail is stored yet.
    ///
    /// # Errors
    /// On database failures.
    pub async fn waiting(&self, query: WaitingQuery) -> Result<WaitingPage> {
        self.waiting_within(query, SCAN_LIMIT, SCAN_PAGE).await
    }

    /// [`waiting`](Self::waiting), looking through at most `scan_limit` threads, `scan_page` of
    /// them at a time (at least one).
    async fn waiting_within(
        &self,
        query: WaitingQuery,
        scan_limit: usize,
        scan_page: usize,
    ) -> Result<WaitingPage> {
        let mut db = self.inner.db.clone();
        let since = match db::coverage(&mut db, &ListId::All).await? {
            // All of All Mail is stored.
            Some(i64::MIN) => Some(query.since),
            Some(stored) => Timestamp::from_millisecond(stored)
                .ok()
                .map(|stored| stored.max(query.since)),
            None => None,
        };
        // No mail is stored yet, so nothing was looked at.
        let Some(since) = since else {
            return Ok(WaitingPage {
                threads: Vec::new(),
                more: true,
                since: Timestamp::now().max(query.since),
            });
        };
        let floor = since.as_millisecond();
        // A thread's date in All Mail is its last message from someone else, and in Sent it is
        // the user's last, so each side is read in the order of the messages it goes by.
        let list = match query.who {
            Waiting::OnMe => SH_ALL,
            Waiting::OnThem => SENT,
        };
        let me = self.inner.me();
        let fields = ListEntry::fields();
        let mut threads = Vec::new();
        let mut more = false;
        let mut scanned = 0;
        let mut after: Option<(i64, String)> = None;
        'scan: while scanned < scan_limit {
            let want = scan_page.max(1).min(scan_limit - scanned);
            let mut within = fields.list_id().eq(list).and(fields.sort().ge(floor));
            if let Some((sort, thread)) = &after {
                within = within.and(
                    fields
                        .sort()
                        .lt(*sort)
                        .or(fields.sort().eq(*sort).and(fields.thread_id().lt(thread))),
                );
            }
            let entries = ListEntry::filter(within)
                .order_by((fields.sort().desc(), fields.thread_id().desc()))
                .limit(want)
                .exec(&mut db)
                .await?;
            scanned += entries.len();
            let ids: Vec<String> = entries
                .iter()
                .map(|entry| entry.thread_id.clone())
                .collect();
            let views = read_views(&mut db, &ids).await?;
            for entry in &entries {
                let found = views
                    .get(&entry.thread_id)
                    .and_then(|view| waiting_thread(view, &me, &query, floor));
                if let Some(thread) = found {
                    if threads.len() >= query.limit {
                        more = true;
                        break 'scan;
                    }
                    threads.push(thread);
                }
            }
            if entries.len() < want {
                break;
            }
            // The list went on when the search stopped.
            more = scanned >= scan_limit;
            after = entries
                .last()
                .map(|entry| (entry.sort, entry.thread_id.clone()));
        }
        threads.sort_by_key(|thread| Reverse(thread.last_date));
        Ok(WaitingPage {
            threads,
            more,
            since,
        })
    }
}

/// `view` as a waiting thread, when it waits on the side `query` names and its last message
/// that isn't a draft is no older than `floor` (epoch milliseconds).
///
/// The thread is read by that one message. A draft after it changes nothing, since nothing was
/// sent. When it is in Trash or Spam the thread waits on nobody, even with older messages still
/// in the mailbox: no older message is read in its place. Being addressed means being in the
/// message's To or Cc, so mail the user got as a Bcc, or through a list or a group's address,
/// doesn't wait on them.
fn waiting_thread(
    view: &ThreadView,
    me: &Identity,
    query: &WaitingQuery,
    floor: i64,
) -> Option<WaitingThread> {
    let last = view.messages.iter().rev().find(|m| !m.is_draft())?;
    if last.row.internal_date < floor || last.has(SPAM) || last.has(TRASH) {
        return None;
    }
    let lists = view.list_ids(me);
    // A thread wholly in Spam or Trash is in neither.
    if !lists.contains(&SH_ALL) {
        return None;
    }
    let from = last.row.sender.0.as_ref();
    let mine = from.is_some_and(|from| me.is_me(&from.email));
    let waits = match query.who {
        Waiting::OnThem => {
            lists.contains(&SH_NO_REPLY)
                && [&last.row.to, &last.row.cc, &last.row.bcc]
                    .into_iter()
                    .flat_map(|list| list.iter())
                    .any(|to| !me.is_me(&to.email))
        }
        Waiting::OnMe => {
            !mine
                && !view.is_muted(me)
                && last
                    .row
                    .to
                    .iter()
                    .chain(last.row.cc.iter())
                    .any(|to| me.is_me(&to.email))
                && (query.include_bulk || !is_bulk(last))
                && (query.include_done || lists.contains(&INBOX) || lists.contains(&SH_SNOOZED))
        }
    };
    waits.then(|| WaitingThread {
        id: ThreadId::new(view.id.clone()),
        subject: last.row.subject.clone(),
        last_from: from.map(|from| Contact {
            name: from.name.clone(),
            email: from.email.clone(),
            is_me: mine,
        }),
        last_date: Timestamp::from_millisecond(last.row.internal_date)
            .unwrap_or(Timestamp::UNIX_EPOCH),
        snippet: unescape_html(&last.row.snippet),
        messages: view.messages.iter().filter(|m| !m.is_draft()).count(),
        unread: view.has(UNREAD),
    })
}

/// Whether `message` is mail nobody is meant to answer: a mailing list's (it has a `List-Id` or
/// a `List-Unsubscribe`), or from a no-reply sender.
fn is_bulk(message: &ViewMessage) -> bool {
    message.row.list_id.is_some()
        || message.row.list_unsubscribe.is_some()
        || message
            .row
            .sender
            .0
            .as_ref()
            .is_some_and(|from| is_no_reply(&from.email))
}

/// Whether `email`'s local part is one of [`NO_REPLY_SENDERS`], in any case.
fn is_no_reply(email: &str) -> bool {
    let local = email.rsplit_once('@').map_or(email, |(local, _)| local);
    NO_REPLY_SENDERS
        .iter()
        .any(|sender| local.eq_ignore_ascii_case(sender))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;
    use crate::db::{ListCursor, MessageRow};
    use crate::provider::{Fetched, Parsed};
    use crate::store::reindex;
    use crate::truth::save_rows;
    use crate::view::tests::{ME, MUTED, me, message};

    /// A query for the threads waiting on `who`, with nothing left out for being old.
    fn asks(who: Waiting) -> WaitingQuery {
        WaitingQuery {
            who,
            since: Timestamp::UNIX_EPOCH,
            limit: 25,
            include_bulk: false,
            include_done: false,
        }
    }

    /// The same, with newsletters, no-reply senders and threads marked done counted too.
    fn asks_for_all(who: Waiting) -> WaitingQuery {
        WaitingQuery {
            include_bulk: true,
            include_done: true,
            ..asks(who)
        }
    }

    /// The thread of `rows` as it waits for `query`, when it does. The drafts among them that
    /// Exo wrote are `exo_drafts`.
    fn waits(
        rows: Vec<MessageRow>,
        exo_drafts: &[&str],
        query: &WaitingQuery,
    ) -> Option<WaitingThread> {
        let exo_drafts: BTreeSet<String> = exo_drafts.iter().map(|id| (*id).to_owned()).collect();
        let view = ThreadView::new("t".into(), rows, &[], &exo_drafts);
        waiting_thread(&view, &me(), query, 0)
    }

    #[test]
    fn a_draft_after_the_last_message_changes_nothing() {
        // Figma wrote, and the user started a reply and never sent it.
        let unanswered = || {
            vec![
                message("a", 1, "billing@figma.com", &[ME], &["INBOX"]),
                message("d", 2, ME, &["billing@figma.com"], &["DRAFT"]),
            ]
        };
        // Whether Exo wrote the draft or it was written in Gmail.
        for exo_drafts in [&["d"][..], &[][..]] {
            let thread = waits(unanswered(), exo_drafts, &asks(Waiting::OnMe))
                .expect("it still waits on the user");
            assert_eq!(thread.subject, "Subject a", "read by Figma's message");
            assert_eq!(thread.messages, 1, "the draft isn't counted");
            assert_eq!(
                thread.last_from.map(|from| (from.email, from.is_me)),
                Some(("billing@figma.com".to_owned(), false))
            );
            assert_eq!(
                waits(unanswered(), exo_drafts, &asks(Waiting::OnThem)),
                None,
                "a reply that wasn't sent leaves nobody waiting on Figma"
            );
        }

        // The user wrote last, and started a follow-up they never sent.
        let sent = || {
            vec![
                message("a", 1, ME, &["lena@ortizproperty.com"], &["SENT"]),
                message("d", 2, ME, &["lena@ortizproperty.com"], &["DRAFT"]),
            ]
        };
        for exo_drafts in [&["d"][..], &[][..]] {
            let thread =
                waits(sent(), exo_drafts, &asks(Waiting::OnThem)).expect("it still waits on Lena");
            assert_eq!((thread.subject.as_str(), thread.messages), ("Subject a", 1));
            assert_eq!(waits(sent(), exo_drafts, &asks(Waiting::OnMe)), None);
        }
    }

    #[test]
    fn a_thread_whose_last_message_is_in_trash_or_spam_waits_on_nobody() {
        for gone in [TRASH, SPAM] {
            // All of it is there.
            let whole = vec![message("a", 1, "hana@northwindfreight.com", &[ME], &[gone])];
            assert_eq!(
                waits(whole, &[], &asks_for_all(Waiting::OnMe)),
                None,
                "{gone}"
            );
            let sent = vec![message(
                "a",
                1,
                ME,
                &["lena@ortizproperty.com"],
                &["SENT", gone],
            )];
            assert_eq!(
                waits(sent, &[], &asks_for_all(Waiting::OnThem)),
                None,
                "{gone}"
            );

            // Only its last message is: the older one, which is still in the inbox and which
            // the user never answered, isn't read in its place.
            let asked_twice = || {
                vec![
                    message("a", 1, "hana@northwindfreight.com", &[ME], &["INBOX"]),
                    message("b", 2, "hana@northwindfreight.com", &[ME], &[gone]),
                ]
            };
            for who in [Waiting::OnMe, Waiting::OnThem] {
                assert_eq!(
                    waits(asked_twice(), &[], &asks_for_all(who)),
                    None,
                    "{gone} {who:?}"
                );
            }
            // Nor is the user's own message read in place of the reply to it they threw away.
            let answered = || {
                vec![
                    message("a", 1, ME, &["lena@ortizproperty.com"], &["SENT"]),
                    message("b", 2, "lena@ortizproperty.com", &[ME], &[gone]),
                ]
            };
            for who in [Waiting::OnMe, Waiting::OnThem] {
                assert_eq!(
                    waits(answered(), &[], &asks_for_all(who)),
                    None,
                    "{gone} {who:?}"
                );
            }
        }
        // The same thread with nothing thrown away waits on the user.
        let kept = vec![
            message("a", 1, "hana@northwindfreight.com", &[ME], &["INBOX"]),
            message("b", 2, "hana@northwindfreight.com", &[ME], &["INBOX"]),
        ];
        assert_eq!(
            waits(kept, &[], &asks(Waiting::OnMe)).map(|thread| thread.subject),
            Some("Subject b".to_owned())
        );
    }

    #[test]
    fn a_muted_thread_waits_on_nobody() {
        let received = |labels: &[&str]| vec![message("a", 1, "ann@brightmoor.co", &[ME], labels)];
        assert!(waits(received(&["INBOX"]), &[], &asks(Waiting::OnMe)).is_some());
        // Muting takes it out of the inbox, so it is asked for with the done threads too.
        assert_eq!(
            waits(
                received(&["INBOX", MUTED]),
                &[],
                &asks_for_all(Waiting::OnMe)
            ),
            None
        );

        let sent = |labels: &[&str]| vec![message("a", 1, ME, &["ann@brightmoor.co"], labels)];
        assert!(waits(sent(&["SENT"]), &[], &asks(Waiting::OnThem)).is_some());
        assert_eq!(
            waits(sent(&["SENT", MUTED]), &[], &asks_for_all(Waiting::OnThem)),
            None
        );
    }

    #[test]
    fn mail_waits_on_me_only_when_i_am_in_its_to_or_cc() {
        // The facilities list's address, which reaches the user without naming them.
        let to_the_list = || {
            message(
                "a",
                1,
                "hana@northwindfreight.com",
                &["facilities@brightmoor.co"],
                &["INBOX"],
            )
        };
        let me_alone = || message("unused", 0, ME, &[ME], &[]).to;
        let query = asks_for_all(Waiting::OnMe);
        assert_eq!(
            waits(vec![to_the_list()], &[], &query),
            None,
            "not addressed"
        );

        let mut hidden = to_the_list();
        hidden.bcc = me_alone();
        assert_eq!(waits(vec![hidden], &[], &query), None, "a Bcc");

        let mut copied = to_the_list();
        copied.cc = me_alone();
        assert!(waits(vec![copied], &[], &query).is_some(), "a Cc");

        let mut direct = to_the_list();
        direct.to = me_alone();
        assert!(waits(vec![direct], &[], &query).is_some(), "a To");
    }

    #[test]
    fn mail_i_sent_waits_on_them_only_when_it_went_to_someone_else() {
        let query = asks_for_all(Waiting::OnThem);
        let to_myself = || message("a", 1, ME, &[ME], &["SENT", "INBOX"]);
        assert_eq!(
            waits(vec![to_myself()], &[], &query),
            None,
            "a note to self"
        );

        // Anyone else will do, wherever they are named.
        let mut hidden = to_myself();
        hidden.bcc = message("unused", 0, ME, &["lena@ortizproperty.com"], &[]).to;
        assert!(waits(vec![hidden], &[], &query).is_some(), "a Bcc");
    }

    #[test]
    fn a_last_message_older_than_the_floor_is_left_out() {
        let view = ThreadView::new(
            "t".into(),
            vec![message("a", 1_000, "billing@figma.com", &[ME], &["INBOX"])],
            &[],
            &BTreeSet::new(),
        );
        let query = asks(Waiting::OnMe);
        assert!(waiting_thread(&view, &me(), &query, 1_000).is_some());
        assert_eq!(waiting_thread(&view, &me(), &query, 1_001), None);
    }

    #[tokio::test]
    async fn the_search_stops_at_its_cap_and_says_there_may_be_more() {
        let dir =
            std::env::temp_dir().join(format!("exo-store-waiting-scan-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = Store::open(
            &dir,
            ME,
            crate::Remote::gmail(
                gmail::Endpoints::google(),
                gmail::StaticToken("unused".into()),
            ),
        )
        .await
        .expect("opens");
        *store
            .inner
            .identity
            .write()
            .expect("identity lock is never poisoned") = me();
        let router = store.inner.router();
        let noon: Timestamp = "2026-12-01T12:00:00Z".parse().expect("a time");
        // Five threads nobody answered, oldest first. Figma's and Datadog's came the same minute.
        let mail = [
            ("t1", 1, "lena@ortizproperty.com", "Re: lease renewal"),
            ("t2", 2, "billing@figma.com", "Your plan renews Dec 14"),
            ("t3", 2, "renewals@datadoghq.com", "Renewal quote attached"),
            (
                "t4",
                4,
                "hana@northwindfreight.com",
                "Dock schedule for January",
            ),
            ("t5", 5, "priya@brightmoor.co", "Budget review on Thursday"),
        ];
        let mut db = store.inner.db.clone();
        let mut write = store.inner.begin(&mut db).await.expect("tx");
        for (thread, minutes, from, subject) in mail {
            let date = noon.as_millisecond() + minutes * 60_000;
            let mut row = message(&format!("m-{thread}"), date, from, &[ME], &["INBOX"]);
            row.thread_id = thread.to_owned();
            row.subject = subject.to_owned();
            let fetched = Fetched {
                id: thread.to_owned(),
                version: 1,
                messages: vec![Parsed {
                    message: row,
                    attachments: Vec::new(),
                    body: None,
                }],
            };
            save_rows(write.exec(), fetched).await.expect("saves");
            reindex(write.exec(), thread, &router).await.expect("lists");
        }
        // All of All Mail is stored.
        ListCursor::upsert_by_id(SH_ALL)
            .page_token(None::<String>)
            .min_sort(None::<i64>)
            .complete(true)
            .seen(5)
            .before(None::<i64>)
            .exec(write.exec())
            .await
            .expect("writes");
        write.commit().await.expect("commits");

        let query = WaitingQuery {
            since: noon,
            ..asks(Waiting::OnMe)
        };
        let subjects = |page: &WaitingPage| -> Vec<String> {
            page.threads
                .iter()
                .map(|thread| thread.subject.clone())
                .collect()
        };
        let newest_first = [
            "Budget review on Thursday",
            "Dock schedule for January",
            "Renewal quote attached",
            "Your plan renews Dec 14",
            "Re: lease renewal",
        ];

        // Three at a time, so the two of the same minute are either side of a page's end, and
        // neither is lost or read twice.
        let page = store.waiting_within(query, 3000, 3).await.expect("looks");
        assert_eq!(subjects(&page), newest_first);
        assert!(!page.more, "it looked at every thread");
        assert_eq!(page.since, noon);

        // A cap of four stops before the oldest thread, and the page says so.
        let page = store.waiting_within(query, 4, 3).await.expect("looks");
        assert_eq!(subjects(&page), newest_first[..4]);
        assert!(page.more, "the search stopped with mail still to look at");
        let page = store.waiting_within(query, 1, 3).await.expect("looks");
        assert_eq!(subjects(&page), newest_first[..1]);
        assert!(page.more);

        // The cap the app asks with is far above five.
        let page = store.waiting(query).await.expect("looks");
        assert_eq!(subjects(&page), newest_first);
        assert!(!page.more);

        drop(store);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn debug_of_a_waiting_thread_shows_none_of_its_words() {
        let date: Timestamp = "2026-12-01T16:05:00Z".parse().expect("a time");
        let page = WaitingPage {
            threads: vec![WaitingThread {
                id: ThreadId::new("18c2a91f0b3d77e4"),
                subject: "Re: lease renewal".to_owned(),
                last_from: Some(Contact {
                    name: Some("Lena Ortiz".to_owned()),
                    email: "lena@ortizproperty.com".to_owned(),
                    is_me: false,
                }),
                last_date: date,
                snippet: "Can you confirm the new term by Friday?".to_owned(),
                messages: 2,
                unread: true,
            }],
            more: false,
            since: date,
        };
        let shown = format!("{page:?}");
        for word in ["lease", "Lena", "ortiz", "Friday", "18c2a91f0b3d77e4"] {
            assert!(!shown.contains(word), "{word} in {shown}");
        }
        assert!(
            shown.contains("17 characters"),
            "the subject's length: {shown}"
        );
    }

    #[test]
    fn no_reply_senders_are_known_by_their_local_part() {
        for email in [
            "noreply@github.com",
            "No-Reply@accounts.google.com",
            "donotreply@usps.com",
            "do-not-reply@stripe.com",
            "notifications@linear.app",
            "MAILER-DAEMON@googlemail.com",
        ] {
            assert!(is_no_reply(email), "{email}");
        }
        // A word of theirs inside a longer name, or in the domain, isn't one.
        for email in [
            "billing@figma.com",
            "lena@ortizproperty.com",
            "noreply-renewals@datadoghq.com",
            "lena@noreply.ortizproperty.com",
            "notifications.team@brightmoor.co",
        ] {
            assert!(!is_no_reply(email), "{email}");
        }
    }
}
