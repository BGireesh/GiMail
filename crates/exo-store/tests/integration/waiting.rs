//! Who is waiting on whom: the mail the user hasn't answered, and the mail of theirs nobody has
//! answered.

use crate::support;

use exo_store::{
    Address, Draft, DraftAction, DraftRecord, ListId, Mutation, ThreadId, Waiting, WaitingPage,
    WaitingQuery,
};
use jiff::{SignedDuration, Timestamp};
use serde_json::json;
use support::{ACCOUNT, Harness};

/// `minutes` after the mock's morning, two hours on: later than all the mail the mock starts
/// with.
fn at(minutes: i64) -> Timestamp {
    support::now()
        .checked_add(SignedDuration::from_mins(120 + minutes))
        .expect("a time")
}

/// Delivers `message` at [`at`]`(minutes)`, and returns its thread.
async fn deliver(harness: &Harness, minutes: i64, message: serde_json::Value) -> ThreadId {
    harness
        .admin(
            reqwest::Method::POST,
            "/__mock/clock",
            json!({ "now": at(minutes).to_string() }),
        )
        .await;
    let delivered = harness.deliver(message).await;
    ThreadId::new(delivered.thread_id.expect("a thread"))
}

/// The threads the tests here deliver.
struct Mail {
    harness: Harness,
    /// Figma's `Your plan renews Dec 14`, which the user hasn't answered.
    figma: ThreadId,
}

/// A synced store, then: (a) Figma's renewal notice; (b) Datadog's quote, which the user
/// answered; (c) the user's question about the lease, which Lena Ortiz answered; (d) a
/// newsletter; (e) a notification from a no-reply sender. Each is a minute after the one before.
async fn mail() -> Mail {
    let harness = Harness::synced().await;
    let figma = deliver(
        &harness,
        0,
        json!({
            "from": "Figma <billing@figma.com>",
            "subject": "Your plan renews Dec 14",
            "text": "Your Professional plan renews on Dec 14 for $180. Reply to this email if you'd like to change seats first.",
        }),
    )
    .await;
    let datadog = deliver(
        &harness,
        1,
        json!({
            "from": "Datadog Renewals <renewals@datadoghq.com>",
            "subject": "Renewal quote attached",
            "text": "Hi Maya, the quote for next year's renewal is attached. Can you confirm the host count?",
        }),
    )
    .await;
    deliver(
        &harness,
        2,
        json!({
            "from": format!("Maya Okafor <{ACCOUNT}>"),
            "to": ["Datadog Renewals <renewals@datadoghq.com>"],
            "threadId": datadog.as_str(),
            "text": "We're at 42 hosts. Could you send the quote again with that count?",
            "labelIds": ["SENT"],
        }),
    )
    .await;
    let lease = deliver(
        &harness,
        3,
        json!({
            "from": format!("Maya Okafor <{ACCOUNT}>"),
            "to": ["Lena Ortiz <lena@ortizproperty.com>"],
            "subject": "lease renewal",
            "text": "Hi Lena, is the office lease up for renewal in January?",
            "labelIds": ["SENT"],
        }),
    )
    .await;
    deliver(
        &harness,
        4,
        json!({
            "from": "Lena Ortiz <lena@ortizproperty.com>",
            "threadId": lease.as_str(),
            "text": "It is. Can you confirm the new term by Friday?",
        }),
    )
    .await;
    let weekly = gmail::mime::Email {
        from: Some(gmail::mime::Mailbox::new(
            "The Brightmoor Weekly",
            "news@brightmoor.co",
        )),
        to: vec![gmail::mime::Mailbox::new("Maya Okafor", ACCOUNT)],
        subject: "This week at Brightmoor".into(),
        text: Some("Renewal season: what the facilities team is planning for January.".into()),
        headers: vec![(
            "List-Unsubscribe".into(),
            "<https://brightmoor.co/weekly/unsubscribe>".into(),
        )],
        ..gmail::mime::Email::default()
    };
    deliver(
        &harness,
        5,
        json!({ "raw": gmail::wire::encode_base64url(&weekly.to_rfc822()) }),
    )
    .await;
    deliver(
        &harness,
        6,
        json!({
            "from": "GitHub <noreply@github.com>",
            "subject": "[brightmoor/atlas] Renew the staging certificate (#482)",
            "text": "priya-raman requested your review on this pull request.",
        }),
    )
    .await;
    harness.sync_all().await;
    Mail { harness, figma }
}

