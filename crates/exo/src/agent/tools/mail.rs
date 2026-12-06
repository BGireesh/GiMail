//! The mail tools: `search_mail`, `read_thread`, `list_labels`, `waiting_on_me` and
//! `waiting_on_them`.
//!
//! Each reads the account's stored mail and returns small JSON with a ready `cite` for every
//! thread. A thread is named by whoever wrote to the user last in it, as its card is. A body is
//! text without its quoted reply and signature, cut to the cap with a flag that says so.
//!
//! A search is run as it was written or not at all. [`checked`] reads the query the way the
//! store's parser does and refuses, with a sentence that names the term and says what to use,
//! whatever the store's search would read as something else or answer with nothing: an
//! operator it doesn't have, a value an operator doesn't take, a date it can't read.
//! [`OPERATORS`] is the table of what is let through.
//!
//! Two of them reach the mail server, and only to read: `search_mail` with `whole_mailbox`
//! asks it for one page of matches, and `read_thread` fetches the bodies of a thread that was
//! stored for its rows alone, as opening the thread does. Offline, each says what it couldn't
//! get.

use std::collections::{HashMap, HashSet};

use exo_ai::agent::ToolSpec;
use exo_store::{
    Attachments, Contact, Label, LabelKind, MessageDetail, Search, TextSource, ThreadId,
    ThreadSummary, Waiting, WaitingQuery, WaitingThread, label_slug, labels,
};
use jiff::SignedDuration;
use jiff::civil::Date;
use jiff::tz::TimeZone;
use serde_json::{Value, json};

use super::{
    Args, Found, MAX_BODY, MAX_RESULT, Outcome, STORE_FAILED, Stored, Toolbox, clean, count,
    count_of, cut, fit_list, one_line, rfc3339, schema, store_failed, wrapped, written,
    written_char, written_text,
};

/// What `read_thread` says of a thread the store doesn't have.
const NOT_STORED: &str = "No thread with that id is stored. Search for it first.";
/// The note on a search that was to ask the mail server and couldn't.
const SERVER_UNREACHED: &str = "The mail server couldn't be reached, so this is stored mail only.";
/// The note on a thread some of whose messages have no stored text.
const BODIES_UNREACHED: &str = "Some messages' text isn't stored on this Mac and the mail server couldn't be reached, so their body is null.";
/// What a search that couldn't be run is answered with.
const SEARCH_FAILED: &str = "That search couldn't be run. Try plainer words.";
/// What a search with nothing in it to look for is answered with.
const NOTHING_TO_SEARCH: &str = "There is nothing to search for in that query.";
/// What a search for alternatives in stored mail alone is answered with.
const NO_ALTERNATIVES: &str = "Stored mail can't be searched with OR or { }; search for each alternative on its own, or set whole_mailbox to true.";
/// What a search for alternatives is answered with when the mail server couldn't be asked.
const NO_ALTERNATIVES_UNREACHED: &str = "The mail server couldn't be reached, and stored mail can't be searched with OR or { }; search for each alternative on its own.";
/// What a search that excludes a whole group is answered with.
const NO_EXCLUDED_GROUP: &str = "A - or NOT before a group in brackets isn't read here; put it before each term to exclude instead.";
/// What a search whose OR or AND has nothing after it is answered with.
const NOTHING_AFTER_OR: &str =
    "OR and AND need a term after them; put the word in double quotes to search for it as a word.";
/// How long a search's excerpt is, in words.
const EXCERPT_WORDS: i64 = 26;
/// The most characters of a thread's snippet, its ellipsis included.
const SNIPPET: usize = 200;
/// The longest id a thread can have.
const LONGEST_ID: usize = 200;
/// The most characters of a person's name in a result.
const LONGEST_NAME: usize = 100;
/// The most characters of an address in a result. No address a server takes is longer.
const LONGEST_ADDRESS: usize = 254;
/// The most characters of a term a refusal quotes back.
const QUOTED_TERM: usize = 40;
/// The most people of one kind (`to`, `cc`, who is waited on), and the most attachments, one
/// message is given with. The rest are counted.
const MOST_LISTED: usize = 25;
/// The most labels one thread is given with.
const MOST_LABELS: usize = 50;

/// What a search operator may be given.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Takes {
    /// Any words: a name, an address, a word of a subject, of a file's name or of a note.
    Words,
    /// One of these words and nothing else.
    OneOf(&'static [&'static str]),
    /// A folder every mailbox has ([`FOLDERS`]) or one of the account's labels, by name or id.
    Label,
    /// One of the account's categories.
    Category,
    /// A date as `YYYY/MM/DD`.
    Date,
}

/// The operators `search_mail` lets through, and what each takes.
///
/// It mirrors what the store's parser reads (`parse_leaf`, crates/exo-store/src/query/parse.rs
/// lines 154 to 388) and is narrower on purpose: an operator is here only when stored mail
/// answers it rightly, so that "nothing found" means nothing matched. What the parser reads and
/// this leaves out is refused like any other unknown operator: `hasattachment:`, `isflagged:`,
/// `isread:`, `attachment:`, `list:`, `rfc822msgid:`, `replyto:`, `deliveredto:`, `l:`,
/// `note:`, `autolabel:` (which the local search ignores, fts.rs line 322), `kind:`, and
/// `older:` and `newer:` (which take a date, not an age). Of the values: `has:` is read for
/// `attachment`, `notes` and `star` alone (parse.rs lines 157 to 161) and anything else is
/// read as plain words; `is:` with anything but `read`, `flagged` and `shared` is a label's
/// name (parse.rs lines 316 to 350), which nobody has for `unanswered`. The tests run every
/// entry through the store's parser and its search, so an entry the parser stops reading fails
/// there.
pub(super) const OPERATORS: &[(&str, Takes)] = &[
    ("from", Takes::Words),
    ("to", Takes::Words),
    ("cc", Takes::Words),
    ("bcc", Takes::Words),
    ("subject", Takes::Words),
    ("filename", Takes::Words),
    ("notes", Takes::Words),
    ("has", Takes::OneOf(&["attachment", "notes"])),
    ("is", Takes::OneOf(&["unread", "read", "starred"])),
    ("in", Takes::Label),
    ("label", Takes::Label),
    ("category", Takes::Category),
    ("after", Takes::Date),
    ("before", Takes::Date),
];

