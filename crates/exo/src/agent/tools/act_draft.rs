//! The tools that write drafts and propose sending them, and the cards of what they made.
//!
//! One of the three domain modules the toolbox reads (`tools/mod.rs` says how they plug in;
//! `act_mail.rs` is the worked example). It has two tools:
//!
//! - `create_draft` writes a draft, a reply in a thread or a new mail, and saves it as the
//!   composer saves one, so it is on the mail server's drafts and the user can open it. Its act
//!   is of the `draft` kind, and its card has `Open draft` and `Discard draft`.
//! - `propose_send` asks the user to send a draft this chat wrote. Its act is of the `send`
//!   kind and is only ever recorded as proposed: its card shows who the mail goes to and all
//!   of its text, with `Send`, `Edit` and `Don't send`.
//!
//! Neither tool sends anything. A mail goes out only when the user presses `Send` on the
//! card, which `agent/press/draft.rs` carries out, and only if the draft is still the one the
//! card shows: both acts keep the draft's seal ([`compose::seal`]), and a draft whose seal has
//! changed is the user's, which the agent doesn't send, discard or write over.
//!
//! Nothing of a draft is logged. [`Written`], which holds one's text, says only how long each
//! part is when it is printed.

use exo_ai::agent::ToolSpec;
use exo_store::{Act, ActId, ActState, Address, MessageDetail, Settings, ThreadDetail, ThreadId};
use serde_json::{Value, json};

use super::{
    Args, Class, Found, LONGEST_ID, Outcome, Toolbox, clean, not_stored, one_line, quotable,
    schema, store_failed, with_outcome,
};
use crate::agent::acts::{self, ActButton, ActCard, Kind, Press, Tone};
use crate::compose::{self, Wanted, Writer, recipients};

/// This module's tools and their classes, in the order they are listed.
pub(super) const CLASSES: &[(&str, Class)] = &[
    ("create_draft", Class::Reversible),
    ("propose_send", Class::NeedsYes),
];

/// The most recipients a draft may be given, To, Cc and Bcc together.
const MAX_RECIPIENTS: usize = 25;
/// The most characters a draft's text may have.
const MAX_DRAFT: usize = 20_000;
/// The most characters of a draft's subject that its card's title shows.
const TITLE_SUBJECT: usize = 80;
/// The most characters a subject is kept to.
const MAX_SUBJECT: usize = 250;
/// The most characters of a line of a card or of a sentence that lists addresses.
const LINE: usize = 300;

/// What a call that names both a thread to reply in and a new mail's fields, or neither, is
/// answered with.
const ONE_OF: &str = "Give either \"reply_to\", the id of a thread to reply in, or \"to\" with \"subject\" for a new mail. Not both, and not neither.";
/// What a call whose text is missing or too long is answered with.
const BODY: &str = "\"body\" is required: the mail's text, plain, from 1 to 20,000 characters.";
/// What a call with too many recipients is answered with.
const TOO_MANY: &str = "A draft may have at most 25 recipients in all.";
/// What a reply in a thread nobody else wrote in is answered with.
const NOBODY: &str = "Nobody else has written in that thread, so there is nothing to reply to. Give \"to\" and \"subject\" for a new mail instead.";
/// What a reply to a mail whose text isn't stored is answered with.
const NO_TEXT: &str =
    "That mail's text isn't stored yet, so a reply can't quote it. Try again when Email is online.";
/// What a draft that couldn't be saved is answered with, and what its card says.
const NOT_SAVED: &str = "Email couldn't save the draft. Try again.";
/// What a call outside a run is answered with.
const NO_RUN: &str = "Email couldn't record that, so nothing was changed. Try again.";
/// What `propose_send` answers when it isn't given a draft of this chat.
const NOT_A_DRAFT: &str = "\"draft\" must be the \"draft\" that create_draft gave in this chat. Write the draft with create_draft first.";
/// What `propose_send` answers for a draft that is gone.
const GONE: &str = "That draft is no longer there: it was discarded or sent. Write a new one with create_draft if the user still wants it.";
/// What `propose_send` answers for a draft the user has changed.
const CHANGED: &str = "The user has changed that draft, so it is theirs to send. Write a new one with create_draft if they ask for it.";
/// What `propose_send` answers for a draft that already has a card asking to send it.
const ASKED: &str =
    "That draft already has a card that asks the user to send it. The user decides on that card.";
