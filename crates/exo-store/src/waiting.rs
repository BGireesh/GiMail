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
        'scan: while scanned < SCAN_LIMIT {
            let want = SCAN_PAGE.min(SCAN_LIMIT - scanned);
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
            more = scanned >= SCAN_LIMIT;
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
    use super::*;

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