/// The folders every mailbox has, as `in:` and `label:` name them. The store's label index has
/// each under this name (`BUILTIN_LABELS`, crates/exo-store/src/query/mod.rs lines 137 to 155).
pub(super) const FOLDERS: &[&str] = &["inbox", "sent", "draft", "drafts", "trash", "spam"];

/// What `in:` and `label:` can't be asked for, though the store's label index answers to each:
/// Email's own lists (Important, Done, Reminders and the rest), which aren't the mailbox's
/// labels and which this table doesn't vouch for, and `all` and `anywhere`, which a search
/// with an address in it then finds nothing for. The index gives these names to its own lists
/// even when the account has a label called the same (crates/exo-store/src/query/mod.rs lines
/// 137 to 198, fts.rs lines 136 to 170).
const NOT_FOLDERS: &[&str] = &[
    "important",
    "other",
    "all",
    "anywhere",
    "all-mail",
    "archived",
    "done",
    "scheduled",
    "snoozed",
    "reminders",
    "muted",
    "snippets",
    "knowledge-base",
    "signatures",
];

/// What `is:` is asked for that the search has no answer to. The waiting tools do.
const WAITING_STATES: &[&str] = &["unanswered", "unreplied", "answered", "replied"];

/// The operators of other mail searches that ask by age. The search here takes a date.
const BY_AGE: &[&str] = &["older_than", "newer_than", "older", "newer"];

/// The mail tools, as a run lists them.
pub(super) fn specs() -> Vec<ToolSpec> {
    vec![
        ToolSpec {
            name: "search_mail",
            description: "Searches this account's mail and returns the matching threads, newest first, each with a `cite` to copy when naming it. \
The query is plain words, all of which must match. It may also use: \"a phrase\" in double quotes; from:, to:, cc:, bcc: with a name or an address (from:me is the user); subject:; filename:; has:attachment; has:notes; notes:word; is:unread, is:read, is:starred; in: or label: with inbox, sent, drafts, trash, spam or a label's name as list_labels gives it (in double quotes when it has a space); category: with one of the mailbox's categories; after:YYYY/MM/DD and before:YYYY/MM/DD; a - or NOT before a term to exclude it. \
An operator and its value are written together, with nothing between them: from:lena, subject:\"lease renewal\". A date is a day in the account's time zone, always as YYYY/MM/DD: after: finds mail from the start of that day on, before: mail from before it. There are no relative dates (no older_than:, newer_than: or after:7d): work the date out and give it. \
These are all the operators. A query with any other word: before a colon, or a value an operator doesn't take, isn't run: the call is refused with a sentence that names the term and says what to use. To search for such text as words, put it in double quotes. \
OR, AND and NOT are operators however they are written. OR between terms and { } work only with whole_mailbox set to true: stored mail can't be searched for alternatives, so search for each on its own. A - or NOT goes before a single term, not before a group in brackets. \
There is no is:unanswered or is:replied: use waiting_on_me or waiting_on_them for those. \
Mail in Trash and Spam is found only when the query names in:trash or in:spam. \
Only about the last three months of mail are stored on this Mac, and `searched` in the result says how far back that goes. Set whole_mailbox to true to ask the mail server as well, which reaches older mail by keyword. \
`more` says there are matches past the limit."
                .to_owned(),
            schema: schema(
                json!({
                    "query": { "type": "string", "description": "What to search for, in the syntax above." },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 50, "description": "The most threads to return. 20 when left out." },
                    "whole_mailbox": { "type": "boolean", "description": "Also ask the mail server, to reach mail older than what is stored. False when left out." },
                }),
                &["query"],
            ),
        },
        ToolSpec {
            name: "read_thread",
            description: "Reads one thread by the `id` a search or a waiting list gave: every message with who it is from and to, its date, its attachments' names, and its body as text without the quoted reply and the signature. \
A long body is cut and marked `body_truncated`. In a very long thread the oldest messages come without their body (`body` is null) or not at all, and `messages_omitted` counts them. \
A message gives at most 25 of its `to`, 25 of its `cc` and 25 of its attachments: `to_omitted`, `cc_omitted` and `attachments_omitted` count the rest when there are more."
                .to_owned(),
            schema: schema(
                json!({
                    "thread_id": { "type": "string", "description": "The thread's `id`, exactly as a tool gave it." },
                }),
                &["thread_id"],
            ),
        },
        ToolSpec {
            name: "list_labels",
            description: "Lists the account's labels (folders), the system's first and then the user's own by name, each with its name, its id and whether it is a system label or the user's own. A name can be used with label: in search_mail. `more` says there are labels past the limit."
                .to_owned(),
            schema: schema(
                json!({
                    "limit": { "type": "integer", "minimum": 1, "maximum": 200, "description": "The most labels to return. 100 when left out." },
                }),
                &[],
            ),
        },
        ToolSpec {
            name: "waiting_on_me",
            description: "Lists the threads waiting on the user: the last message is someone else's, written to the user, and the user hasn't answered. Newest first, each with `last_from` and `days_waiting`. \
Newsletters, mail from no-reply senders and threads the user marked done are left out unless asked for. `covers` says how far back was looked, and `more` that there may be more."
                .to_owned(),
            schema: schema(
                json!({
                    "days": { "type": "integer", "minimum": 1, "maximum": 100, "description": "How many days back to look. 30 when left out." },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 50, "description": "The most threads to return. 25 when left out." },
                    "include_bulk": { "type": "boolean", "description": "Count newsletters and mail from no-reply senders too. False when left out." },
                    "include_done": { "type": "boolean", "description": "Count threads the user marked done too. False when left out." },
                }),
                &[],
            ),
        },
        ToolSpec {
            name: "waiting_on_them",
            description: "Lists the threads the user is waiting on: the user wrote the last message and nobody has replied. Newest first, each with `waiting_on` (who it was written to, at most 25 of them, with `waiting_on_omitted` counting the rest) and `days_waiting`. `covers` says how far back was looked, and `more` that there may be more."
                .to_owned(),
            schema: schema(
                json!({
                    "days": { "type": "integer", "minimum": 1, "maximum": 100, "description": "How many days back to look. 30 when left out." },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 50, "description": "The most threads to return. 25 when left out." },
                }),
                &[],
            ),
        },
    ]
}

