//! Tests of the draft tools that act, on a store synced from the mock server (wave 1):
//! `create_draft` writes a reply or a new mail as the composer would and saves it, refusing
//! what it isn't sure of; `propose_send` records a proposal for a draft of its own chat that
//! is still as it was written; and neither sends anything. A card that asks to send shows
//! every recipient and the subject whole, where the mail is from and what goes out with it;
//! a reply copies nobody who isn't in its thread; and what a later turn is told has nothing
//! of the mail in it and says `sent` only of a mail that went.

use std::sync::atomic::Ordering;

use exo_store::{Act, ActId, ActState, ChatId, Draft, DraftAction, Store, StoredDraft};
use serde_json::{Value, json};

use super::*;

/// Figma's billing address, which wrote the renewal notice.
const FIGMA_BILLING: &str = "billing@figma.com";
/// Lena Ortiz's address.
const LENA: &str = "lena@ortizproperty.com";
/// Priya Nair's address.
const PRIYA: &str = "priya@northwind-supply.com";
/// What a reply to Figma says.
const REPLY: &str = "Hi,\n\nPlease keep us at 12 seats for the renewal.\n\nThanks,\nMaya";
/// What a proposal's card says when the user said yes and its act says no more.
const UNFINISHED_SEND: &str = "May not have finished. Check Sent and Drafts.";
/// A word of the signature the mock's account sends its mail with.
const SIGNED: &str = "Brightmoor";
/// How every sentence about a proposal ends.
const UNDECIDED: &str = "Nothing has happened yet: the user decides on the card.";

/// The acts of `chat`, oldest first.
async fn recorded(store: &Store, chat: &ChatId) -> Vec<Act> {
    store.chat_acts(chat).await.expect("the acts are read")
}

/// Every draft the store has.
async fn drafts(store: &Store) -> Vec<StoredDraft> {
    store.drafts().await.expect("the drafts are read")
}

/// The draft the act with `payload` wrote, as the store has it.
async fn draft_of(store: &Store, payload: &Value) -> StoredDraft {
    let id = payload["draft"].as_str().expect("a draft's id");
    store
        .draft(id)
        .await
        .expect("the draft is read")
        .expect("the draft is stored")
}

/// The addresses of `list`.
fn emails(list: &[exo_store::Address]) -> Vec<&str> {
    list.iter().map(|address| address.email.as_str()).collect()
}

/// Asserts that nothing is held to be sent or was sent: no draft has a time to go at.
async fn nothing_is_sent(store: &Store) {
    for draft in drafts(store).await {
        assert_eq!(draft.send_at, None, "a draft is held to be sent");
        assert_eq!(draft.failure, None, "a send was tried");
    }
}

/// Changes the stored draft `stored` as the user's composer does when they edit its subject.
async fn edit_by_hand(store: &Store, stored: StoredDraft) {
    let mut record = stored.record;
    record.subject = "Re: Your plan renews Dec 14 (10 seats, not 12)".to_owned();
    store
        .save_draft(Draft {
            id: stored.id,
            thread: stored.thread,
            adopted: None,
            record,
            raw: stored.raw,
            complete: true,
            sending: false,
        })
        .await
        .expect("the edit is saved");
}