/// What to ask for: the mail delivered here and nothing the mock started with.
fn query(who: Waiting) -> WaitingQuery {
    WaitingQuery {
        who,
        since: at(-60),
        limit: 25,
        include_bulk: false,
        include_done: false,
    }
}

async fn waiting(harness: &Harness, query: WaitingQuery) -> WaitingPage {
    harness.store.waiting(query).await.expect("looks")
}

fn subjects(page: &WaitingPage) -> Vec<&str> {
    page.threads
        .iter()
        .map(|thread| thread.subject.as_str())
        .collect()
}

#[tokio::test]
async fn mail_i_have_not_answered_waits_on_me() {
    let Mail { harness, figma } = mail().await;
    let page = waiting(&harness, query(Waiting::OnMe)).await;
    assert_eq!(
        subjects(&page),
        ["Re: lease renewal", "Your plan renews Dec 14"],
        "the newest first"
    );
    assert!(!page.more, "that is all of it");
    assert_eq!(page.since, at(-60), "all the mail asked about is stored");

    let lena = &page.threads[0];
    let from = lena.last_from.as_ref().expect("a sender");
    assert_eq!(
        (from.name.as_deref(), from.email.as_str(), from.is_me),
        (Some("Lena Ortiz"), "lena@ortizproperty.com", false)
    );
    assert_eq!(lena.messages, 2, "the question and her answer");
    assert!(lena.unread);
    assert!(
        lena.snippet.contains("confirm the new term by Friday"),
        "the start of her answer: {}",
        lena.snippet.len()
    );
    assert!(
        (at(4)..at(5)).contains(&lena.last_date),
        "when she answered: {}",
        lena.last_date
    );
    assert_eq!(page.threads[1].id, figma);
    assert_eq!(page.threads[1].messages, 1);
}

#[tokio::test]
async fn newsletters_and_no_reply_senders_wait_on_nobody() {
    let Mail { harness, .. } = mail().await;
    let page = waiting(&harness, query(Waiting::OnMe)).await;
    for bulk in ["This week at Brightmoor", "[brightmoor/atlas]"] {
        assert!(
            !subjects(&page)
                .iter()
                .any(|subject| subject.starts_with(bulk)),
            "{bulk} needs no answer: {:?}",
            subjects(&page)
        );
    }

    let page = waiting(
        &harness,
        WaitingQuery {
            include_bulk: true,
            ..query(Waiting::OnMe)
        },
    )
    .await;
    assert_eq!(
        subjects(&page),
        [
            "[brightmoor/atlas] Renew the staging certificate (#482)",
            "This week at Brightmoor",
            "Re: lease renewal",
            "Your plan renews Dec 14"
        ],
        "they are there for the asking"
    );
    // Nobody waits on the user for mail the user sent, however it is asked.
    assert!(
        !subjects(&page)
            .iter()
            .any(|subject| subject.contains("Renewal quote")),
        "{:?}",
        subjects(&page)
    );
}

#[tokio::test]
async fn mail_i_wrote_last_waits_on_them() {
    let Mail { harness, .. } = mail().await;
    let page = waiting(&harness, query(Waiting::OnThem)).await;
    assert_eq!(subjects(&page), ["Re: Renewal quote attached"]);
    assert!(!page.more);
    let thread = &page.threads[0];
    let from = thread.last_from.as_ref().expect("a sender");
    assert_eq!((from.email.as_str(), from.is_me), (ACCOUNT, true));
    assert_eq!(thread.messages, 2, "their quote and the user's answer");
    assert!(
        (at(2)..at(3)).contains(&thread.last_date),
        "when the user answered: {}",
        thread.last_date
    );
    assert!(
        thread.snippet.contains("42 hosts"),
        "the start of the user's answer: {}",
        thread.snippet.len()
    );
}

#[tokio::test]
async fn a_thread_marked_done_stops_waiting_on_me() {
    let Mail { harness, figma } = mail().await;
    harness
        .store
        .apply(std::slice::from_ref(&figma), Mutation::MarkDone)
        .await
        .expect("marks it done");

    let page = waiting(&harness, query(Waiting::OnMe)).await;
    assert_eq!(subjects(&page), ["Re: lease renewal"]);

    let page = waiting(
        &harness,
        WaitingQuery {
            include_done: true,
            ..query(Waiting::OnMe)
        },
    )
    .await;
    assert_eq!(
        subjects(&page),
        ["Re: lease renewal", "Your plan renews Dec 14"],
        "it is there for the asking"
    );
}