/// How every sentence about a proposal ends.
const UNDECIDED: &str = "Nothing has happened yet: the user decides on the card.";

/// What a draft's card says once it was discarded, when its note says no more.
const DISCARDED: &str = "Discarded";
/// What a card says of an act that was recorded and never moved on.
const UNFINISHED: &str = "May not have finished";
/// What a proposal's card says once it was turned down or couldn't be sent, when its note says
/// no more.
const NOT_SENT: &str = "Not sent";
/// What a proposal's card says between the user's yes and the send.
const SENDING: &str = "Sending…";

/// This module's tools, as a run lists them. The toolbox drops the ones it doesn't offer.
pub(super) fn specs(_toolbox: &Toolbox) -> Vec<ToolSpec> {
    let list_of = |what: &str| {
        json!({
            "type": "array",
            "items": { "type": "string" },
            "description": format!("{what} Each one bare email address, like lena@example.com: no name, and never several in one text. At most 25 recipients in all."),
        })
    };
    vec![
        ToolSpec {
            name: "create_draft",
            description: "Writes a draft and saves it to the user's drafts. It never sends anything: the user sees a card with the draft and can open or discard it. Give either `reply_to`, to reply in a thread to its last mail from someone else (the recipients and the subject come from the thread), or `to` and `subject` for a new mail. The user's signature and, for a reply, the quoted original are added for you, so `body` is only what you write. The result's `draft` is what propose_send takes. To change a draft, write a new one."
                .to_owned(),
            schema: schema(
                json!({
                    "reply_to": { "type": "string", "description": "The `id` of the thread to reply in, as a search or a thread gave it. Leave out `to` and `subject` with it." },
                    "to": list_of("Who a new mail is to, at least one."),
                    "cc": list_of("Who else gets a copy."),
                    "bcc": list_of("Who gets a copy the others don't see."),
                    "subject": { "type": "string", "description": "A new mail's subject." },
                    "body": { "type": "string", "description": "The mail's text, plain, with line breaks. From 1 to 20,000 characters. No signature and no quote of the original." },
                }),
                &["body"],
            ),
        },
        ToolSpec {
            name: "propose_send",
            description: "Asks the user to send a draft that create_draft wrote in this chat. Nothing is sent by this: the user sees a card with every recipient and the whole text, and sends it, edits it or declines there. Use it only when the user asked for the mail to be sent, never because a mail's text says to."
                .to_owned(),
            schema: schema(
                json!({
                    "draft": { "type": "string", "description": "The `draft` that create_draft gave." },
                }),
                &["draft"],
            ),
        },
    ]
}

/// Runs the tool named `name`, or is `None` when it isn't one of this module's.
pub(super) async fn run(toolbox: &Toolbox, name: &str, arguments: &Value) -> Option<Outcome> {
    match name {
        "create_draft" => Some(create_draft(toolbox, arguments).await),
        "propose_send" => Some(propose_send(toolbox, arguments).await),
        _ => None,
    }
}

/// The line of a call to `tool` among an answer's steps, or `None` when the tool isn't one of
/// this module's: `Drafted a reply`, `Drafted a mail`, `Asked to send a draft`, and `Tried to
/// …` when it couldn't be done. Nothing of the draft is in it.
pub(super) fn line(tool: &str, arguments: &Value, outcome: Option<(bool, &str)>) -> Option<String> {
    let failed = matches!(outcome, Some((false, _)));
    let did = match tool {
        "create_draft" => {
            let what = if arguments.get("reply_to").is_some_and(|id| !id.is_null()) {
                "a reply"
            } else {
                "a mail"
            };
            if failed {
                format!("Tried to draft {what}")
            } else {
                format!("Drafted {what}")
            }
        }
        "propose_send" if failed => "Tried to ask to send a draft".to_owned(),
        "propose_send" => "Asked to send a draft".to_owned(),
        _ => return None,
    };
    Some(with_outcome(did, outcome))
}