/// One piece of a query, cut as the store's lexer cuts it (`TOKEN`,
/// crates/exo-store/src/query/parse.rs lines 19 to 23).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Piece<'a> {
    /// One of `- ( ) { } !`.
    Mark(char),
    /// A phrase in double quotes, its quotes with it. The last one may be missing.
    Phrase(&'a str),
    /// A lower-case `field:`.
    Field(&'a str),
    /// Anything else, up to white space, a comma, a semicolon, a quote or a bracket.
    Word(&'a str),
}

/// Shows which kind of piece it is and how long, and none of the query's words.
impl std::fmt::Debug for Piece<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (kind, said) = match self {
            Self::Mark(_) => return f.write_str("Mark"),
            Self::Phrase(said) => ("Phrase", said),
            Self::Field(said) => ("Field", said),
            Self::Word(said) => ("Word", said),
        };
        write!(f, "{kind}({} characters)", said.chars().count())
    }
}

/// The pieces of `query`, each with where it starts. White space, commas and semicolons are
/// between pieces, as the store's lexer has them.
fn pieces(query: &str) -> Vec<(Piece<'_>, usize)> {
    let mut found = Vec::new();
    let mut at = 0;
    while let Some(first) = query[at..].chars().next() {
        let rest = &query[at..];
        if matches!(first, '-' | '(' | ')' | '{' | '}' | '!') {
            found.push((Piece::Mark(first), at));
            at += first.len_utf8();
        } else if first == '"' {
            let length = rest[1..].find('"').map_or(rest.len(), |close| close + 2);
            found.push((Piece::Phrase(&rest[..length]), at));
            at += length;
        } else if first.is_whitespace() || matches!(first, ',' | ';') {
            at += first.len_utf8();
        } else {
            let field = rest
                .bytes()
                .take_while(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
                .count();
            if field > 0 && rest.as_bytes().get(field) == Some(&b':') {
                found.push((Piece::Field(&rest[..=field]), at));
                at += field + 1;
            } else {
                let length = rest
                    .find(|character: char| {
                        character.is_whitespace()
                            || matches!(character, ',' | ';' | '"' | '(' | ')' | '{' | '}')
                    })
                    .unwrap_or(rest.len());
                found.push((Piece::Word(&rest[..length]), at));
                at += length;
            }
        }
    }
    found
}

/// A query [`checked`] let through.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct Query {
    /// The query to run: as it was written, but for its dates, which are given as the moment
    /// their day starts in the account's zone.
    pub(super) text: String,
    /// Whether it asks for alternatives, with `OR` or `{ }`.
    pub(super) alternatives: bool,
    /// Whether it excludes a whole group in brackets.
    pub(super) excludes_group: bool,
}

/// Shows how long the query is and what kind it is, and none of its words: the model wrote it
/// after reading mail, and it names whom and what the user asked about.
impl std::fmt::Debug for Query {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Query")
            .field(
                "text",
                &format_args!("{} characters", self.text.chars().count()),
            )
            .field("alternatives", &self.alternatives)
            .field("excludes_group", &self.excludes_group)
            .finish()
    }
}

/// What a query is checked against.
struct Checking<'a> {
    /// Today in the account's zone, which a refusal about a date gives.
    today: Date,
    /// The account's zone, which a date is a day in.
    zone: &'a TimeZone,
    /// The account's labels, each by the slug of its name and of its id
    /// ([`exo_store::label_slug`]), as the store's label index has them.
    labels: &'a HashSet<String>,
}

impl Checking<'_> {
    /// Today as a query writes a date.
    fn today(&self) -> String {
        self.today.strftime("%Y/%m/%d").to_string()
    }

    /// Checks one term of a query, `term`, as the store's parser reads it (`parse_leaf`): the
    /// operator before its first colon, when it has one, and the value after. Returns the
    /// value to run in place of the one written, for a date, and else nothing. A term the
    /// search would read as something else, or could only answer with nothing, is refused with
    /// the sentence to answer with.
    fn term(&self, term: &str) -> Result<Option<String>, String> {
        let Some((field, value)) = term.split_once(':') else {
            return Ok(None);
        };
        // A time of day, or text with anything but letters, digits and underscores before its
        // colon (a quoted phrase among them), is no operator to the parser or to anyone.
        let named = !field.is_empty()
            && field
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
            && !field.bytes().all(|byte| byte.is_ascii_digit());
        if !named {
            return Ok(None);
        }
        let name = field.to_ascii_lowercase();
        let quoted = one_line(term, QUOTED_TERM);
        let Some((_, takes)) = OPERATORS.iter().find(|(operator, _)| *operator == name) else {
            // A link.
            if value.starts_with("//") {
                return Ok(None);
            }
            return Err(if BY_AGE.contains(&name.as_str()) {
                format!(
                    "\"{quoted}\" isn't a search operator here; use after: or before: with a date as YYYY/MM/DD (today is {}).",
                    self.today()
                )
            } else {
                format!(
                    "\"{quoted}\" isn't a search operator here; use the operators search_mail's description lists, or put it in double quotes to search for it as words."
                )
            });
        };
        let plain = value.replace('"', "");
        if plain.trim().is_empty() {
            return Err(nothing_after(&format!("{field}:")));
        }
        let lower = value.to_ascii_lowercase();
        match takes {
            Takes::Words => Ok(None),
            Takes::OneOf(_) if name == "is" && WAITING_STATES.contains(&lower.as_str()) => {
                Err(format!(
                    "\"{quoted}\" isn't a search operator here; use waiting_on_me or waiting_on_them for answered and unanswered mail."
                ))
            }
            Takes::OneOf(values) if values.contains(&lower.as_str()) => Ok(None),
            Takes::OneOf(values) => Err(format!(
                "\"{quoted}\" isn't a search operator here; {name}: takes {} and nothing else.",
                either(values)
            )),
            Takes::Label => {
                let slug = label_slug(&plain);
                let known = !NOT_FOLDERS.contains(&slug.as_str())
                    && !slug.starts_with("sh_")
                    && (FOLDERS.contains(&slug.as_str()) || self.labels.contains(&slug));
                if known {
                    Ok(None)
                } else {
                    Err(format!(
                        "\"{quoted}\" names nothing search_mail can look in; in: and label: take inbox, sent, drafts, trash, spam or a label's name from list_labels."
                    ))
                }
            }
            Takes::Category => {
                if self
                    .labels
                    .contains(&format!("category_{}", label_slug(&plain)))
                {
                    Ok(None)
                } else {
                    Err(format!(
                        "\"{quoted}\" names no category of this mailbox; use label: with a name from list_labels instead."
                    ))
                }
            }
            Takes::Date => match day_start(value, self.zone) {
                Some(second) => Ok(Some(second.to_string())),
                None => Err(format!(
                    "\"{quoted}\" isn't a date search_mail reads; give the date as YYYY/MM/DD (today is {}).",
                    self.today()
                )),
            },
        }
    }
}