#[tokio::test]
async fn waiting_goes_no_further_back_than_asked() {
    let Mail { harness, .. } = mail().await;
    // Figma wrote in the first minute, and Lena in the fifth.
    let page = waiting(
        &harness,
        WaitingQuery {
            since: at(1),
            ..query(Waiting::OnMe)
        },
    )
    .await;
    assert_eq!(subjects(&page), ["Re: lease renewal"]);
    assert_eq!(page.since, at(1));
    assert!(!page.more);

    // The user answered Datadog in the third minute.
    let page = waiting(
        &harness,
        WaitingQuery {
            since: at(3),
            ..query(Waiting::OnThem)
        },
    )
    .await;
    assert!(page.threads.is_empty(), "{:?}", subjects(&page));
}

#[tokio::test]
async fn a_full_page_says_there_is_more() {
    let Mail { harness, .. } = mail().await;
    let page = waiting(
        &harness,
        WaitingQuery {
            limit: 1,
            ..query(Waiting::OnMe)
        },
    )
    .await;
    assert_eq!(subjects(&page), ["Re: lease renewal"]);
    assert!(page.more, "Figma's is left out");

    let page = waiting(
        &harness,
        WaitingQuery {
            limit: 2,
            ..query(Waiting::OnMe)
        },
    )
    .await;
    assert_eq!(page.threads.len(), 2);
    assert!(!page.more, "a page just big enough holds everything");
}

#[tokio::test]
async fn a_store_with_no_mail_yet_says_it_looked_at_none() {
    let harness = Harness::start().await;
    for who in [Waiting::OnMe, Waiting::OnThem] {
        let page = waiting(&harness, query(who)).await;
        assert!(page.threads.is_empty());
        assert!(page.more, "there may be mail it hasn't got yet");
        assert!(
            page.since >= at(-60),
            "it looked no further back than asked: {}",
            page.since
        );
    }
}

/// What to ask for when nothing is to be left out for being a newsletter or done.
fn query_for_all(who: Waiting) -> WaitingQuery {
    WaitingQuery {
        include_bulk: true,
        include_done: true,
        ..query(who)
    }
}

/// A reply to `thread`'s last message, saying `body` to `to`, as compose saves it before it is
/// sent.
async fn reply_draft(harness: &Harness, thread: &ThreadId, to: Address, body: &str) -> Draft {
    let detail = harness
        .store
        .thread(thread)
        .await
        .expect("reads")
        .expect("stored");
    let last = detail
        .messages
        .iter()
        .rev()
        .find(|message| !message.is_draft())
        .expect("a message");
    let from = Address::new("Maya Okafor", ACCOUNT);
    let subject = gmail::mime::reply_subject(&detail.subject);
    let references: Vec<String> = last
        .references
        .iter()
        .cloned()
        .chain(last.rfc822_id.clone())
        .collect();
    let email = gmail::mime::Email {
        from: Some(from.clone()),
        to: vec![to.clone()],
        subject: subject.clone(),
        html: Some(format!("<div>{body}</div>")),
        text: Some(body.into()),
        message_id: Some("seats.reply@exo".into()),
        in_reply_to: last.rfc822_id.clone(),
        references: references.clone(),
        ..gmail::mime::Email::default()
    };
    Draft {
        id: "draft00000000000017".into(),
        thread: Some(thread.clone()),
        adopted: None,
        record: DraftRecord {
            action: DraftAction::Reply,
            from: Some(from),
            to: vec![to],
            cc: Vec::new(),
            bcc: Vec::new(),
            subject,
            body: body.into(),
            quoted_content: None,
            quoted_inlined: false,
            in_reply_to: Some(last.id.clone()),
            in_reply_to_rfc822: last.rfc822_id.clone(),
            references,
            rfc822_id: "seats.reply@exo".into(),
            fingerprint: String::new(),
            attachments: Vec::new(),
            send_later: None,
            reminder: None,
        },
        raw: String::from_utf8(email.to_rfc822()).expect("MIME is ASCII"),
        complete: true,
        sending: false,
    }
}