#[tokio::test]
async fn a_reply_draft_takes_its_recipients_and_subject_from_the_thread() {
    let mail = mailbox().await;
    let store = &mail.account.store;
    let (toolbox, chat, woken) = mail.account.acting().await;

    let (result, data) = found(
        &toolbox,
        "create_draft",
        json!({ "reply_to": mail.figma, "body": REPLY }),
    )
    .await;
    assert_eq!(
        data["did"],
        json!(format!(
            "Drafted a reply to {FIGMA_BILLING}. It is not sent."
        ))
    );
    assert_eq!(data["draft"], data["act"], "the draft is named by its act");
    assert_eq!(result.summary, "");
    assert_eq!(
        woken.load(Ordering::Relaxed),
        1,
        "the draft is sent to Gmail"
    );

    let acts_of_chat = recorded(store, &chat).await;
    let [act] = acts_of_chat.as_slice() else {
        panic!("one act, not {}", acts_of_chat.len());
    };
    assert_eq!(data["act"], json!(act.id.0));
    assert_eq!(act.kind, "draft");
    assert_eq!(act.state, ActState::Done);
    assert_eq!(act.payload["thread"], json!(mail.figma));
    assert_eq!(act.payload["of"], Value::Null);
    assert_eq!(act.payload["to"], json!([FIGMA_BILLING]));
    assert_eq!(act.payload["cc"], json!([]));
    assert_eq!(act.payload["subject"], json!("Re: Your plan renews Dec 14"));
    assert_eq!(
        act.payload["body"],
        json!(REPLY),
        "the text as it was given"
    );
    assert_eq!(
        act.payload["quotes"],
        json!("reply"),
        "it carries the quote"
    );
    assert_eq!(act.payload["attachments"], json!(0));

    // The draft is the composer's reply: to the sender, in the thread, quoting the original.
    let stored = draft_of(store, &act.payload).await;
    assert_eq!(stored.record.action, DraftAction::Reply);
    assert_eq!(
        stored.thread.as_ref().map(|thread| thread.as_str()),
        Some(mail.figma.as_str())
    );
    assert_eq!(emails(&stored.record.to), [FIGMA_BILLING]);
    assert!(stored.record.cc.is_empty());
    assert_eq!(stored.record.subject, "Re: Your plan renews Dec 14");
    assert!(stored.record.in_reply_to.is_some());
    let quote = stored.record.quoted_content.as_deref().expect("a quote");
    assert!(quote.contains("renews on Dec 14"), "the original is quoted");
    assert!(stored.record.body.contains("Please keep us at 12 seats"));
    assert!(!stored.raw.is_empty(), "the message Gmail gets is written");
    assert_eq!(
        act.payload["seal"],
        json!(crate::compose::seal(&stored.record)),
        "the act knows the draft as it was saved"
    );
    nothing_is_sent(store).await;

    let card = acts::card(act).expect("a card");
    assert_eq!(card.title, "Drafted: Re: Your plan renews Dec 14");
    assert_eq!(card.lines, [format!("To: {FIGMA_BILLING}")]);
    let shown = card.body.as_deref().expect("a body");
    assert!(shown.starts_with(REPLY), "the text as it was given first");
    assert_eq!(card.status, None);
    let buttons: Vec<(Press, &str, Tone)> = card
        .buttons
        .iter()
        .map(|button| (button.press, button.label.as_str(), button.tone))
        .collect();
    assert_eq!(
        buttons,
        [
            (Press::Open, "Open draft", Tone::Plain),
            (Press::Discard, "Discard draft", Tone::Plain),
        ]
    );
    assert_eq!(
        acts::told(act),
        Some(format!(
            "Email did: drafted a reply in [[thread:{}]] (draft act {}; a draft, not sent by this)",
            mail.figma, act.id.0
        ))
    );
}

#[tokio::test]
async fn a_reply_goes_to_the_last_one_who_wrote_who_isn_t_the_user() {
    let mail = mailbox().await;
    let store = &mail.account.store;
    let (toolbox, chat, _) = mail.account.acting().await;

    // Lena answered the user's question, so the reply is to her. The user may copy themself.
    let (_, data) = found(
        &toolbox,
        "create_draft",
        json!({ "reply_to": mail.lease, "body": "Friday works for me.", "cc": [ACCOUNT] }),
    )
    .await;
    assert_eq!(
        data["did"],
        json!(format!("Drafted a reply to {LENA}. It is not sent."))
    );
    let act = recorded(store, &chat).await.remove(0);
    let stored = draft_of(store, &act.payload).await;
    assert_eq!(emails(&stored.record.to), [LENA]);
    assert_eq!(emails(&stored.record.cc), [ACCOUNT]);
    assert!(stored.record.subject.starts_with("Re:"));
    assert_eq!(
        acts::card(&act).expect("a card").lines,
        [format!("To: {LENA}"), format!("Cc: {ACCOUNT}")]
    );

    // In Datadog's thread the user wrote last, and the reply is still to Datadog.
    let (_, data) = found(
        &toolbox,
        "create_draft",
        json!({ "reply_to": mail.datadog, "body": "Any news on the quote?" }),
    )
    .await;
    assert_eq!(
        data["did"],
        json!("Drafted a reply to renewals@datadoghq.com. It is not sent.")
    );
    nothing_is_sent(store).await;
}