/// `values` as a sentence lists them: `attachment or notes`, `unread, read or starred`.
fn either(values: &[&str]) -> String {
    match values {
        [] => String::new(),
        [only] => (*only).to_owned(),
        [first @ .., last] => format!("{} or {last}", first.join(", ")),
    }
}

/// What a query is answered with when `field` (`from:`) has nothing to look for right after it.
fn nothing_after(field: &str) -> String {
    format!(
        "\"{}\" has nothing to look for directly after it; write the value right after the colon, or put it in double quotes to search for it as words.",
        one_line(field, QUOTED_TERM)
    )
}

/// The second the day `value` names starts at in `zone`, when `value` is a date as
/// `YYYY/MM/DD` (or with dashes, which is read as the same day). The search is given that
/// second in place of the date.
///
/// The store's parser reads a date with slashes as midnight in the Mac's zone and one with
/// dashes as midnight UTC, and a run of nine or ten digits as seconds
/// (`parse_date`, crates/exo-store/src/query/parse.rs lines 661 to 699). Seconds mean one moment
/// whatever the form and whatever zone the Mac is in, so that is how every date is passed on.
/// Anything the parser couldn't read finds nothing there (fts.rs lines 315 to 318), so it isn't
/// a date here: an age (`7d`), a word (`yesterday`), a date too early to be nine digits of
/// seconds.
fn day_start(value: &str, zone: &TimeZone) -> Option<i64> {
    let separator = if value.contains('/') { '/' } else { '-' };
    let parts: Vec<&str> = value.split(separator).collect();
    let [year, month, day] = parts[..] else {
        return None;
    };
    let digits = |part: &str, most: usize| {
        (1..=most).contains(&part.len()) && part.bytes().all(|byte| byte.is_ascii_digit())
    };
    if year.len() != 4 || !digits(year, 4) || !digits(month, 2) || !digits(day, 2) {
        return None;
    }
    let date = Date::new(year.parse().ok()?, month.parse().ok()?, day.parse().ok()?).ok()?;
    let second = date.to_zoned(zone.clone()).ok()?.timestamp().as_second();
    // Fewer than nine digits and the parser wouldn't take it for seconds.
    (second >= 100_000_000).then_some(second)
}

/// Checks `query` before it is run, reading it as the store's parser does (`parse_more` and
/// `parse_leaf`, crates/exo-store/src/query/parse.rs): each term against [`OPERATORS`], with
/// `today` and `zone` for its dates and `labels` (the slugs of the account's labels' names and
/// ids) for the labels it names.
///
/// Nothing is taken out of a query and nothing in it is read as something else: a term the
/// search doesn't have is refused, with the sentence to answer the call with. What is inside
/// double quotes is a phrase and is let through as it is. The one thing changed is a date,
/// which goes on as the second its day starts at in `zone` ([`day_start`]).
///
/// Where the parser's own reading is hard to follow, the query is refused rather than guessed
/// at: an operator must have its value directly after it, and an `OR` or `AND` a term after it.
pub(super) fn checked(
    query: &str,
    today: Date,
    zone: &TimeZone,
    labels: &HashSet<String>,
) -> Result<Query, String> {
    let checking = Checking {
        today,
        zone,
        labels,
    };
    let mut text = String::with_capacity(query.len());
    // How much of the query is in `text` so far.
    let mut copied = 0;
    let mut alternatives = false;
    let mut excludes_group = false;
    // Whether the next term or group is excluded.
    let mut negated = false;
    // The operator waiting for its value. The parser runs together what ends with a colon
    // until a value comes, so `10:30:15` is one term and no operator.
    let mut waiting: Option<String> = None;
    // The operator each open group gives its terms: `from:(lena priya)`.
    let mut groups: Vec<Option<String>> = Vec::new();
    // Whether an `OR` or `AND` is waiting for its term.
    let mut joining = false;
    for (piece, at) in pieces(query) {
        let said = match piece {
            Piece::Mark('-' | '!') => {
                if let Some(field) = &waiting {
                    return Err(nothing_after(field));
                }
                negated = !negated;
                continue;
            }
            Piece::Mark(open @ ('(' | '{')) => {
                excludes_group |= negated;
                alternatives |= open == '{';
                let given = waiting.take().or_else(|| groups.last().cloned().flatten());
                groups.push(given);
                negated = false;
                joining = false;
                continue;
            }
            Piece::Mark(_) => {
                if let Some(field) = &waiting {
                    return Err(nothing_after(field));
                }
                if joining {
                    return Err(NOTHING_AFTER_OR.to_owned());
                }
                // A bracket that closes nothing is passed over, as the parser passes over it.
                if groups.pop().is_some() {
                    negated = false;
                }
                continue;
            }
            Piece::Phrase(said) | Piece::Field(said) | Piece::Word(said) => said,
        };
        let word = matches!(piece, Piece::Word(_));
        if word && said.eq_ignore_ascii_case("not") {
            if let Some(field) = &waiting {
                return Err(nothing_after(field));
            }
            negated = !negated;
            continue;
        }
        // Whatever ends with a colon is an operator to the parser, waiting for its value.
        if said.ends_with(':') {
            waiting.get_or_insert_default().push_str(said);
            joining = false;
            continue;
        }
        if word && (said.eq_ignore_ascii_case("or") || said.eq_ignore_ascii_case("and")) {
            if let Some(field) = &waiting {
                return Err(nothing_after(field));
            }
            if joining {
                return Err(NOTHING_AFTER_OR.to_owned());
            }
            alternatives |= said.eq_ignore_ascii_case("or");
            joining = true;
            continue;
        }
        // A term: its own operator, or else the one its group was given.
        let field = waiting
            .take()
            .or_else(|| groups.last().cloned().flatten())
            .unwrap_or_default();
        if let Some(value) = checking.term(&format!("{field}{said}"))? {
            // The value is the end of this piece: all of it after an operator of its own or
            // its group's, or what follows the colon in one word (`After:2026/12/01`).
            let from = if field.is_empty() {
                said.find(':').map_or(0, |colon| colon + 1)
            } else {
                0
            };
            text.push_str(&query[copied..at + from]);
            text.push_str(&value);
            copied = at + said.len();
        }
        negated = false;
        joining = false;
    }
    if let Some(field) = &waiting {
        return Err(nothing_after(field));
    }
    if joining {
        return Err(NOTHING_AFTER_OR.to_owned());
    }
    text.push_str(&query[copied..]);
    Ok(Query {
        text,
        alternatives,
        excludes_group,
    })
}