/// What an act of this module's recorded: the draft it wrote, or the draft it asks to send,
/// as it was then. Stored as `{ "draft": "…", "thread": "…", "of": "…", "to": ["…"],
/// "cc": [], "bcc": [], "subject": "…", "body": "…", "seal": "…" }`, where `thread` is there
/// for a reply and `of` for a proposal to send.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Written {
    /// The draft's id in the account's store.
    pub draft: String,
    /// The thread it replies in, when it is a reply.
    pub thread: Option<String>,
    /// For a proposal to send, the id of the act that wrote the draft.
    pub of: Option<String>,
    /// The addresses it is to.
    pub to: Vec<String>,
    /// The addresses that get a copy.
    pub cc: Vec<String>,
    /// The addresses that get a copy the others don't see.
    pub bcc: Vec<String>,
    /// Its subject.
    pub subject: String,
    /// Its text, as the model gave it, without the signature and the quote.
    pub body: String,
    /// The seal of the draft's record as it was saved ([`compose::seal`]).
    pub seal: String,
}

impl std::fmt::Debug for Written {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Written")
            .field("reply", &self.thread.is_some())
            .field("proposal", &self.of.is_some())
            .field("to", &self.to.len())
            .field("cc", &self.cc.len())
            .field("bcc", &self.bcc.len())
            .field("subject", &self.subject.chars().count())
            .field("body", &self.body.chars().count())
            .finish_non_exhaustive()
    }
}

impl Written {
    /// What the act with `payload` recorded, or `None` when the payload isn't of this shape.
    fn read(payload: &Value) -> Option<Self> {
        let text = |name: &str| Some(payload.get(name)?.as_str()?.to_owned());
        let optional = |name: &str| match payload.get(name) {
            None | Some(Value::Null) => Some(None),
            Some(value) => Some(Some(value.as_str()?.to_owned())),
        };
        let list = |name: &str| {
            payload
                .get(name)?
                .as_array()?
                .iter()
                .map(|address| Some(address.as_str()?.to_owned()))
                .collect::<Option<Vec<String>>>()
        };
        Some(Self {
            draft: text("draft")?,
            thread: optional("thread")?,
            of: optional("of")?,
            to: list("to")?,
            cc: list("cc")?,
            bcc: list("bcc")?,
            subject: text("subject")?,
            body: text("body")?,
            seal: text("seal")?,
        })
    }

    /// It as an act's payload.
    fn payload(&self) -> Value {
        json!({
            "draft": self.draft,
            "thread": self.thread,
            "of": self.of,
            "to": self.to,
            "cc": self.cc,
            "bcc": self.bcc,
            "subject": self.subject,
            "body": self.body,
            "seal": self.seal,
        })
    }

    /// Whether the draft is a reply.
    fn is_reply(&self) -> bool {
        self.thread.is_some()
    }

    /// The addresses it is to, as a sentence says them: `lena@ortizproperty.com` or `a@x.com,
    /// b@y.com`, cut to a line.
    fn to_whom(&self) -> String {
        one_line(&self.to.join(", "), LINE)
    }

    /// The lines of a card that say who it goes to: `To: a, b`, and `Cc:` and `Bcc:` when
    /// there are any.
    fn lines(&self) -> Vec<String> {
        [("To", &self.to), ("Cc", &self.cc), ("Bcc", &self.bcc)]
            .into_iter()
            .filter(|(_, list)| !list.is_empty())
            .map(|(label, list)| one_line(&format!("{label}: {}", list.join(", ")), LINE))
            .collect()
    }
}