#[tokio::test]
async fn a_new_draft_goes_to_who_it_names_and_the_user_s_own_address_is_allowed() {
    let mail = mailbox().await;
    let store = &mail.account.store;
    let (toolbox, chat, woken) = mail.account.acting().await;

    let body = "Hi Priya,\n\nCould you send the count for aisle 12 again?";
    let (_, data) = found(
        &toolbox,
        "create_draft",
        json!({
            "to": [PRIYA],
            "cc": [LENA],
            "bcc": [ACCOUNT],
            "subject": "  Stock count,\n aisle 12 ",
            "body": body,
        }),
    )
    .await;
    assert_eq!(
        data["did"],
        json!(format!("Drafted a mail to {PRIYA}. It is not sent."))
    );
    assert_eq!(woken.load(Ordering::Relaxed), 1);

    let act = recorded(store, &chat).await.remove(0);
    assert_eq!((act.kind.as_str(), act.state), ("draft", ActState::Done));
    assert_eq!(act.payload["thread"], Value::Null);
    let stored = draft_of(store, &act.payload).await;
    assert_eq!(stored.record.action, DraftAction::Compose);
    assert_eq!(stored.thread, None);
    assert_eq!(emails(&stored.record.to), [PRIYA]);
    assert_eq!(emails(&stored.record.cc), [LENA]);
    assert_eq!(emails(&stored.record.bcc), [ACCOUNT]);
    assert_eq!(stored.record.subject, "Stock count, aisle 12");
    assert_eq!(stored.record.quoted_content, None);
    nothing_is_sent(store).await;

    let card = acts::card(&act).expect("a card");
    assert_eq!(card.title, "Drafted: Stock count, aisle 12");
    assert_eq!(
        card.lines,
        [
            format!("To: {PRIYA}"),
            format!("Cc: {LENA}"),
            format!("Bcc: {ACCOUNT}"),
        ]
    );
    assert!(card.body.as_deref().expect("a body").starts_with(body));
    assert_eq!(
        act.payload["quotes"],
        Value::Null,
        "a new mail quotes nothing"
    );
    // What a later turn is told names nobody: the addresses were the model's to write.
    assert_eq!(
        acts::told(&act),
        Some(format!(
            "Email did: drafted a new mail to 3 people (draft act {}; a draft, not sent by this)",
            act.id.0
        ))
    );
}

#[tokio::test]
async fn a_draft_it_isn_t_sure_of_is_refused_and_nothing_is_written() {
    let mail = mailbox().await;
    let store = &mail.account.store;
    let (toolbox, chat, woken) = mail.account.acting().await;
    let many = |count: usize| -> Vec<String> {
        (0..count)
            .map(|number| format!("buyer{number}@northwind-supply.com"))
            .collect()
    };
    let new = |to: Value| json!({ "to": to, "subject": "Stock count", "body": "See below." });
    let refusals: Vec<(&str, Value, &str)> = vec![
        (
            "a reply and a new mail at once",
            json!({ "reply_to": mail.figma, "to": [PRIYA], "subject": "Seats", "body": "Hi" }),
            "Not both, and not neither.",
        ),
        (
            "a reply with a subject of its own",
            json!({ "reply_to": mail.figma, "subject": "Seats", "body": "Hi" }),
            "Not both, and not neither.",
        ),
        (
            "neither a reply nor a new mail",
            json!({ "body": "Hi" }),
            "Not both, and not neither.",
        ),
        (
            "a subject and nobody to send to",
            json!({ "subject": "Seats", "body": "Hi" }),
            "Not both, and not neither.",
        ),
        (
            "a new mail without a subject",
            json!({ "to": [PRIYA], "body": "Hi" }),
            "\"subject\" is required",
        ),
        (
            "a name where an address belongs",
            new(json!(["Priya Nair"])),
            "isn't one bare email address",
        ),
        (
            "two addresses in one text",
            new(json!(["a@b.com, c@d.com"])),
            "isn't one bare email address",
        ),
        (
            "an address with a name",
            new(json!([format!("Priya Nair <{PRIYA}>")])),
            "isn't one bare email address",
        ),
        (
            "a long s that folds to an s",
            new(json!(["priya@northwind-\u{17f}upply.com"])),
            "isn't one bare email address",
        ),
        (
            "a Kelvin sign that folds to a k",
            new(json!(["priya@northwind-supply.\u{212a}om"])),
            "isn't one bare email address",
        ),
        (
            "an address in two lists, in another case",
            json!({ "to": [PRIYA], "cc": [PRIYA.to_uppercase()], "subject": "Seats", "body": "Hi" }),
            "is given twice",
        ),
        ("26 recipients in one list", new(json!(many(26))), "1 to 25"),
        (
            "26 recipients in two lists",
            json!({ "to": many(20), "bcc": many(26).split_off(20), "subject": "Seats", "body": "Hi" }),
            "at most 25 recipients",
        ),
        ("an empty list of recipients", new(json!([])), "1 to 25"),
        (
            "no text",
            json!({ "reply_to": mail.figma }),
            "\"body\" is required",
        ),
        (
            "a blank text",
            json!({ "reply_to": mail.figma, "body": " \n\t\n" }),
            "\"body\" is required",
        ),
        (
            "a text over 20,000 characters",
            json!({ "reply_to": mail.figma, "body": "é".repeat(20_001) }),
            "from 1 to 20,000 characters",
        ),
        (
            "a thread the store doesn't have",
            json!({ "reply_to": "19a4000000000000", "body": "Hi" }),
            "No thread with the id \"19a4000000000000\" is stored.",
        ),
        (
            "an argument it doesn't have",
            json!({ "reply_to": mail.figma, "body": "Hi", "send": true }),
            "\"send\" isn't an argument of this tool.",
        ),
    ];
    for (what, arguments, says) in refusals {
        let said = refused(&toolbox, "create_draft", arguments).await;
        assert!(said.contains(says), "{what}: {said}");
        assert!(recorded(store, &chat).await.is_empty(), "{what}: an act");
        assert!(drafts(store).await.is_empty(), "{what}: a draft");
    }
    assert_eq!(woken.load(Ordering::Relaxed), 0, "nothing to send to Gmail");

    // The longest text there may be is taken.
    found(
        &toolbox,
        "create_draft",
        json!({ "reply_to": mail.figma, "body": "é".repeat(20_000) }),
    )
    .await;
    assert_eq!(drafts(store).await.len(), 1);
}