/// `contact` as a header writes them: `Lena Ortiz <lena@ortizproperty.com>`, or the address
/// alone.
fn person(contact: &Contact) -> String {
    let address = one_line(&contact.email, LONGEST_ADDRESS);
    // A name of nothing that shows is no name.
    match contact
        .name
        .as_deref()
        .map(|name| one_line(name, LONGEST_NAME))
        .filter(|name| !name.is_empty())
    {
        Some(name) => format!("{name} <{address}>"),
        None => address,
    }
}

/// The first [`MOST_LISTED`] of `list` as [`person`] writes them, and how many more there are.
fn people<'a>(list: impl Iterator<Item = &'a Contact>) -> (Vec<String>, usize) {
    let mut shown = Vec::new();
    let mut omitted = 0;
    for contact in list {
        if shown.len() < MOST_LISTED {
            shown.push(person(contact));
        } else {
            omitted += 1;
        }
    }
    (shown, omitted)
}

/// Whether the user wrote `message`.
fn mine(message: &MessageDetail) -> bool {
    message.from.as_ref().is_some_and(|from| from.is_me)
}

/// The last of `messages` that isn't a draft, and the one a thread is named by: the last that
/// isn't a draft and isn't the user's, or else the last.
fn last_and_shown(messages: &[MessageDetail]) -> (Option<&MessageDetail>, Option<&MessageDetail>) {
    let sent = || messages.iter().rev().filter(|message| !message.is_draft());
    let last = sent().next();
    let shown = sent().find(|message| !mine(message)).or(last);
    (last, shown)
}

/// The names the labels with `ids` go by, at most [`MOST_LABELS`] of them: the user's own
/// labels, and the folders every mailbox has. The rest (categories, unread, Exo's own) say
/// nothing a result doesn't say elsewhere.
fn named(ids: &[String], names: &HashMap<String, String>) -> Vec<String> {
    ids.iter()
        .filter_map(|id| names.get(id).cloned())
        .take(MOST_LABELS)
        .collect()
}

/// The account's labels, as last synced.
async fn account_labels(toolbox: &Toolbox) -> Result<Vec<Label>, String> {
    toolbox.store().labels().await.map_err(store_failed)
}

/// Each label's name by its id, for [`named`].
async fn label_names(toolbox: &Toolbox) -> Result<HashMap<String, String>, String> {
    Ok(names_of(account_labels(toolbox).await?))
}

/// The name each of the labels `listed` goes by in a result, by its id, with the folders
/// every mailbox has.
fn names_of(listed: Vec<Label>) -> HashMap<String, String> {
    let mut names: HashMap<String, String> = [
        (labels::INBOX, "Inbox"),
        (labels::SENT, "Sent"),
        (labels::STARRED, "Starred"),
        (labels::DRAFT, "Drafts"),
        (labels::TRASH, "Trash"),
        (labels::SPAM, "Spam"),
    ]
    .into_iter()
    .map(|(id, name)| (id.to_owned(), name.to_owned()))
    .collect();
    for label in listed {
        if label.kind == LabelKind::User && !label.hidden {
            names.insert(label.id, one_line(&label.name, 200));
        }
    }
    names
}

/// The citation a thread is named with.
fn cite(id: &str) -> String {
    format!("[[thread:{id}]]")
}

/// A snippet as a result gives it: one line, at most [`SNIPPET`] characters.
fn snippet(text: &str) -> String {
    one_line(text, SNIPPET - 1)
}