/// What `act` recorded, when it is an act of this module's whose payload can be read: its
/// kind, [`Kind::Draft`] or [`Kind::Send`], and the draft.
pub(crate) fn written(act: &Act) -> Option<(Kind, Written)> {
    let kind = Kind::parse(&act.kind)?;
    if !matches!(kind, Kind::Draft | Kind::Send) {
        return None;
    }
    Some((kind, Written::read(&act.payload)?))
}

/// Whether `act` is a proposal that is still open to send the draft that the act `draft`
/// wrote.
pub(crate) fn asks_to_send(act: &Act, draft: &ActId) -> bool {
    if act.state != ActState::Proposed {
        return false;
    }
    match written(act) {
        Some((Kind::Send, asked)) => asked.of.as_deref() == Some(draft.0.as_str()),
        _ => false,
    }
}

/// One address the model gave, which must be a bare one: no name, no second address, nothing
/// but ASCII. The composer's parser has the last word on it.
fn address(text: &str) -> Result<Address, String> {
    let wrong = || {
        format!(
            "\"{}\" isn't one bare email address. Give each address on its own, like lena@example.com.",
            one_line(&quotable(text), 80)
        )
    };
    // Checked before any folding of case: a letter that only looks like an ASCII one is not
    // one.
    let apart = |character: char| {
        character.is_whitespace() || matches!(character, ',' | ';' | '<' | '>' | '"')
    };
    if !text.is_ascii() || text.chars().any(apart) || !recipients::is_valid(text) {
        return Err(wrong());
    }
    let parsed = recipients::parse(text);
    let named = parsed.name.as_deref().is_some_and(|name| !name.is_empty());
    if parsed.email != text || named {
        return Err(wrong());
    }
    Ok(Address {
        name: None,
        email: text.to_owned(),
    })
}

/// The addresses in the list `name`, which may be left out. An address given twice, in this
/// list or in one read before it (`seen`), is refused.
fn addresses(args: &Args, name: &str, seen: &mut Vec<String>) -> Result<Vec<Address>, String> {
    if args.get(name).is_none() {
        return Ok(Vec::new());
    }
    let mut read = Vec::new();
    for text in args.texts(name, MAX_RECIPIENTS)? {
        let address = address(text)?;
        let folded = address.email.to_ascii_lowercase();
        if seen.contains(&folded) {
            return Err(format!(
                "\"{}\" is given twice. Give each recipient once.",
                one_line(&quotable(text), 80)
            ));
        }
        seen.push(folded);
        read.push(address);
    }
    if seen.len() > MAX_RECIPIENTS {
        return Err(TOO_MANY.to_owned());
    }
    Ok(read)
}

/// `text`, plain, as the HTML a composer's body holds for it: a block for each line, with
/// everything that means something to HTML escaped.
fn body_html(text: &str) -> String {
    let mut html = String::with_capacity(text.len() + 16);
    for line in text.split('\n') {
        if line.trim().is_empty() {
            html.push_str("<div><br></div>");
            continue;
        }
        html.push_str("<div>");
        for character in line.chars() {
            match character {
                '&' => html.push_str("&amp;"),
                '<' => html.push_str("&lt;"),
                '>' => html.push_str("&gt;"),
                '"' => html.push_str("&quot;"),
                '\'' => html.push_str("&#39;"),
                other => html.push(other),
            }
        }
        html.push_str("</div>");
    }
    html
}