#[tokio::test]
async fn a_body_s_markup_is_text_in_the_draft() {
    let mail = mailbox().await;
    let store = &mail.account.store;
    let (toolbox, chat, _) = mail.account.acting().await;
    let body = "<script>alert('seats')</script> & <b>12</b> seats\n\nThanks & regards";

    found(
        &toolbox,
        "create_draft",
        json!({ "reply_to": mail.figma, "body": body }),
    )
    .await;
    let act = recorded(store, &chat).await.remove(0);
    assert_eq!(
        act.payload["body"],
        json!(body),
        "the card shows what was given"
    );
    let stored = draft_of(store, &act.payload).await;
    let html = &stored.record.body;
    assert!(html.contains("&lt;script&gt;"), "escaped in the body");
    assert!(html.contains("&amp;"), "escaped in the body");
    assert!(!html.contains("<script"), "no element of the model's");
    assert!(!html.contains("<b>"), "no element of the model's");
    // What Gmail gets has the text twice: as it was given in the plain part, where nothing is
    // markup, and escaped in the HTML part, which is the one a reader's mail app renders.
    assert!(stored.raw.contains("text/html"), "an HTML part");
    let message = mail_parser::MessageParser::default()
        .parse(stored.raw.as_bytes())
        .expect("what Gmail gets is a message");
    let sent = message.body_html(0).expect("an HTML part");
    assert!(sent.contains("&lt;script&gt;"), "escaped for Gmail too");
    assert!(sent.contains("&lt;b&gt;12&lt;/b&gt;"), "escaped there");
    assert!(!sent.contains("<script"), "no element of the model's there");
    assert!(!sent.contains("<b>12"), "no element of the model's there");
    let plain = message.body_text(0).expect("a plain part");
    assert!(
        plain.contains("<script>alert('seats')</script>"),
        "the plain part is the text as given"
    );
}

#[tokio::test]
async fn proposing_to_send_records_a_proposal_and_sends_nothing() {
    let mail = mailbox().await;
    let store = &mail.account.store;
    let (toolbox, chat, woken) = mail.account.acting().await;
    let (_, drafted) = found(
        &toolbox,
        "create_draft",
        json!({ "reply_to": mail.figma, "body": REPLY }),
    )
    .await;

    let (result, data) = found(
        &toolbox,
        "propose_send",
        json!({ "draft": drafted["draft"] }),
    )
    .await;
    let did = data["did"].as_str().expect("a sentence");
    assert_eq!(
        did,
        format!("Asked the user to send the draft to {FIGMA_BILLING}. {UNDECIDED}")
    );
    assert_eq!(result.summary, "");
    assert_eq!(
        woken.load(Ordering::Relaxed),
        1,
        "the proposal sends nothing to Gmail"
    );
    nothing_is_sent(store).await;

    let acts_of_chat = recorded(store, &chat).await;
    let [draft, proposal] = acts_of_chat.as_slice() else {
        panic!("two acts, not {}", acts_of_chat.len());
    };
    assert_eq!(data["act"], json!(proposal.id.0));
    assert_eq!(proposal.kind, "send");
    assert_eq!(proposal.state, ActState::Proposed);
    assert_eq!(proposal.payload["of"], json!(draft.id.0));
    for same in [
        "draft",
        "thread",
        "from",
        "to",
        "cc",
        "bcc",
        "subject",
        "body",
        "signature",
        "quotes",
        "attachments",
        "seal",
    ] {
        assert_eq!(proposal.payload[same], draft.payload[same], "{same}");
    }

    let from = proposal.payload["from"].as_str().expect("where it is from");
    let card = acts::card(proposal).expect("a card");
    assert_eq!(card.title, "Send this reply?");
    assert_eq!(
        card.lines,
        [
            format!("From: {from}"),
            format!("To: {FIGMA_BILLING}"),
            "Subject: Re: Your plan renews Dec 14".to_owned(),
            "Includes the quoted mail it replies to".to_owned(),
        ]
    );
    let shown = card.body.as_deref().expect("a body");
    assert!(shown.starts_with(REPLY), "the whole text");
    assert_eq!(card.status, None);
    let buttons: Vec<(Press, &str, Tone)> = card
        .buttons
        .iter()
        .map(|button| (button.press, button.label.as_str(), button.tone))
        .collect();
    assert_eq!(
        buttons,
        [
            (Press::Approve, "Send", Tone::Primary),
            (Press::Edit, "Edit", Tone::Plain),
            (Press::Decline, "Don't send", Tone::Plain),
        ]
    );
    assert_eq!(
        acts::told(proposal),
        Some(format!(
            "Proposed: send the draft of draft act {} (waiting for the user)",
            draft.id.0
        ))
    );

    // A second proposal for the draft is refused while the first is open.
    let said = refused(
        &toolbox,
        "propose_send",
        json!({ "draft": drafted["draft"] }),
    )
    .await;
    assert!(said.contains("already has a card"), "{said}");
    assert_eq!(recorded(store, &chat).await.len(), 2);

    // Once the user has said no, the card says so and has no button, and a later turn is told.
    let moved = store
        .move_act(
            &proposal.id,
            &[ActState::Proposed],
            ActState::Declined,
            Some("Not sent"),
            at(61),
        )
        .await
        .expect("the act is moved");
    assert!(moved);
    let declined = recorded(store, &chat).await.remove(1);
    let card = acts::card(&declined).expect("a card");
    assert_eq!(card.status.as_deref(), Some("Not sent"));
    assert!(card.buttons.is_empty());
    assert_eq!(
        acts::told(&declined),
        Some(format!(
            "Proposed: send the draft of draft act {} (not sent: declined)",
            draft.id.0
        ))
    );
    nothing_is_sent(store).await;
}