/// A thread a search found, as a result gives it. `excerpt` is what matched in it, when the
/// search says.
async fn found_thread(
    toolbox: &Toolbox,
    summary: &ThreadSummary,
    excerpt: Option<&str>,
    names: &HashMap<String, String>,
) -> Result<Value, String> {
    let headers = toolbox
        .store()
        .thread_headers(&summary.id)
        .await
        .map_err(store_failed)?;
    let messages: &[MessageDetail] = headers
        .as_ref()
        .map_or(&[], |thread| thread.messages.as_slice());
    let (last, shown) = last_and_shown(messages);
    let from = shown
        .and_then(|message| message.from.as_ref())
        .or(summary.contact.as_ref())
        .or(summary.participants.first())
        .map(person);
    let text = excerpt
        .or(shown.map(|message| message.snippet.as_str()))
        .unwrap_or(&summary.snippet);
    let count = if messages.is_empty() {
        summary.messages
    } else {
        messages
            .iter()
            .filter(|message| !message.is_draft())
            .count()
    };
    Ok(json!({
        "id": summary.id.as_str(),
        "cite": cite(summary.id.as_str()),
        "from": from,
        "subject": one_line(&summary.subject, 300),
        "date": toolbox.stamp(last.map_or(summary.date, |message| message.date)),
        "snippet": snippet(text),
        "unread": summary.unread,
        "messages": count,
        "has_attachment": summary.attachments == Attachments::Files,
        "last_from_me": last.is_some_and(mine),
        "labels": named(&summary.labels, names),
    }))
}

/// `search_mail`: the threads a query finds in stored mail, and on the mail server when asked.
pub(super) async fn search_mail(toolbox: &Toolbox, arguments: &Value) -> Outcome {
    let args = Args::read(arguments, &["query", "limit", "whole_mailbox"])?;
    let query = args.text("query")?;
    let limit = usize::try_from(args.number("limit", 1..=50, 20)?).unwrap_or(20);
    let whole = args.flag("whole_mailbox", false)?;
    // The query is run as written or not at all.
    let listed = account_labels(toolbox).await?;
    let known: HashSet<String> = listed
        .iter()
        .flat_map(|label| [label_slug(&label.name), label_slug(&label.id)])
        .collect();
    let query = checked(query, toolbox.day(toolbox.now()), toolbox.zone(), &known)?;

    let store = toolbox.store();
    let mut search = Search::new(&query.text);
    if search.query().is_empty() {
        return Err(NOTHING_TO_SEARCH.to_owned());
    }
    // Stored mail is looked up with every term required, whatever joins them and whatever
    // group a - stands before (`SearchQuery::fts`), and the mail server's matches are added to
    // that. Only a query with a notes: term is read locally with its real AND, OR and NOT. So
    // an excluded group is refused, which stored mail would read as required, and alternatives
    // are too unless the server is asked for them.
    let exact = search.query().has_notes_terms();
    if query.excludes_group && !exact {
        return Err(NO_EXCLUDED_GROUP.to_owned());
    }
    let server_needed = query.alternatives && !exact;
    let online = whole && toolbox.online();
    if server_needed && !online {
        return Err(if whole {
            NO_ALTERNATIVES_UNREACHED
        } else {
            NO_ALTERNATIVES
        }
        .to_owned());
    }
    // One page of the server's matches, when asked for and it can be reached.
    let mut asked = false;
    if online && let Ok(page) = store.search_gmail(&search).await {
        search.add_gmail(page);
        asked = true;
    }
    if server_needed && !asked {
        return Err(NO_ALTERNATIVES_UNREACHED.to_owned());
    }
    let unreached = whole && !asked;
    let page = store
        .search(&mut search, limit, asked, EXCERPT_WORDS)
        .await
        .map_err(|_| SEARCH_FAILED.to_owned())?;
    let mut more = page.more_local || page.results.len() > limit || (asked && !search.gmail_done());

    let names = names_of(listed);
    let mut threads = Vec::new();
    for result in page.results.iter().take(limit) {
        let excerpt = result.snippet.as_ref().map(|excerpt| excerpt.text.as_str());
        threads.push(found_thread(toolbox, &result.thread, excerpt, &names).await?);
    }
    let searched = if asked {
        "the whole mailbox on the server".to_owned()
    } else {
        match toolbox.stored().await {
            Some(Stored::Since(since)) => {
                format!(
                    "stored mail since {}",
                    toolbox.day(since).strftime("%Y-%m-%d")
                )
            }
            Some(Stored::All) => "all of the mailbox, which is stored on this Mac".to_owned(),
            Some(Stored::Nothing) => "stored mail, and none is stored yet".to_owned(),
            None => "stored mail".to_owned(),
        }
    };
    let mut data = json!({ "threads": threads, "more": more, "searched": searched });
    if unreached {
        data["note"] = json!(SERVER_UNREACHED);
    }
    if fit_list(&mut data, "threads") {
        more = true;
        data["more"] = json!(true);
    }
    let found = data["threads"].as_array().map_or(0, Vec::len);
    Ok(Found {
        data,
        summary: count_of(found, "thread", more),
        cut_short: more || unreached,
    })
}

/// `message` as `read_thread` gives it, its date in `zone`, with `text` as its body: `None`
/// when its body isn't stored. It names at most [`MOST_LISTED`] of the people it is to, of
/// those it is copied to and of its attachments, and counts the rest (`to_omitted`,
/// `cc_omitted`, `attachments_omitted`), so that no message is large for anything but its
/// body.
pub(super) fn read_message(zone: &TimeZone, message: &MessageDetail, text: Option<&str>) -> Value {
    let (to, to_omitted) = people(message.to.iter());
    let (cc, cc_omitted) = people(message.cc.iter());
    let attached = || message.attachments.iter().filter(|file| !file.inline);
    let files: Vec<Value> = attached()
        .take(MOST_LISTED)
        .map(|file| json!({ "name": one_line(&file.filename, 200), "size": file.size }))
        .collect();
    let files_omitted = attached().count().saturating_sub(MOST_LISTED);
    let mut read = json!({
        "id": one_line(&message.id, LONGEST_ID),
        "from": message.from.as_ref().map(person),
        "from_me": mine(message),
        "to": to,
        "cc": cc,
        "date": rfc3339(&message.date.to_zoned(zone.clone())),
        "body": null,
        "body_truncated": false,
        "attachments": files,
        "draft": message.is_draft(),
    });
    for (key, omitted) in [
        ("to_omitted", to_omitted),
        ("cc_omitted", cc_omitted),
        ("attachments_omitted", files_omitted),
    ] {
        if omitted > 0 {
            read[key] = json!(omitted);
        }
    }
    match text {
        Some(text) => {
            let text = clean(text);
            let (body, truncated) = cut(text.trim(), MAX_BODY);
            read["body"] = json!(body);
            read["body_truncated"] = json!(truncated);
        }
        None => read["body_missing"] = json!(true),
    }
    read
}