#[tokio::test]
async fn a_reply_i_drafted_and_never_sent_leaves_the_thread_waiting_on_me() {
    let Mail { harness, figma } = mail().await;
    let draft = reply_draft(
        &harness,
        &figma,
        Address::new("Figma", "billing@figma.com"),
        "Please drop us to 12 seats before the renewal.",
    )
    .await;
    harness.store.save_draft(draft).await.expect("saves");
    harness.store.push_drafts().await.expect("pushes");
    let row = harness
        .summary(&ListId::Inbox, &figma)
        .await
        .expect("still in the inbox");
    assert_eq!(row.drafts, 1, "the thread has the draft now");

    let page = waiting(&harness, query(Waiting::OnMe)).await;
    assert_eq!(
        subjects(&page),
        ["Re: lease renewal", "Your plan renews Dec 14"],
        "Figma is still waiting, by its own message"
    );
    let thread = &page.threads[1];
    assert_eq!(thread.id, figma);
    assert_eq!(thread.messages, 1, "the draft isn't counted");
    assert_eq!(
        thread.last_from.as_ref().map(|from| from.email.as_str()),
        Some("billing@figma.com")
    );
    assert!(
        (at(0)..at(1)).contains(&thread.last_date),
        "when Figma wrote, not when the draft was saved: {}",
        thread.last_date
    );

    // A reply that wasn't sent leaves nobody waiting on Figma.
    let page = waiting(&harness, query(Waiting::OnThem)).await;
    assert_eq!(subjects(&page), ["Re: Renewal quote attached"]);
}

#[tokio::test]
async fn mail_in_trash_or_spam_waits_on_nobody() {
    let Mail { harness, .. } = mail().await;
    let dock = deliver(
        &harness,
        7,
        json!({
            "from": "Hana Sato <hana@northwindfreight.com>",
            "subject": "Dock schedule for January",
            "text": "Hi Maya, can you confirm dock 4 for the week of the 12th?",
        }),
    )
    .await;
    let prize = deliver(
        &harness,
        8,
        json!({
            "from": "Account Desk <desk@kessler-renewals.biz>",
            "subject": "Final notice: your domain renewal failed",
            "text": "Reply with your card details today to keep brightmoor.co.",
        }),
    )
    .await;
    harness.sync_all().await;
    let before = [
        "Final notice: your domain renewal failed",
        "Dock schedule for January",
        "Re: lease renewal",
        "Your plan renews Dec 14",
    ];
    assert_eq!(
        subjects(&waiting(&harness, query(Waiting::OnMe)).await),
        before,
        "both wait on the user as they arrive"
    );

    harness
        .store
        .apply(std::slice::from_ref(&dock), Mutation::Trash)
        .await
        .expect("trashes");
    harness
        .store
        .apply(std::slice::from_ref(&prize), Mutation::Spam)
        .await
        .expect("marks as spam");
    assert!(harness.ids(&ListId::Trash).await.contains(dock.as_str()));
    assert!(harness.ids(&ListId::Spam).await.contains(prize.as_str()));
    assert_eq!(
        subjects(&waiting(&harness, query(Waiting::OnMe)).await),
        before[2..]
    );
    // Not for the asking either: they aren't done, they are gone.
    assert_eq!(
        subjects(&waiting(&harness, query_for_all(Waiting::OnMe)).await),
        [
            "[brightmoor/atlas] Renew the staging certificate (#482)",
            "This week at Brightmoor",
            "Re: lease renewal",
            "Your plan renews Dec 14"
        ]
    );

    // Nor does mail the user sent and then threw away wait on anybody.
    let sent = waiting(&harness, query(Waiting::OnThem)).await;
    assert_eq!(subjects(&sent), ["Re: Renewal quote attached"]);
    harness
        .store
        .apply(std::slice::from_ref(&sent.threads[0].id), Mutation::Trash)
        .await
        .expect("trashes");
    let page = waiting(&harness, query_for_all(Waiting::OnThem)).await;
    assert!(page.threads.is_empty(), "{:?}", subjects(&page));
}

#[tokio::test]
async fn a_muted_thread_waits_on_nobody() {
    let Mail { harness, figma } = mail().await;
    harness
        .store
        .apply(std::slice::from_ref(&figma), Mutation::Mute)
        .await
        .expect("mutes");
    assert!(harness.ids(&ListId::Muted).await.contains(figma.as_str()));
    // Muting takes a thread out of the inbox, so it is asked for with the done threads too.
    let page = waiting(
        &harness,
        WaitingQuery {
            include_done: true,
            ..query(Waiting::OnMe)
        },
    )
    .await;
    assert_eq!(subjects(&page), ["Re: lease renewal"]);

    let sent = waiting(&harness, query(Waiting::OnThem)).await;
    assert_eq!(subjects(&sent), ["Re: Renewal quote attached"]);
    harness
        .store
        .apply(std::slice::from_ref(&sent.threads[0].id), Mutation::Mute)
        .await
        .expect("mutes");
    let page = waiting(&harness, query_for_all(Waiting::OnThem)).await;
    assert!(page.threads.is_empty(), "{:?}", subjects(&page));
}