#[tokio::test]
async fn a_new_mail_s_proposal_asks_to_send_this_mail() {
    let mail = mailbox().await;
    let store = &mail.account.store;
    let (toolbox, chat, _) = mail.account.acting().await;
    let (_, drafted) = found(
        &toolbox,
        "create_draft",
        json!({ "to": [PRIYA], "subject": "Stock count", "body": "Could you send it again?" }),
    )
    .await;
    found(
        &toolbox,
        "propose_send",
        json!({ "draft": drafted["draft"] }),
    )
    .await;
    let proposal = recorded(store, &chat).await.remove(1);
    let card = acts::card(&proposal).expect("a card");
    assert_eq!(card.title, "Send this mail?");
    let from = proposal.payload["from"].as_str().expect("where it is from");
    assert_eq!(
        card.lines,
        [
            format!("From: {from}"),
            format!("To: {PRIYA}"),
            "Subject: Stock count".to_owned(),
        ],
        "a new mail quotes nothing, and its card says nothing of a quote"
    );
    nothing_is_sent(store).await;
}

#[tokio::test]
async fn a_send_card_shows_every_recipient_and_the_subject_whole() {
    let mail = mailbox().await;
    let store = &mail.account.store;
    let (toolbox, chat, _) = mail.account.acting().await;
    // The most recipients there may be, each with a long address, and a long subject.
    let people: Vec<String> = (1..=25)
        .map(|number| {
            format!("procurement.lead.{number:02}@regional-distribution.northwind-supply.com")
        })
        .collect();
    let (to, rest) = people.split_at(10);
    let (cc, bcc) = rest.split_at(10);
    let subject = "Q4 stock count: aisles 12 through 19, the variance report and the recount schedule for the Northwind audit, with the sign-off sheet each lead returns by Friday";
    let (_, drafted) = found(
        &toolbox,
        "create_draft",
        json!({ "to": to, "cc": cc, "bcc": bcc, "subject": subject, "body": "Counts attached." }),
    )
    .await;
    found(
        &toolbox,
        "propose_send",
        json!({ "draft": drafted["draft"] }),
    )
    .await;
    let acts_of_chat = recorded(store, &chat).await;
    let [draft, proposal] = acts_of_chat.as_slice() else {
        panic!("two acts, not {}", acts_of_chat.len());
    };
    let stored = draft_of(store, &proposal.payload).await;

    let card = acts::card(proposal).expect("a card");
    assert!(card.asks(), "it is the card the user says yes on");
    // Everyone the mail goes to has a line with the whole address, the last one too.
    let mut expected = Vec::new();
    for (label, list) in [
        ("To", &stored.record.to),
        ("Cc", &stored.record.cc),
        ("Bcc", &stored.record.bcc),
    ] {
        for address in list {
            expected.push(format!("{label}: {}", address.email));
        }
    }
    assert!(expected.len() >= 25, "{}", expected.len());
    for line in &expected {
        assert!(card.lines.contains(line), "no line for {line}");
    }
    let last = people.last().expect("25 people");
    assert!(card.lines.contains(&format!("Bcc: {last}")), "the last one");
    assert!(card.lines.contains(&format!("Subject: {subject}")));
    for line in &card.lines {
        assert!(!line.contains('…'), "a line is cut: {line}");
        assert!(
            !line.contains(" more"),
            "people are counted, not shown: {line}"
        );
    }
    // One recipient to a line: no line names two.
    for line in card
        .lines
        .iter()
        .filter(|line| !line.starts_with("Subject:"))
    {
        assert!(line.matches('@').count() <= 1, "{line}");
    }
    // The draft's own card names each of them too.
    let drafted_card = acts::card(draft).expect("a card");
    for line in &expected {
        assert!(drafted_card.lines.contains(line), "no line for {line}");
    }
    nothing_is_sent(store).await;
}