/// Whether `message`, as [`read_message`] gave it, leaves out people or attachments.
fn lists_cut(message: &Value) -> bool {
    ["to_omitted", "cc_omitted", "attachments_omitted"]
        .iter()
        .any(|key| message.get(*key).is_some())
}

/// A thread's messages after [`fit_messages`].
pub(super) struct Fitted {
    /// The messages that are given, oldest first.
    pub(super) messages: Vec<Value>,
    /// How many messages lost their body or went altogether.
    pub(super) omitted: usize,
}

/// Shows how many messages there are and how many were left out, and nothing of the mail: each
/// message is its senders, its subject and its body.
impl std::fmt::Debug for Fitted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Fitted")
            .field("messages", &self.messages.len())
            .field("omitted", &self.omitted)
            .finish()
    }
}

/// Fits `messages`, oldest first and each as [`read_message`] gave it, into `room` characters
/// of a result. Past it the oldest messages lose their bodies, then go altogether, and last
/// the newest one's body is cut again.
///
/// Each message is written out once, to learn what it takes. From there on what the list takes
/// is kept as a sum, so a thread of thousands of messages costs no more than its length.
pub(super) fn fit_messages(mut messages: Vec<Value>, room: usize) -> Fitted {
    let mut sizes: Vec<usize> = messages.iter().map(written).collect();
    // The messages and the commas between them.
    let mut taken = sizes.iter().sum::<usize>() + messages.len().saturating_sub(1);
    let mut omitted = 0_usize;
    let older = messages.len().saturating_sub(1);
    for (message, size) in messages.iter_mut().zip(&mut sizes).take(older) {
        if taken <= room {
            break;
        }
        let Some(body) = message["body"].as_str() else {
            continue;
        };
        // `null` takes four characters where the body took its own and two quotes.
        let saved = (written_text(body) + 2).saturating_sub(4);
        message["body"] = Value::Null;
        *size = size.saturating_sub(saved);
        taken = taken.saturating_sub(saved);
        omitted += 1;
    }
    let mut gone = 0;
    while taken > room && gone < older {
        // Its body went above, unless it never had one.
        if messages[gone].get("body_missing").is_some() {
            omitted += 1;
        }
        // The message and the comma after it.
        taken = taken.saturating_sub(sizes[gone] + 1);
        gone += 1;
    }
    let mut messages = messages.split_off(gone);
    if taken > room
        && let Some(newest) = messages.last_mut()
        && let Some(body) = newest["body"].as_str()
    {
        let most = written_text(body).saturating_sub(taken - room);
        let mut kept = String::new();
        let mut size = 0;
        for character in body.chars() {
            size += written_char(character);
            if size > most {
                break;
            }
            kept.push(character);
        }
        newest["body"] = json!(kept);
        newest["body_truncated"] = json!(true);
    }
    Fitted { messages, omitted }
}

/// `read_thread`: one thread's messages, each with its body as text.
pub(super) async fn read_thread(toolbox: &Toolbox, arguments: &Value) -> Outcome {
    let args = Args::read(arguments, &["thread_id"])?;
    let id = args.text("thread_id")?;
    // Nothing a mail server gives as an id looks like this, so the store isn't asked.
    if id.len() > LONGEST_ID || id.chars().any(char::is_whitespace) {
        return Err(NOT_STORED.to_owned());
    }
    let id = ThreadId::new(id);
    let store = toolbox.store();
    let Some(mut thread) = store.thread(&id).await.map_err(store_failed)? else {
        return Err(NOT_STORED.to_owned());
    };
    // A thread stored for its rows alone gets its bodies as it does when it is opened.
    let mut missing = store.bodiless(&id).await.map_err(store_failed)?;
    if !missing.is_empty() && toolbox.online() && store.load_bodies(&id).await.is_ok() {
        if let Some(loaded) = store.thread(&id).await.map_err(store_failed)? {
            thread = loaded;
        }
        missing = store.bodiless(&id).await.map_err(store_failed)?;
    }

    // Each message is read against the one it replies to, so what it quotes of it is left out:
    // the one its `In-Reply-To` names, else the one before it.
    let sources: Vec<TextSource> = thread
        .messages
        .iter()
        .enumerate()
        .map(|(at, message)| {
            let replying_to = message
                .in_reply_to
                .as_deref()
                .and_then(|parent| {
                    thread.messages[..at]
                        .iter()
                        .position(|earlier| earlier.rfc822_id.as_deref() == Some(parent))
                })
                .or(at.checked_sub(1));
            TextSource {
                id: message.id.clone(),
                body: message.body.clone(),
                from_email: message
                    .from
                    .as_ref()
                    .map(|from| from.email.clone())
                    .unwrap_or_default(),
                from_name: message
                    .from
                    .as_ref()
                    .and_then(|from| from.name.clone())
                    .unwrap_or_default(),
                rfc822_id: message.rfc822_id.clone().unwrap_or_default(),
                attachment_names: message
                    .attachments
                    .iter()
                    .filter(|file| !file.inline)
                    .map(|file| file.filename.clone())
                    .collect(),
                replying_to,
            }
        })
        .collect();
    let texts = tokio::task::spawn_blocking(move || crate::body::visible_texts(&sources))
        .await
        .map_err(|_| STORE_FAILED.to_owned())?;

    let messages: Vec<Value> = thread
        .messages
        .iter()
        .zip(&texts)
        .map(|(message, text)| {
            let stored = !missing.contains(&message.id);
            read_message(toolbox.zone(), message, stored.then_some(text.as_str()))
        })
        .collect();
    let read = messages.len();
    let people_cut = messages.iter().any(lists_cut);
    let names = label_names(toolbox).await?;
    let unreached = !missing.is_empty();

    // The whole result has a cap. What the messages may take of it is what the rest leaves,
    // with the count of omitted messages at its longest.
    let mut data = json!({
        "id": thread.id.as_str(),
        "cite": cite(thread.id.as_str()),
        "subject": one_line(&thread.subject, 300),
        "labels": named(&thread.labels, &names),
        "messages": [],
        "messages_omitted": read,
    });
    if unreached {
        data["note"] = json!(BODIES_UNREACHED);
    }
    let room = MAX_RESULT.saturating_sub(wrapped(&data).chars().count());
    let fitted = fit_messages(messages, room);
    let truncated = fitted
        .messages
        .iter()
        .any(|message| message["body_truncated"] == json!(true));
    data["messages"] = Value::Array(fitted.messages);
    data["messages_omitted"] = json!(fitted.omitted);
    Ok(Found {
        data,
        summary: count(read, "message"),
        cut_short: truncated || fitted.omitted > 0 || unreached || people_cut,
    })
}

