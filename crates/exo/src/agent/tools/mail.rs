//! The mail tools: `search_mail`, `read_thread`, `list_labels`, `waiting_on_me` and
//! `waiting_on_them`.
//!
//! Each reads the account's stored mail and returns small JSON with a ready `cite` for every
//! thread. A thread is named by whoever wrote to the user last in it, as its card is. A body is
//! text without its quoted reply and signature, cut to the cap with a flag that says so.
//!
//! Two of them reach the mail server, and only to read: `search_mail` with `whole_mailbox`
//! asks it for one page of matches, and `read_thread` fetches the bodies of a thread that was
//! stored for its rows alone, as opening the thread does. Offline, each says what it couldn't
//! get.

use std::collections::HashMap;

use exo_ai::agent::ToolSpec;
use exo_store::{
    Attachments, Contact, LabelKind, MessageDetail, Search, TextSource, ThreadId, ThreadSummary,
    Waiting, WaitingQuery, WaitingThread, labels,
};
use jiff::SignedDuration;
use serde_json::{Value, json};

use super::{
    Args, Found, MAX_BODY, MAX_RESULT, Outcome, STORE_FAILED, Stored, Toolbox, clean, count,
    count_of, cut, fit_list, one_line, schema, store_failed, wrapped,
};

/// What `read_thread` says of a thread the store doesn't have.
const NOT_STORED: &str = "No thread with that id is stored. Search for it first.";
/// The note on a search that was to ask the mail server and couldn't.
const SERVER_UNREACHED: &str = "The mail server couldn't be reached, so this is stored mail only.";
/// The note on a thread some of whose messages have no stored text.
const BODIES_UNREACHED: &str = "Some messages' text isn't stored on this Mac and the mail server couldn't be reached, so their body is null.";
/// What a search that couldn't be run is answered with.
const SEARCH_FAILED: &str = "That search couldn't be run. Try plainer words.";
/// What a search with nothing to look for but an operator it doesn't have is answered with.
const NOTHING_TO_SEARCH: &str = "search_mail has no operator for answered or unanswered mail. Use waiting_on_me or waiting_on_them.";
/// How long a search's excerpt is, in words.
const EXCERPT_WORDS: i64 = 26;
/// The most characters of a thread's snippet, its ellipsis included.
const SNIPPET: usize = 200;
/// The longest id a thread can have.
const LONGEST_ID: usize = 200;

/// The operators the search reads, as `query/parse.rs` of the store has them.
const OPERATORS: &[&str] = &[
    "has",
    "notes",
    "note",
    "hasattachment",
    "isflagged",
    "is",
    "filename",
    "attachment",
    "subject",
    "list",
    "rfc822msgid",
    "after",
    "before",
    "older",
    "newer",
    "to",
    "from",
    "cc",
    "bcc",
    "replyto",
    "deliveredto",
    "isread",
    "in",
    "label",
    "l",
    "category",
    "autolabel",
    "kind",
];
/// What `is:` is asked for that the search has no answer to. The waiting tools do.
const NOT_STATES: &[&str] = &["unanswered", "unreplied", "answered", "replied"];