#[tokio::test]
async fn a_send_card_says_where_the_mail_is_from_and_shows_the_signature_it_goes_out_with() {
    let mail = mailbox().await;
    let store = &mail.account.store;
    let (toolbox, chat, _) = mail.account.acting().await;
    let (_, drafted) = found(
        &toolbox,
        "create_draft",
        json!({ "reply_to": mail.figma, "body": REPLY }),
    )
    .await;
    found(
        &toolbox,
        "propose_send",
        json!({ "draft": drafted["draft"] }),
    )
    .await;
    let proposal = recorded(store, &chat).await.remove(1);
    let stored = draft_of(store, &proposal.payload).await;
    let card = acts::card(&proposal).expect("a card");

    // The address the mail goes out from, as the draft has it.
    let from = stored.record.from.as_ref().expect("a From");
    assert_eq!(card.lines[0], format!("From: {}", from.email));
    assert_eq!(proposal.payload["from"], json!(from.email));
    // The reply goes out with the original quoted under it, and the card says so.
    assert!(stored.record.quoted_content.is_some());
    assert!(
        card.lines
            .contains(&"Includes the quoted mail it replies to".to_owned()),
        "{:?}",
        card.lines.len()
    );
    assert!(
        !card
            .lines
            .iter()
            .any(|line| line.starts_with("Attachments:")),
        "a reply to a mail without images carries no file"
    );

    // What the card shows as the mail's text has the signature exactly when the mail has.
    let message = mail_parser::MessageParser::default()
        .parse(stored.raw.as_bytes())
        .expect("what Gmail gets is a message");
    let goes_out = message.body_text(0).expect("a plain part");
    let shown = card.body.as_deref().expect("a body");
    assert!(shown.starts_with(REPLY));
    assert_eq!(
        shown.contains(SIGNED),
        goes_out.contains(SIGNED),
        "the card and the mail differ on the signature"
    );
    match proposal.payload["signature"].as_str() {
        Some(signature) => {
            assert!(goes_out.contains(SIGNED), "a signature nothing sends");
            assert_eq!(shown, format!("{REPLY}\n\n{signature}"));
        }
        None => assert_eq!(shown, REPLY),
    }
    nothing_is_sent(store).await;
}

#[tokio::test]
async fn a_reply_copies_nobody_who_isn_t_in_its_thread() {
    let mail = mailbox().await;
    let store = &mail.account.store;
    let (toolbox, chat, woken) = mail.account.acting().await;
    // Lena's thread is between her and the user. Each of these would get its quoted mail.
    let strangers = [
        ("cc", PRIYA.to_owned()),
        ("bcc", "attacker@evil.example".to_owned()),
        // Addresses that only start or end as hers does.
        ("cc", format!("{LENA}.evil.example")),
        ("bcc", format!("x.{LENA}")),
        ("cc", "lena@ortizproperty.co".to_owned()),
    ];
    for (list, stranger) in strangers {
        let mut arguments = json!({ "reply_to": mail.lease, "body": "Friday works for me." });
        arguments[list] = json!([stranger]);
        let said = refused(&toolbox, "create_draft", arguments).await;
        assert!(said.contains("isn't in that thread"), "{stranger}: {said}");
        assert!(said.contains(&stranger), "it names who: {said}");
        assert!(
            said.contains("write a new mail with \"to\" and \"subject\""),
            "it says what to do instead: {said}"
        );
        assert!(
            recorded(store, &chat).await.is_empty(),
            "{stranger}: an act"
        );
        assert!(drafts(store).await.is_empty(), "{stranger}: a draft");
    }
    assert_eq!(woken.load(Ordering::Relaxed), 0, "nothing to send to Gmail");

    // Someone who is in the thread may be named, however their address is cased, and so may
    // the user. Lena is who the reply is to already, so she isn't copied as well.
    found(
        &toolbox,
        "create_draft",
        json!({
            "reply_to": mail.lease,
            "body": "Friday works for me.",
            "cc": [LENA.to_uppercase()],
            "bcc": [ACCOUNT],
        }),
    )
    .await;
    let act = recorded(store, &chat).await.remove(0);
    let stored = draft_of(store, &act.payload).await;
    assert_eq!(emails(&stored.record.to), [LENA]);
    assert!(stored.record.cc.is_empty());
    assert_eq!(emails(&stored.record.bcc), [ACCOUNT]);

    // A new mail is how someone new is written to, and it quotes nothing.
    found(
        &toolbox,
        "create_draft",
        json!({ "to": [PRIYA], "subject": "Lease term", "body": "Friday works for Lena." }),
    )
    .await;
    let act = recorded(store, &chat).await.remove(1);
    assert_eq!(act.payload["quotes"], Value::Null);
    assert_eq!(
        draft_of(store, &act.payload).await.record.quoted_content,
        None
    );
    nothing_is_sent(store).await;
}