/// `list_labels`: the account's labels, the user's own by name after the system's, up to a
/// limit.
pub(super) async fn list_labels(toolbox: &Toolbox, arguments: &Value) -> Outcome {
    let args = Args::read(arguments, &["limit"])?;
    let limit = usize::try_from(args.number("limit", 1..=200, 100)?).unwrap_or(100);
    let mut all = account_labels(toolbox).await?;
    all.retain(|label| !label.hidden);
    all.sort_by_cached_key(|label| (label.kind == LabelKind::User, label.name.to_lowercase()));
    let mut more = all.len() > limit;
    let listed: Vec<Value> = all
        .iter()
        .take(limit)
        .map(|label| {
            json!({
                "name": one_line(&label.name, 200),
                "id": one_line(&label.id, LONGEST_ID),
                "kind": match label.kind {
                    LabelKind::System => "system",
                    LabelKind::User => "user",
                },
            })
        })
        .collect();
    let mut data = json!({ "labels": listed, "more": more });
    if fit_list(&mut data, "labels") {
        more = true;
        data["more"] = json!(true);
    }
    let found = data["labels"].as_array().map_or(0, Vec::len);
    Ok(Found {
        data,
        summary: count_of(found, "label", more),
        cut_short: more,
    })
}

/// A waiting thread as a result gives it, `days` after its last message.
async fn waiting_thread(
    toolbox: &Toolbox,
    thread: &WaitingThread,
    days: i64,
    names: &HashMap<String, String>,
) -> Result<Value, String> {
    let headers = toolbox
        .store()
        .thread_headers(&thread.id)
        .await
        .map_err(store_failed)?;
    let (last, _) = headers
        .as_ref()
        .map_or((None, None), |headers| last_and_shown(&headers.messages));
    let last_from = thread.last_from.as_ref().map(person);
    let last_from_me = thread.last_from.as_ref().is_some_and(|from| from.is_me);
    let mut row = json!({
        "id": thread.id.as_str(),
        "cite": cite(thread.id.as_str()),
        "from": last_from,
        "last_from": last_from,
        "subject": one_line(&thread.subject, 300),
        "date": toolbox.stamp(thread.last_date),
        "snippet": snippet(&thread.snippet),
        "unread": thread.unread,
        "messages": thread.messages,
        "last_from_me": last_from_me,
        "days_waiting": days,
        "labels": headers
            .as_ref()
            .map(|headers| named(&headers.labels, names))
            .unwrap_or_default(),
    });
    if last_from_me {
        let (waiting_on, omitted) = last.map_or((Vec::new(), 0), |last| {
            people(last.to.iter().chain(&last.cc).filter(|to| !to.is_me))
        });
        row["waiting_on"] = json!(waiting_on);
        if omitted > 0 {
            row["waiting_on_omitted"] = json!(omitted);
        }
    }
    Ok(row)
}

/// `waiting_on_me` and `waiting_on_them`: the threads waiting on the side `who` names.
pub(super) async fn waiting(toolbox: &Toolbox, who: Waiting, arguments: &Value) -> Outcome {
    let known: &[&str] = match who {
        Waiting::OnMe => &["days", "limit", "include_bulk", "include_done"],
        Waiting::OnThem => &["days", "limit"],
    };
    let args = Args::read(arguments, known)?;
    let days = i64::try_from(args.number("days", 1..=100, 30)?).unwrap_or(30);
    let limit = usize::try_from(args.number("limit", 1..=50, 25)?).unwrap_or(25);
    let include_bulk = args.flag("include_bulk", false)?;
    let include_done = args.flag("include_done", false)?;
    let now = toolbox.now();
    let since = now
        .checked_sub(SignedDuration::from_hours(24 * days))
        .unwrap_or(now);
    let page = toolbox
        .store()
        .waiting(WaitingQuery {
            who,
            since,
            limit,
            include_bulk,
            include_done,
        })
        .await
        .map_err(store_failed)?;

    let names = label_names(toolbox).await?;
    let mut threads = Vec::new();
    for thread in &page.threads {
        let waited = (now.duration_since(thread.last_date).as_hours() / 24).max(0);
        threads.push(waiting_thread(toolbox, thread, waited, &names).await?);
    }
    let looked_from = toolbox.day(page.since);
    // Less mail is stored than was asked about.
    let short = looked_from > toolbox.day(since);
    let mut more = page.more;
    let mut data = json!({
        "threads": threads,
        "more": more,
        "covers": format!("mail since {}", looked_from.strftime("%Y-%m-%d")),
    });
    if short {
        data["note"] = json!(format!(
            "Mail is only stored on this Mac since {}, so nothing earlier was looked at.",
            looked_from.strftime("%Y-%m-%d")
        ));
    }
    if fit_list(&mut data, "threads") {
        more = true;
        data["more"] = json!(true);
    }
    let found = data["threads"].as_array().map_or(0, Vec::len);
    Ok(Found {
        data,
        summary: count_of(found, "thread", more),
        cut_short: more || short,
    })
}