#[tokio::test]
async fn mail_waits_on_me_only_when_it_names_me_in_to_or_cc() {
    let Mail { harness, .. } = mail().await;
    // To the facilities list, which reaches the user without naming them.
    deliver(
        &harness,
        7,
        json!({
            "from": "Hana Sato <hana@northwindfreight.com>",
            "to": ["Brightmoor Facilities <facilities@brightmoor.co>"],
            "subject": "Dock schedule for January",
            "text": "Can someone confirm dock 4 for the week of the 12th?",
        }),
    )
    .await;
    // A copy the sender hid: the user is its Bcc.
    let addendum = gmail::mime::Email {
        from: Some(gmail::mime::Mailbox::new(
            "Tomas Reyes",
            "tomas@harborlightlegal.com",
        )),
        to: vec![gmail::mime::Mailbox::new(
            "Lena Ortiz",
            "lena@ortizproperty.com",
        )],
        bcc: vec![gmail::mime::Mailbox::new("Maya Okafor", ACCOUNT)],
        subject: "Lease addendum, signed copy".into(),
        text: Some("Lena, the countersigned addendum is attached. Can you file it?".into()),
        ..gmail::mime::Email::default()
    };
    deliver(
        &harness,
        8,
        json!({ "raw": gmail::wire::encode_base64url(&addendum.to_rfc822()) }),
    )
    .await;
    // To someone else, with the user copied.
    deliver(
        &harness,
        9,
        json!({
            "from": "Priya Raman <priya@brightmoor.co>",
            "to": ["Lena Ortiz <lena@ortizproperty.com>"],
            "cc": [format!("Maya Okafor <{ACCOUNT}>")],
            "subject": "Walkthrough on the 12th",
            "text": "Lena, does 10am work? Maya, can you bring the floor plan?",
        }),
    )
    .await;
    harness.sync_all().await;

    let page = waiting(&harness, query(Waiting::OnMe)).await;
    assert_eq!(
        subjects(&page),
        [
            "Walkthrough on the 12th",
            "Re: lease renewal",
            "Your plan renews Dec 14"
        ],
        "a Cc waits on the user, and a Bcc or a list's address doesn't"
    );
    let page = waiting(&harness, query_for_all(Waiting::OnMe)).await;
    for unnamed in ["Dock schedule for January", "Lease addendum, signed copy"] {
        assert!(
            !subjects(&page).contains(&unnamed),
            "{unnamed} doesn't name the user: {:?}",
            subjects(&page)
        );
    }
    // Nor does mail from someone else wait on them.
    let page = waiting(&harness, query_for_all(Waiting::OnThem)).await;
    assert_eq!(subjects(&page), ["Re: Renewal quote attached"]);
}

#[tokio::test]
async fn waiting_looks_no_further_back_than_the_mail_it_has() {
    let Mail { harness, .. } = mail().await;
    // Three months back, of which All Mail's pass has stored the last one.
    let asked = at(-90 * 24 * 60);
    let far_back = WaitingQuery {
        since: asked,
        ..query(Waiting::OnMe)
    };
    let page = waiting(&harness, far_back).await;
    assert!(
        page.since > asked,
        "it says how far back it looked: {}",
        page.since
    );
    assert!(
        page.since < at(-60),
        "which is all the mail it has: {}",
        page.since
    );
    assert_eq!(
        subjects(&page)[..2],
        ["Re: lease renewal", "Your plan renews Dec 14"],
        "the newest first"
    );
    for thread in &page.threads {
        assert!(
            thread.last_date >= page.since,
            "nothing older than it looked: {}",
            thread.last_date
        );
    }
    let sent = waiting(
        &harness,
        WaitingQuery {
            since: asked,
            ..query(Waiting::OnThem)
        },
    )
    .await;
    assert_eq!(sent.since, page.since, "either side");

    // With all of All Mail stored, it looks as far back as asked.
    while harness
        .store
        .backfill(&ListId::All, 100)
        .await
        .expect("backfills")
    {}
    let page = waiting(&harness, far_back).await;
    assert_eq!(page.since, asked);
    assert_eq!(
        subjects(&page)[..2],
        ["Re: lease renewal", "Your plan renews Dec 14"]
    );
}