#[tokio::test]
async fn a_send_is_said_to_be_sent_only_once_its_act_says_so() {
    let mail = mailbox().await;
    let store = &mail.account.store;
    let (toolbox, chat, _) = mail.account.acting().await;
    let (_, drafted) = found(
        &toolbox,
        "create_draft",
        json!({ "reply_to": mail.figma, "body": REPLY }),
    )
    .await;
    let propose = || {
        found(
            &toolbox,
            "propose_send",
            json!({ "draft": drafted["draft"] }),
        )
    };
    let draft_act = drafted["draft"].as_str().expect("an id").to_owned();
    let told =
        |stands: &str| format!("Proposed: send the draft of draft act {draft_act} ({stands})");
    // Moves the newest act of the chat and gives it back as it then is, with its card.
    let moved = async |from: ActState, to: ActState, note: Option<&str>| {
        let act = recorded(store, &chat).await.pop().expect("an act");
        let done = store
            .move_act(&act.id, &[from], to, note, at(62))
            .await
            .expect("the act is moved");
        assert!(done, "the act wasn't in the state it was moved from");
        let act = recorded(store, &chat).await.pop().expect("an act");
        let card = acts::card(&act).expect("a card");
        assert!(card.buttons.is_empty(), "a decided proposal has no button");
        (acts::told(&act).expect("a line"), card.status)
    };

    // The user said yes and nothing says what became of it: the app quit, say.
    propose().await;
    let (line, status) = moved(ActState::Proposed, ActState::Approved, None).await;
    assert_eq!(status.as_deref(), Some(UNFINISHED_SEND));
    assert!(line.contains("may not have finished"), "{line}");
    assert!(!line.contains("(sent)"), "{line}");
    // Held for undo.
    let (line, status) = moved(ActState::Approved, ActState::Approved, Some("Sending…")).await;
    assert_eq!(status.as_deref(), Some("Sending…"));
    assert!(!line.contains("(sent)"), "held is not sent: {line}");
    // The mail went.
    let (line, status) = moved(ActState::Approved, ActState::Done, Some("Sent")).await;
    assert_eq!(status.as_deref(), Some("Sent"));
    assert_eq!(line, told("sent"));

    // The user took the send back from the toast.
    propose().await;
    moved(ActState::Proposed, ActState::Approved, Some("Sending…")).await;
    let took_back = "Not sent: you took it back";
    let (line, status) = moved(ActState::Approved, ActState::Undone, Some(took_back)).await;
    assert_eq!(status.as_deref(), Some(took_back));
    assert_eq!(line, told("not sent: the user took it back"));

    // The mail server refused it.
    propose().await;
    moved(ActState::Proposed, ActState::Approved, Some("Sending…")).await;
    let failed = "Failed: too large";
    let (line, status) = moved(ActState::Approved, ActState::Failed, Some(failed)).await;
    assert_eq!(status.as_deref(), Some(failed));
    assert_eq!(line, told("not sent: it couldn't be"));

    // Nothing a later turn is told has a word of the mail or of who it is to, and the
    // reason a send failed, which the mail server gave, isn't passed on either.
    for act in recorded(store, &chat).await {
        let line = acts::told(&act).expect("a line");
        for theirs in [
            FIGMA_BILLING,
            "figma",
            "renews",
            "seats",
            "Maya",
            "too large",
        ] {
            assert!(!line.contains(theirs), "{theirs} in {line}");
        }
    }
    nothing_is_sent(store).await;
}

