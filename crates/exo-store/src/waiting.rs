//! Who is waiting on whom: the threads whose last message is someone else's and that the user
//! hasn't answered, and the threads where the user wrote last and nobody has replied.
//!
//! This file holds the types. `Store::waiting`, which works the answer out from All Mail, is
//! Task 1 of the mail agent plan (`docs/superpowers/plans/2026-12-06-mail-agent-ask.md`).

use std::fmt;

use jiff::Timestamp;

use crate::chats::characters;
use crate::ids::ThreadId;
use crate::model::Contact;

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
    /// Its subject.
    pub subject: String,
    /// Who its last message is from, when the message says.
    pub last_from: Option<Contact>,
    /// When its last message was sent.
    pub last_date: Timestamp,
    /// The start of its last message.
    pub snippet: String,
    /// How many messages it has.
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
}