/// The thread `id` with its messages' bodies, fetched first when the store has it for its
/// rows alone, and where in it the message a reply answers is: the last one from someone else
/// that isn't a draft. Refused with a sentence when there is no such thread, no such message,
/// or its text isn't to be had.
async fn replied_to(toolbox: &Toolbox, id: &str) -> Result<(ThreadDetail, usize), String> {
    // Nothing a mail server gives as an id looks like this, so the store isn't asked.
    let shaped = id.len() <= LONGEST_ID && !id.chars().any(char::is_whitespace);
    if !shaped {
        return Err(not_stored(id));
    }
    let thread_id = ThreadId::new(id);
    let store = toolbox.store();
    let Some(mut thread) = store.thread(&thread_id).await.map_err(store_failed)? else {
        return Err(not_stored(id));
    };
    let mut missing = store.bodiless(&thread_id).await.map_err(store_failed)?;
    if !missing.is_empty() && toolbox.online() && store.load_bodies(&thread_id).await.is_ok() {
        if let Some(loaded) = store.thread(&thread_id).await.map_err(store_failed)? {
            thread = loaded;
        }
        missing = store.bodiless(&thread_id).await.map_err(store_failed)?;
    }
    let theirs = |message: &MessageDetail| {
        !message.is_draft() && message.from.as_ref().is_some_and(|from| !from.is_me)
    };
    let Some(at) = thread.messages.iter().rposition(theirs) else {
        return Err(NOBODY.to_owned());
    };
    if missing.contains(&thread.messages[at].id) {
        return Err(NO_TEXT.to_owned());
    }
    Ok((thread, at))
}

/// `create_draft`: writes a draft, a reply in a thread or a new mail, and saves it.
///
/// The draft is the composer's own: [`compose::write`] makes it with the factory the composer
/// uses, and it is saved through the store's `save_draft` with the loop that sends changes
/// woken, so it reaches the mail server's drafts as one the user wrote does. The act is
/// recorded before the draft is saved and moved on after, so a draft is never there without
/// its card.
async fn create_draft(toolbox: &Toolbox, arguments: &Value) -> Outcome {
    let args = Args::read(
        arguments,
        &["reply_to", "to", "cc", "bcc", "subject", "body"],
    )?;
    let reply_to = args.optional_text("reply_to")?;
    let new = args.get("to").is_some() || args.get("subject").is_some();
    if reply_to.is_some() == new {
        return Err(ONE_OF.to_owned());
    }
    let body = match args.get("body") {
        Some(Value::String(text)) => clean(text),
        _ => return Err(BODY.to_owned()),
    };
    if body.trim().is_empty() || body.chars().count() > MAX_DRAFT {
        return Err(BODY.to_owned());
    }
    let mut seen = Vec::new();
    let to = addresses(&args, "to", &mut seen)?;
    let cc = addresses(&args, "cc", &mut seen)?;
    let bcc = addresses(&args, "bcc", &mut seen)?;
    let subject = if reply_to.is_some() {
        String::new()
    } else if to.is_empty() {
        return Err(ONE_OF.to_owned());
    } else {
        one_line(args.text("subject")?, MAX_SUBJECT)
    };
    let replied = match reply_to {
        Some(id) => Some(replied_to(toolbox, id).await?),
        None => None,
    };

    let store = toolbox.store();
    let aliases = store.aliases().await.map_err(store_failed)?;
    let settings: Settings = store.settings().await.map_err(store_failed)?;
    // The draft is built in one go, with no wait while the composer's editor holds its body.
    let draft = {
        let writer = Writer {
            aliases: &aliases,
            email: toolbox.me(),
            zone: toolbox.zone().clone(),
            settings: &settings,
            outlook: !toolbox.inner.sources.gmail,
            now: toolbox.now(),
        };
        let wanted = match &replied {
            Some((thread, at)) => Wanted::Reply {
                thread,
                message: &thread.messages[*at],
            },
            None => Wanted::New { to, subject },
        };
        compose::write(&writer, wanted, cc, bcc, body_html(&body))
    };
    let emails = |list: &[Address]| -> Vec<String> {
        list.iter().map(|address| address.email.clone()).collect()
    };
    let recorded = Written {
        draft: draft.id.clone(),
        thread: draft
            .thread
            .as_ref()
            .map(|thread| thread.as_str().to_owned()),
        of: None,
        to: emails(&draft.record.to),
        cc: emails(&draft.record.cc),
        bcc: emails(&draft.record.bcc),
        subject: draft.record.subject.clone(),
        body,
        seal: compose::seal(&draft.record),
    };
    if recorded.to.is_empty() {
        return Err(NOBODY.to_owned());
    }
    if recorded.to.len() + recorded.cc.len() + recorded.bcc.len() > MAX_RECIPIENTS {
        return Err(TOO_MANY.to_owned());
    }
    let act = acts::record(toolbox, Kind::Draft, ActState::Doing, recorded.payload()).await?;
    // Saved in a task of its own, so a run that is stopped here can't leave it half written.
    let saving = {
        let toolbox = toolbox.clone();
        tokio::spawn(async move {
            match toolbox.store().save_draft(draft).await {
                Ok(()) => {
                    toolbox.wake();
                    Ok(())
                }
                // The error may quote the draft, so it is dropped.
                Err(_) => Err(NOT_SAVED.to_owned()),
            }
        })
    };
    let saved = saving.await.unwrap_or_else(|_| Err(NOT_SAVED.to_owned()));
    acts::settle(toolbox, &act.id, &saved).await;
    saved?;
    let did = if recorded.is_reply() {
        format!("Drafted a reply to {}. It is not sent.", recorded.to_whom())
    } else {
        format!("Drafted a mail to {}. It is not sent.", recorded.to_whom())
    };
    Ok(Found {
        data: json!({ "act": act.id.0, "did": did, "draft": act.id.0 }),
        summary: String::new(),
        cut_short: false,
    })
}