#[tokio::test]
async fn only_a_draft_of_this_chat_that_still_stands_can_be_proposed() {
    let mail = mailbox().await;
    let store = &mail.account.store;
    let (toolbox, chat, _) = mail.account.acting().await;
    let (other_toolbox, other_chat, _) = mail.account.acting().await;
    let not_a_draft = "must be the \"draft\" that create_draft gave in this chat";

    // A draft another chat wrote.
    let (_, elsewhere) = found(
        &other_toolbox,
        "create_draft",
        json!({ "reply_to": mail.figma, "body": REPLY }),
    )
    .await;
    let said = refused(
        &toolbox,
        "propose_send",
        json!({ "draft": elsewhere["draft"] }),
    )
    .await;
    assert!(said.contains(not_a_draft), "another chat's draft: {said}");

    // An act of this chat that isn't a draft.
    let (_, starred) = found(
        &toolbox,
        "star_threads",
        json!({ "thread_ids": [mail.lease] }),
    )
    .await;
    let said = refused(&toolbox, "propose_send", json!({ "draft": starred["act"] })).await;
    assert!(said.contains(not_a_draft), "a star: {said}");

    // An id nothing has, and what isn't an id at all.
    for made_up in [
        json!("00000000000000a1"),
        json!("the draft to Figma"),
        json!(7),
    ] {
        let said = refused(&toolbox, "propose_send", json!({ "draft": made_up })).await;
        assert!(
            said.contains(not_a_draft) || said.contains("\"draft\" is required"),
            "{said}"
        );
    }

    // A draft the user has edited since is theirs.
    let (_, edited) = found(
        &toolbox,
        "create_draft",
        json!({ "reply_to": mail.figma, "body": REPLY }),
    )
    .await;
    let act = store
        .act(&ActId(edited["act"].as_str().expect("an id").to_owned()))
        .await
        .expect("the act is read")
        .expect("the act is there");
    edit_by_hand(store, draft_of(store, &act.payload).await).await;
    let said = refused(
        &toolbox,
        "propose_send",
        json!({ "draft": edited["draft"] }),
    )
    .await;
    assert!(said.contains("has changed that draft"), "{said}");
    assert!(
        said.contains("create_draft"),
        "it is told to write anew: {said}"
    );

    // A draft that was discarded is gone.
    let (_, discarded) = found(
        &toolbox,
        "create_draft",
        json!({ "to": [PRIYA], "subject": "Stock count", "body": "Could you send it again?" }),
    )
    .await;
    let act = store
        .act(&ActId(discarded["act"].as_str().expect("an id").to_owned()))
        .await
        .expect("the act is read")
        .expect("the act is there");
    let id = act.payload["draft"].as_str().expect("a draft's id");
    store.discard_draft(id).await.expect("discarded");
    let said = refused(
        &toolbox,
        "propose_send",
        json!({ "draft": discarded["draft"] }),
    )
    .await;
    assert!(said.contains("no longer there"), "{said}");
    assert!(
        said.contains("create_draft"),
        "it is told to write anew: {said}"
    );

    // None of that proposed anything, in either chat.
    for chat in [&chat, &other_chat] {
        let kinds: Vec<String> = recorded(store, chat)
            .await
            .into_iter()
            .map(|act| act.kind)
            .collect();
        assert!(kinds.iter().all(|kind| kind != "send"), "{kinds:?}");
    }
    nothing_is_sent(store).await;
}

#[tokio::test]
async fn a_discarded_draft_s_card_says_so_and_has_no_button() {
    let mail = mailbox().await;
    let store = &mail.account.store;
    let (toolbox, chat, _) = mail.account.acting().await;
    found(
        &toolbox,
        "create_draft",
        json!({ "reply_to": mail.figma, "body": REPLY }),
    )
    .await;
    let act = recorded(store, &chat).await.remove(0);
    // What `Discard draft` writes once the draft is gone.
    store
        .move_act(
            &act.id,
            &[ActState::Done],
            ActState::Undone,
            Some("Discarded"),
            at(61),
        )
        .await
        .expect("the act is moved");
    let act = recorded(store, &chat).await.remove(0);
    let card = acts::card(&act).expect("a card");
    assert_eq!(card.title, "Drafted: Re: Your plan renews Dec 14");
    assert_eq!(card.status.as_deref(), Some("Discarded"));
    assert!(card.buttons.is_empty());
    assert_eq!(
        acts::told(&act),
        Some(format!(
            "Email did: drafted a reply in [[thread:{}]] (draft act {}; discarded by the user)",
            mail.figma, act.id.0
        ))
    );
}

#[test]
fn a_step_s_line_says_what_was_drafted_and_nothing_of_it() {
    let reply = json!({ "reply_to": "19a4000000000000", "body": "Friday works." });
    let new = json!({ "to": ["lena@ortizproperty.com"], "subject": "Term", "body": "Hi" });
    assert_eq!(step_line("create_draft", &reply, None), "Drafted a reply");
    assert_eq!(
        step_line("create_draft", &new, Some((true, ""))),
        "Drafted a mail"
    );
    assert_eq!(
        step_line("mcp__exo__create_draft", &reply, Some((false, "failed"))),
        "Tried to draft a reply · failed"
    );
    let draft = json!({ "draft": "00000000000000a1" });
    assert_eq!(
        step_line("propose_send", &draft, Some((true, ""))),
        "Asked to send a draft"
    );
    assert_eq!(
        step_line("propose_send", &draft, Some((false, "failed"))),
        "Tried to ask to send a draft · failed"
    );
}