/// The mail tools, as a run lists them.
pub(super) fn specs() -> Vec<ToolSpec> {
    vec![
        ToolSpec {
            name: "search_mail",
            description: "Searches this account's mail and returns the matching threads, newest first, each with a `cite` to copy when naming it. \
The query is plain words, all of which must match. It may also use: \"a phrase\" in double quotes; from:, to:, cc:, bcc: with a name or an address (from:me is the user); subject:; filename:; has:attachment; has:notes; notes:word; is:unread, is:read, is:starred; in: or label: with inbox, sent, draft, trash, spam or a label's name; after:YYYY/MM/DD and before:YYYY/MM/DD; a - before a term to exclude it; OR between terms. \
There is no is:unanswered or is:replied: use waiting_on_me or waiting_on_them for those. \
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
A long body is cut and marked `body_truncated`. In a very long thread the oldest messages come without their body (`body` is null) and `messages_omitted` counts them."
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
            description: "Lists the account's labels (folders), each with its name, its id and whether it is a system label or the user's own. A name can be used with label: in search_mail."
                .to_owned(),
            schema: schema(json!({}), &[]),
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
            description: "Lists the threads the user is waiting on: the user wrote the last message and nobody has replied. Newest first, each with `waiting_on` (who it was written to) and `days_waiting`. `covers` says how far back was looked, and `more` that there may be more."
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

/// The query to run for `query`, and what to say of the parts of it the search doesn't read.
///
/// A `word:` the parser doesn't know is read by it as plain words, which is said. `is:` with
/// `unanswered`, `replied` and the like would be read as a label nobody has and find nothing,
/// so it is left out of the query, and the note says where to ask instead. What is inside
/// double quotes is a phrase and is left alone.
pub(super) fn understood(query: &str) -> (String, Option<String>) {
    let mut kept = Vec::new();
    let mut left_out = Vec::new();
    let mut as_words = Vec::new();
    let mut quoted = false;
    for word in query.split_whitespace() {
        let inside = quoted;
        if word.matches('"').count() % 2 == 1 {
            quoted = !quoted;
        }
        let bare = word.trim_start_matches(['-', '!', '(', '{', '+']);
        let operator = bare.split_once(':').filter(|(prefix, value)| {
            !inside
                && !prefix.is_empty()
                && prefix.bytes().all(|byte| byte.is_ascii_alphanumeric())
                && !prefix.bytes().all(|byte| byte.is_ascii_digit())
                && !value.starts_with("//")
        });
        let Some((prefix, value)) = operator else {
            kept.push(word);
            continue;
        };
        let prefix = prefix.to_ascii_lowercase();
        let value = value.trim_end_matches([')', '}']).to_ascii_lowercase();
        if prefix == "is" && NOT_STATES.contains(&value.as_str()) {
            left_out.push(one_line(bare, 40));
        } else {
            if !OPERATORS.contains(&prefix.as_str()) {
                as_words.push(one_line(bare, 40));
            }
            kept.push(word);
        }
    }
    let mut notes = Vec::new();
    if let Some(word) = left_out.first() {
        notes.push(format!(
            "\"{word}\" isn't a search operator here and was left out. Use waiting_on_me or waiting_on_them."
        ));
    }
    if let Some(word) = as_words.first() {
        notes.push(format!(
            "\"{word}\" isn't a search operator here and was read as plain words."
        ));
    }
    let note = (!notes.is_empty()).then(|| notes.join(" "));
    (kept.join(" "), note)
}

/// `contact` as a header writes them: `Lena Ortiz <lena@ortizproperty.com>`, or the address
/// alone.
fn person(contact: &Contact) -> String {
    match contact
        .name
        .as_deref()
        .filter(|name| !name.trim().is_empty())
    {
        Some(name) => format!("{} <{}>", one_line(name, 100), contact.email),
        None => contact.email.clone(),
    }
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

/// The names the labels with `ids` go by: the user's own labels, and the folders every mailbox
/// has. The rest (categories, unread, Exo's own) say nothing a result doesn't say elsewhere.
fn named(ids: &[String], names: &HashMap<String, String>) -> Vec<String> {
    ids.iter().filter_map(|id| names.get(id).cloned()).collect()
}

/// Each label's name by its id, for [`named`].
async fn label_names(toolbox: &Toolbox) -> Result<HashMap<String, String>, String> {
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
    for label in toolbox.store().labels().await.map_err(store_failed)? {
        if label.kind == LabelKind::User && !label.hidden {
            names.insert(label.id, label.name);
        }
    }
    Ok(names)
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
    let (query, note) = understood(query);
    if query.is_empty() {
        return Err(NOTHING_TO_SEARCH.to_owned());
    }

    let store = toolbox.store();
    let mut search = Search::new(&query);
    // One page of the server's matches, when asked for and it can be reached.
    let mut asked = false;
    if whole
        && toolbox.online()
        && let Ok(page) = store.search_gmail(&search).await
    {
        search.add_gmail(page);
        asked = true;
    }
    let unreached = whole && !asked;
    let page = store
        .search(&mut search, limit, asked, EXCERPT_WORDS)
        .await
        .map_err(|_| SEARCH_FAILED.to_owned())?;
    let mut more = page.more_local || page.results.len() > limit || (asked && !search.gmail_done());

    let names = label_names(toolbox).await?;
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
    let note = match (note, unreached) {
        (Some(note), true) => Some(format!("{SERVER_UNREACHED} {note}")),
        (None, true) => Some(SERVER_UNREACHED.to_owned()),
        (note, false) => note,
    };
    let mut data = json!({ "threads": threads, "more": more, "searched": searched });
    if let Some(note) = note {
        data["note"] = json!(note);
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

/// `message` as `read_thread` gives it, with `text` as its body: `None` when its body isn't
/// stored.
fn read_message(toolbox: &Toolbox, message: &MessageDetail, text: Option<&str>) -> Value {
    let people = |list: &[Contact]| list.iter().map(person).collect::<Vec<_>>();
    let files: Vec<Value> = message
        .attachments
        .iter()
        .filter(|file| !file.inline)
        .map(|file| json!({ "name": one_line(&file.filename, 200), "size": file.size }))
        .collect();
    let mut read = json!({
        "id": message.id,
        "from": message.from.as_ref().map(person),
        "from_me": mine(message),
        "to": people(&message.to),
        "cc": people(&message.cc),
        "date": toolbox.stamp(message.date),
        "body": null,
        "body_truncated": false,
        "attachments": files,
        "draft": message.is_draft(),
    });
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

    let mut messages: Vec<Value> = thread
        .messages
        .iter()
        .zip(&texts)
        .map(|(message, text)| {
            let stored = !missing.contains(&message.id);
            read_message(toolbox, message, stored.then_some(text.as_str()))
        })
        .collect();
    let read = messages.len();
    let names = label_names(toolbox).await?;
    let unreached = !missing.is_empty();

    // The whole result has a cap. Past it the oldest messages lose their bodies, then go
    // altogether, and last the newest one's body is cut again.
    let mut omitted = 0_usize;
    let data = loop {
        let mut data = json!({
            "id": thread.id.as_str(),
            "cite": cite(thread.id.as_str()),
            "subject": one_line(&thread.subject, 300),
            "labels": named(&thread.labels, &names),
            "messages": messages,
            "messages_omitted": omitted,
        });
        if unreached {
            data["note"] = json!(BODIES_UNREACHED);
        }
        if wrapped(&data).chars().count() <= MAX_RESULT {
            break data;
        }
        let older = messages.len().saturating_sub(1);
        if let Some(message) = messages[..older]
            .iter_mut()
            .find(|message| message["body"].is_string())
        {
            message["body"] = Value::Null;
            omitted += 1;
        } else if messages.len() > 1 {
            // Its body went above, unless it never had one.
            if messages.remove(0).get("body_missing").is_some() {
                omitted += 1;
            }
        } else {
            let body = messages
                .last()
                .and_then(|message| message["body"].as_str())
                .unwrap_or_default()
                .to_owned();
            let half = body.chars().count() / 2;
            let Some(message) = messages.last_mut().filter(|_| half > 0) else {
                break data;
            };
            message["body"] = json!(cut(&body, half).0);
            message["body_truncated"] = json!(true);
        }
    };
    let truncated = data["messages"].as_array().is_some_and(|messages| {
        messages
            .iter()
            .any(|message| message["body_truncated"] == json!(true))
    });
    Ok(Found {
        data,
        summary: count(read, "message"),
        cut_short: truncated || omitted > 0 || unreached,
    })
}

/// `list_labels`: the account's labels, the user's own by name after the system's.
pub(super) async fn list_labels(toolbox: &Toolbox, arguments: &Value) -> Outcome {
    Args::read(arguments, &[])?;
    let mut all = toolbox.store().labels().await.map_err(store_failed)?;
    all.retain(|label| !label.hidden);
    all.sort_by(|a, b| {
        (a.kind == LabelKind::User, a.name.to_lowercase())
            .cmp(&(b.kind == LabelKind::User, b.name.to_lowercase()))
    });
    let listed: Vec<Value> = all
        .iter()
        .map(|label| {
            json!({
                "name": one_line(&label.name, 200),
                "id": label.id,
                "kind": match label.kind {
                    LabelKind::System => "system",
                    LabelKind::User => "user",
                },
            })
        })
        .collect();
    let mut data = json!({ "labels": listed });
    let cut_short = fit_list(&mut data, "labels");
    if cut_short {
        data["more"] = json!(true);
    }
    let found = data["labels"].as_array().map_or(0, Vec::len);
    Ok(Found {
        data,
        summary: count(found, "label"),
        cut_short,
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
        let waiting_on: Vec<String> = last
            .map(|last| {
                last.to
                    .iter()
                    .chain(&last.cc)
                    .filter(|to| !to.is_me)
                    .map(person)
                    .collect()
            })
            .unwrap_or_default();
        row["waiting_on"] = json!(waiting_on);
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