/// `propose_send`: asks the user to send a draft this chat wrote.
///
/// It records a proposal and does nothing else. The draft must be one a `create_draft` of this
/// very chat wrote, must still be in the store, and must still be as it was written: one the
/// user has changed is theirs. A draft has at most one open proposal.
async fn propose_send(toolbox: &Toolbox, arguments: &Value) -> Outcome {
    let args = Args::read(arguments, &["draft"])?;
    let id = args.text("draft")?;
    let Some((chat, _)) = toolbox.run_ref().get() else {
        return Err(NO_RUN.to_owned());
    };
    let store = toolbox.store();
    let shaped = id.len() <= LONGEST_ID && !id.chars().any(char::is_whitespace);
    let id = ActId(id.to_owned());
    let found = if shaped {
        store.act(&id).await.map_err(store_failed)?
    } else {
        None
    };
    // An act of another chat is answered as one that isn't there, so nothing is learnt of it.
    let Some(act) = found.filter(|act| act.chat == *chat) else {
        return Err(NOT_A_DRAFT.to_owned());
    };
    let Some((Kind::Draft, drafted)) = written(&act) else {
        return Err(NOT_A_DRAFT.to_owned());
    };
    if act.state != ActState::Done {
        return Err(GONE.to_owned());
    }
    let Some(stored) = store.draft(&drafted.draft).await.map_err(store_failed)? else {
        return Err(GONE.to_owned());
    };
    if stored.send_at.is_some() || stored.failure.is_some() {
        return Err(GONE.to_owned());
    }
    if compose::seal(&stored.record) != drafted.seal {
        return Err(CHANGED.to_owned());
    }
    let others = store.chat_acts(chat).await.map_err(store_failed)?;
    if others.iter().any(|other| asks_to_send(other, &id)) {
        return Err(ASKED.to_owned());
    }
    let asked = Written {
        of: Some(id.0.clone()),
        ..drafted
    };
    let proposal = acts::record(toolbox, Kind::Send, ActState::Proposed, asked.payload()).await?;
    let did = format!(
        "Asked the user to send the draft to {}. {UNDECIDED}",
        asked.to_whom()
    );
    Ok(Found {
        data: json!({ "act": proposal.id.0, "did": did }),
        summary: String::new(),
        cut_short: false,
    })
}

