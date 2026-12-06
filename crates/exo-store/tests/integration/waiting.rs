//! Who is waiting on whom: the mail the user hasn't answered, and the mail of theirs nobody has
//! answered.

use crate::support;

use exo_store::{Mutation, ThreadId, Waiting, WaitingPage, WaitingQuery};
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