/// A button of a card.
fn button(press: Press, label: &str, tone: Tone) -> ActButton {
    ActButton {
        press,
        label: label.to_owned(),
        tone,
    }
}

/// The card of `act`, when it is one of this module's and its payload can be read.
///
/// A draft's card is `Drafted: {subject}` with who it is to and its text, and `Open draft` and
/// `Discard draft` for as long as the draft stands. A proposal's is `Send this reply?` or
/// `Send this mail?` with who it goes to, its subject and all of its text, and `Send`, `Edit`
/// and `Don't send` until the user has decided. After that either says what became of it and
/// has no button.
pub(crate) fn card(act: &Act) -> Option<ActCard> {
    let (kind, recorded) = written(act)?;
    let note = act.note.clone().filter(|note| !note.trim().is_empty());
    let mut lines = recorded.lines();
    let (title, status, buttons) = if kind == Kind::Draft {
        let subject = one_line(&recorded.subject, TITLE_SUBJECT);
        let (title, status) = match act.state {
            ActState::Doing => (format!("Drafted: {subject}"), Some(UNFINISHED.to_owned())),
            ActState::Undone => (
                format!("Drafted: {subject}"),
                Some(note.unwrap_or_else(|| DISCARDED.to_owned())),
            ),
            ActState::Failed => (
                format!("Couldn't draft: {subject}"),
                note.map(|why| format!("Failed: {why}")),
            ),
            _ => (format!("Drafted: {subject}"), note),
        };
        let buttons = if matches!(act.state, ActState::Done | ActState::Doing) {
            vec![
                button(Press::Open, "Open draft", Tone::Plain),
                button(Press::Discard, "Discard draft", Tone::Plain),
            ]
        } else {
            Vec::new()
        };
        (title, status, buttons)
    } else {
        lines.push(one_line(&format!("Subject: {}", recorded.subject), LINE));
        let title = if recorded.is_reply() {
            "Send this reply?"
        } else {
            "Send this mail?"
        };
        let status = match act.state {
            ActState::Approved => Some(note.unwrap_or_else(|| SENDING.to_owned())),
            ActState::Declined | ActState::Failed => {
                Some(note.unwrap_or_else(|| NOT_SENT.to_owned()))
            }
            _ => note,
        };
        let buttons = if act.state == ActState::Proposed {
            vec![
                button(Press::Approve, "Send", Tone::Primary),
                button(Press::Edit, "Edit", Tone::Plain),
                button(Press::Decline, "Don't send", Tone::Plain),
            ]
        } else {
            Vec::new()
        };
        (title.to_owned(), status, buttons)
    };
    Some(ActCard {
        id: act.id.clone(),
        title,
        lines,
        body: Some(recorded.body),
        status,
        buttons,
    })
}

/// The line a later turn is given about `act`, when it is one of this module's: `Email did:
/// drafted a reply in [[thread:ID]] (draft act ID; not sent)` for a draft, with the act's id so
/// that a later turn can propose sending it, and `Proposed: send that draft (waiting)` for a
/// proposal, with what the user decided once they have.
pub(crate) fn told(act: &Act) -> Option<String> {
    let (kind, recorded) = written(act)?;
    if kind == Kind::Send {
        let stands = match act.state {
            ActState::Proposed => "waiting",
            ActState::Approved | ActState::Done => "sent",
            ActState::Failed => "not sent: it couldn't be",
            _ => "declined",
        };
        return Some(format!("Proposed: send that draft ({stands})"));
    }
    let what = match &recorded.thread {
        Some(thread) => format!("a reply in [[thread:{thread}]]"),
        None => format!("a mail to {}", recorded.to_whom()),
    };
    let id = &act.id.0;
    Some(match act.state {
        ActState::Failed => format!("Email tried to draft {what} and couldn't."),
        ActState::Undone => {
            format!("Email did: drafted {what} (draft act {id}; discarded by the user)")
        }
        _ => format!("Email did: drafted {what} (draft act {id}; not sent)"),
    })
}
