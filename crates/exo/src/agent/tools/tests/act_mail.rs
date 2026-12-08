//! Tests of the mail tools that act, on a store synced from the mock server: `mark_done`,
//! `label_threads`, `snooze_threads`, `add_note`, `propose_trash`, and the rule that a change
//! to more than 25 threads is only proposed. Each is called as a run calls it, and what it
//! recorded is read back from the store, with the card and the line for later turns that Email
//! makes of it. What a press of a card's button would do is asked of the same functions the
//! page asks (`undoing`, `approve`, `discarding`) and carried out on the store here.

use exo_store::{Act, LabelKind, ReminderStatus};

use super::*;
use crate::agent::tools::act_mail as mail_tools;

/// How every answer to a call that only proposed ends.
const DECIDES: &str = "Nothing has happened yet: the user decides on the card.";

/// What each of `threads` is like in the store now.
async fn looks(store: &Store, threads: &[&String]) -> Vec<acts::Before> {
    let ids: Vec<ThreadId> = threads
        .iter()
        .map(|id| ThreadId::new(id.as_str()))
        .collect();
    acts::before(store, &ids)
        .await
        .expect("the threads are stored")
}

/// The chat's acts, in the order they were made.
async fn recorded(store: &Store, chat: &ChatId) -> Vec<Act> {
    store.chat_acts(chat).await.expect("the acts are read")
}

/// The id of the user's label called `name`, if the store has one.
async fn label_id(store: &Store, name: &str) -> Option<String> {
    store
        .labels()
        .await
        .expect("labels")
        .into_iter()
        .find(|label| label.kind == LabelKind::User && label.name == name)
        .map(|label| label.id)
}

/// Carries out on the store what taking `act` back comes to, as the page does through the
/// account, and returns how many threads were taken back.
async fn take_back(store: &Store, act: &Act) -> usize {
    let changed = mail_tools::changed(act).expect("an act that changed threads");
    let present = acts::present(store, &changed).await.expect("read");
    let undoing = mail_tools::undoing(act, &present).expect("can be undone");
    for (threads, mutation) in undoing.steps {
        assert!(!threads.is_empty(), "no step is empty");
        store.apply(&threads, mutation).await.expect("applied");
    }
    undoing.taken
}

/// `act` as it would be in `state` with `note`.
fn moved(act: &Act, state: ActState, note: Option<&str>) -> Act {
    let mut moved = act.clone();
    moved.state = state;
    moved.note = note.map(str::to_owned);
    moved
}

/// `count` more mails in the inbox, a minute apart, and their threads' ids.
async fn invoices(account: &Account, count: usize) -> Vec<String> {
    let mut threads = Vec::with_capacity(count);
    for number in 0..count {
        let minutes = 10 + i64::try_from(number).expect("a small number");
        let thread = account
            .deliver(
                minutes,
                json!({
                    "from": "Northwind Supply <accounts@northwind-supply.com>",
                    "subject": format!("Invoice {} is ready", 4100 + number),
                    "text": format!("Invoice {} for November is attached.", 4100 + number),
                }),
            )
            .await;
        threads.push(thread);
    }
    account.sync().await;
    threads
}

#[tokio::test]
async fn marking_done_records_what_the_threads_were_and_is_taken_back_per_thread() {
    let mail = mailbox().await;
    let store = &mail.account.store;
    let (toolbox, chat, woken) = mail.account.acting().await;
    let was = looks(store, &[&mail.figma, &mail.lease]).await;
    assert!(!was[0].done && !was[1].done, "both are in the inbox");

    let (result, data) = found(
        &toolbox,
        "mark_done",
        json!({ "thread_ids": [mail.figma, mail.lease] }),
    )
    .await;
    assert_eq!(data["did"], json!("Marked 2 threads done."));
    assert_eq!(result.summary, "");
    assert_eq!(woken.load(Ordering::Relaxed), 1, "the change is sent");
    let now = looks(store, &[&mail.figma, &mail.lease]).await;
    assert!(now[0].done && now[1].done, "out of the inbox in the store");

    let made = recorded(store, &chat).await;
    assert_eq!(made.len(), 1);
    let act = &made[0];
    assert_eq!(data["act"], json!(act.id.0));
    assert_eq!(act.kind, "done");
    assert_eq!(act.state, ActState::Done);
    assert_eq!(
        act.payload,
        json!({
            "threads": [
                { "id": mail.figma, "was": false, "muted": false },
                { "id": mail.lease, "was": false, "muted": false },
            ],
            "to": true,
        })
    );
    let card = acts::card(act).expect("a card");
    assert_eq!(card.title, "Marked 2 threads done");
    assert!(card.lines.is_empty() && card.body.is_none());
    assert_eq!(card.status, None);
    assert_eq!(card.buttons.len(), 1);
    assert_eq!(card.buttons[0].press, Press::Undo);
    assert_eq!(
        acts::told(act).as_deref(),
        Some("Email did: marked 2 threads done")
    );
    assert_eq!(
        acts::told(&moved(act, ActState::Undone, Some("Undone"))).as_deref(),
        Some("Email did: marked 2 threads done (undone)")
    );
    assert_eq!(
        acts::told(&moved(act, ActState::Failed, None)).as_deref(),
        Some("Email tried to mark 2 threads done and couldn't.")
    );

    // Asked again, it would change nothing, so it makes no act.
    assert_eq!(
        refused(
            &toolbox,
            "mark_done",
            json!({ "thread_ids": [mail.figma, mail.lease] })
        )
        .await,
        "Those threads are already done, so nothing was changed."
    );
    assert_eq!(recorded(store, &chat).await.len(), 1);

    // The user moves Lena's thread back by hand: only Figma's is the act's to take back.
    store
        .apply(&[ThreadId::new(mail.lease.clone())], Mutation::MarkNotDone)
        .await
        .expect("moved back");
    assert_eq!(take_back(store, act).await, 1);
    let now = looks(store, &[&mail.figma, &mail.lease]).await;
    assert!(!now[0].done && !now[1].done, "both are in the inbox again");

    // And the other way: back into the inbox is an act of its own, taken back to done.
    found(&toolbox, "mark_done", json!({ "thread_ids": [mail.figma] })).await;
    let (result, data) = found(
        &toolbox,
        "mark_done",
        json!({ "thread_ids": [mail.figma, mail.lease], "done": false }),
    )
    .await;
    assert_eq!(data["did"], json!("Marked 1 thread not done."));
    assert_eq!(result.summary, "1 changed");
    let made = recorded(store, &chat).await;
    let back = made.last().expect("an act");
    assert_eq!(
        back.payload,
        json!({
            "threads": [
                { "id": mail.figma, "was": true, "muted": false },
                { "id": mail.lease, "was": false, "muted": false },
            ],
            "to": false,
        })
    );
    assert_eq!(
        acts::card(back).expect("a card").title,
        "Marked 1 thread not done"
    );
    assert_eq!(take_back(store, back).await, 1);
    let now = looks(store, &[&mail.figma, &mail.lease]).await;
    assert!(now[0].done && !now[1].done, "Figma's is done again");
}

#[tokio::test]
async fn labelling_by_name_puts_the_label_on_and_undo_takes_it_off_where_it_still_is() {
    let mail = mailbox().await;
    let store = &mail.account.store;
    let (toolbox, chat, _) = mail.account.acting().await;
    let receipts = label_id(store, "Receipts")
        .await
        .expect("the mock has Receipts");

    // The name is matched whatever its capitals, and the act keeps the label's own spelling.
    let (_, data) = found(
        &toolbox,
        "label_threads",
        json!({ "thread_ids": [mail.figma, mail.datadog], "label": "receipts" }),
    )
    .await;
    assert_eq!(data["did"], json!("Labelled 2 threads Receipts."));
    for thread in looks(store, &[&mail.figma, &mail.datadog]).await {
        assert!(thread.labels.contains(&receipts), "labelled in the store");
    }
    let act = recorded(store, &chat).await.remove(0);
    assert_eq!(act.kind, "label");
    assert_eq!(act.state, ActState::Done);
    assert_eq!(
        act.payload,
        json!({
            "threads": [
                { "id": mail.figma, "was": false },
                { "id": mail.datadog, "was": false },
            ],
            "to": true,
            "label": { "id": receipts, "name": "Receipts" },
            "created": false,
        })
    );
    let card = acts::card(&act).expect("a card");
    assert_eq!(card.title, "Labelled 2 threads Receipts");
    assert!(card.lines.is_empty(), "the label was there already");
    assert_eq!(card.buttons[0].press, Press::Undo);
    assert_eq!(
        acts::told(&act).as_deref(),
        Some("Email did: labelled 2 threads Receipts")
    );
    assert_eq!(
        acts::told(&moved(&act, ActState::Undone, Some("Undone"))).as_deref(),
        Some("Email did: labelled 2 threads Receipts (undone)")
    );
    let undone = acts::card(&moved(&act, ActState::Undone, Some("Undone"))).expect("a card");
    assert_eq!(undone.status.as_deref(), Some("Undone"));
    assert!(undone.buttons.is_empty());

    assert_eq!(
        refused(
            &toolbox,
            "label_threads",
            json!({ "thread_ids": [mail.figma], "label": "Receipts" })
        )
        .await,
        "That thread already has that label, so nothing was changed."
    );

    // The user takes the label off Datadog's thread by hand. Undo takes it off Figma's only.
    store
        .apply(
            &[ThreadId::new(mail.datadog.clone())],
            Mutation::RemoveLabel(receipts.clone()),
        )
        .await
        .expect("removed");
    let changed = mail_tools::changed(&act).expect("an act that changed threads");
    let present = acts::present(store, &changed).await.expect("read");
    let (threads, mutation) = mail_tools::taking_back(&act, &present).expect("can be undone");
    assert_eq!(threads, [ThreadId::new(mail.figma.clone())]);
    assert_eq!(mutation, Mutation::RemoveLabel(receipts.clone()));
    assert_eq!(take_back(store, &act).await, 1);
    for thread in looks(store, &[&mail.figma, &mail.datadog]).await {
        assert!(!thread.labels.contains(&receipts), "off in the store");
    }

    // Taking a label off is an act too, and undoing it puts the label back.
    found(
        &toolbox,
        "label_threads",
        json!({ "thread_ids": [mail.figma], "label": "Receipts" }),
    )
    .await;
    let (_, data) = found(
        &toolbox,
        "label_threads",
        json!({ "thread_ids": [mail.figma, mail.lease], "label": "Receipts", "remove": true }),
    )
    .await;
    assert_eq!(data["did"], json!("Took the label Receipts off 1 thread."));
    let made = recorded(store, &chat).await;
    let off = made.last().expect("an act");
    assert_eq!(off.payload["to"], json!(false));
    assert_eq!(
        acts::card(off).expect("a card").title,
        "Took the label Receipts off 1 thread"
    );
    assert_eq!(take_back(store, off).await, 1);
    let now = looks(store, &[&mail.figma, &mail.lease]).await;
    assert!(now[0].labels.contains(&receipts) && !now[1].labels.contains(&receipts));
}

#[tokio::test]
async fn a_label_that_is_missing_is_made_unless_it_is_being_taken_off() {
    let mail = mailbox().await;
    let store = &mail.account.store;
    let (toolbox, chat, _) = mail.account.acting().await;
    assert_eq!(label_id(store, "Renewals").await, None);

    // Taking off a label nobody has makes none.
    assert_eq!(
        refused(
            &toolbox,
            "label_threads",
            json!({ "thread_ids": [mail.figma], "label": "Renewals", "remove": true })
        )
        .await,
        "No label is called \"Renewals\", so nothing was changed. list_labels gives the labels there are."
    );
    // And neither does a toolbox that can't reach the mail server.
    let offline = mail.account.toolbox_of(
        false,
        true,
        RunRef::default(),
        Arc::new(AtomicUsize::new(0)),
    );
    assert_eq!(
        refused(
            &offline,
            "label_threads",
            json!({ "thread_ids": [mail.figma], "label": "Renewals" })
        )
        .await,
        "Email is offline, so it can't make that label. Use a label that exists, or try again when it is back online."
    );
    assert_eq!(label_id(store, "Renewals").await, None);
    assert!(recorded(store, &chat).await.is_empty());

    let (_, data) = found(
        &toolbox,
        "label_threads",
        json!({ "thread_ids": [mail.figma, mail.lease], "label": "  Renewals " }),
    )
    .await;
    assert_eq!(data["did"], json!("Labelled 2 threads Renewals."));
    let renewals = label_id(store, "Renewals")
        .await
        .expect("the label is made");
    for thread in looks(store, &[&mail.figma, &mail.lease]).await {
        assert!(thread.labels.contains(&renewals));
    }
    let act = recorded(store, &chat).await.remove(0);
    assert_eq!(act.payload["created"], json!(true));
    assert_eq!(
        act.payload["label"],
        json!({ "id": renewals, "name": "Renewals" })
    );
    let card = acts::card(&act).expect("a card");
    assert_eq!(card.title, "Labelled 2 threads Renewals");
    assert_eq!(card.lines, ["Made the label Renewals"]);

    // Undo takes the label off the threads and leaves the label, which the card says.
    assert_eq!(take_back(store, &act).await, 2);
    for thread in looks(store, &[&mail.figma, &mail.lease]).await {
        assert!(!thread.labels.contains(&renewals));
    }
    assert_eq!(label_id(store, "Renewals").await, Some(renewals));
    let undone = acts::card(&moved(&act, ActState::Undone, Some("Undone"))).expect("a card");
    assert_eq!(undone.status.as_deref(), Some("Undone. The label is kept."));
    let part = acts::card(&moved(&act, ActState::Undone, Some("Took back 1 of 2")));
    assert_eq!(
        part.expect("a card").status.as_deref(),
        Some("Took back 1 of 2. The label is kept.")
    );

    // The next call by that name finds the label, and makes no second one.
    found(
        &toolbox,
        "label_threads",
        json!({ "thread_ids": [mail.figma], "label": "renewals" }),
    )
    .await;
    let again = recorded(store, &chat).await.remove(1);
    assert_eq!(again.payload["created"], json!(false));
    let named = store.labels().await.expect("labels");
    let count = named
        .iter()
        .filter(|label| label.name.eq_ignore_ascii_case("renewals"))
        .count();
    assert_eq!(count, 1);
}

#[tokio::test]
async fn a_label_s_name_is_checked_before_anything_is_done() {
    let mail = mailbox().await;
    let store = &mail.account.store;
    let (toolbox, chat, woken) = mail.account.acting().await;
    let before = store.labels().await.expect("labels").len();
    let own = |name: &str| {
        format!(
            "\"{name}\" is one of the mail server's own labels, which no tool here puts on or takes off."
        )
    };
    let inbox = "The inbox isn't a label to put on or take off. Use mark_done to move threads out of the inbox or back into it.";
    let line = "\"label\" must be on one line, without control characters.";
    let text = "\"label\" is required and must be text.";
    let wrong = [
        (json!("INBOX"), inbox.to_owned()),
        (json!("inbox"), inbox.to_owned()),
        (
            json!("Trash"),
            "Trash isn't a label to put on or take off. Use propose_trash to ask the user to move threads there.".to_owned(),
        ),
        (
            json!("STARRED"),
            "Starred isn't a label to put on or take off. Use star_threads.".to_owned(),
        ),
        (
            json!("unread"),
            "Unread isn't a label to put on or take off. Use mark_read.".to_owned(),
        ),
        (json!("SPAM"), own("SPAM")),
        (json!("Sent"), own("Sent")),
        (json!("DRAFT"), own("DRAFT")),
        (json!("CATEGORY_PROMOTIONS"), own("CATEGORY_PROMOTIONS")),
        (json!("category_social"), own("category_social")),
        (json!("[Exo]/Muted"), own("[Exo]/Muted")),
        (json!("SH_ARCHIVED"), own("SH_ARCHIVED")),
        (
            json!("R".repeat(101)),
            "\"label\" may be at most 100 characters.".to_owned(),
        ),
        (json!("Paid\nTRASH"), line.to_owned()),
        (json!("Paid\u{202e}diaP"), line.to_owned()),
        (json!("   "), text.to_owned()),
        (json!(7), text.to_owned()),
    ];
    for (label, sentence) in wrong {
        for remove in [false, true] {
            let said = refused(
                &toolbox,
                "label_threads",
                json!({ "thread_ids": [mail.figma], "label": label, "remove": remove }),
            )
            .await;
            assert_eq!(said, sentence, "{label} remove={remove}");
        }
    }
    assert_eq!(
        refused(
            &toolbox,
            "label_threads",
            json!({ "thread_ids": [mail.figma] })
        )
        .await,
        text
    );
    assert_eq!(
        refused(
            &toolbox,
            "label_threads",
            json!({ "thread_ids": [mail.figma], "label": "Receipts", "id": "Label_1" })
        )
        .await,
        "\"id\" isn't an argument of this tool."
    );
    // A thread nobody has is refused before a label is made for it.
    let missing = "19a4c0ffee51d2b7";
    assert_eq!(
        refused(
            &toolbox,
            "label_threads",
            json!({ "thread_ids": [mail.figma, missing], "label": "Renewals" })
        )
        .await,
        format!("No thread with the id \"{missing}\" is stored. Search for it first.")
    );
    assert_eq!(
        store.labels().await.expect("labels").len(),
        before,
        "no label was made"
    );
    assert!(recorded(store, &chat).await.is_empty());
    assert_eq!(woken.load(Ordering::Relaxed), 0);
    assert_eq!(mail_tools::GMAIL_ONLY, ["label_threads"]);
}

#[tokio::test]
async fn snoozing_sets_a_reminder_and_undo_cancels_only_the_one_it_set() {
    let mail = mailbox().await;
    let store = &mail.account.store;
    let (toolbox, chat, _) = mail.account.acting().await;
    // The toolbox's now is Tuesday 2026-11-17 at noon in New York. Friday at 8:00 there.
    let friday: Timestamp = "2026-11-20T13:00:00Z".parse().expect("a time");

    let (_, data) = found(
        &toolbox,
        "snooze_threads",
        json!({ "thread_ids": [mail.figma, mail.lease], "until": "2026-11-20" }),
    )
    .await;
    assert_eq!(
        data["did"],
        json!("Snoozed 2 threads until Fri, Nov 20, 8:00 AM.")
    );
    for thread in looks(store, &[&mail.figma, &mail.lease]).await {
        assert!(thread.done, "out of the inbox");
        assert_eq!(
            thread.reminder,
            Some(ReminderStatus::Set {
                at: friday,
                keep_on_reply: false
            })
        );
    }
    let act = recorded(store, &chat).await.remove(0);
    assert_eq!(act.kind, "snooze");
    assert_eq!(act.state, ActState::Done);
    assert_eq!(
        act.payload,
        json!({
            "threads": [
                { "id": mail.figma, "was": false, "inbox": true, "reminder": null },
                { "id": mail.lease, "was": false, "inbox": true, "reminder": null },
            ],
            "to": true,
            "until": "2026-11-20T13:00:00Z",
            "when": "Fri, Nov 20, 8:00 AM",
        })
    );
    let card = acts::card(&act).expect("a card");
    assert_eq!(card.title, "Snoozed 2 threads until Fri, Nov 20, 8:00 AM");
    assert_eq!(card.buttons[0].press, Press::Undo);
    assert_eq!(
        acts::told(&act).as_deref(),
        Some("Email did: snoozed 2 threads until Fri, Nov 20, 8:00 AM")
    );
    assert_eq!(
        refused(
            &toolbox,
            "snooze_threads",
            json!({ "thread_ids": [mail.figma], "until": "2026-11-20T08:00" })
        )
        .await,
        "That thread is already snoozed until then, so nothing was changed."
    );

    // The user snoozes Lena's thread to another time by hand: that reminder is theirs.
    let saturday: Timestamp = "2026-11-21T15:30:00Z".parse().expect("a time");
    store
        .apply(
            &[ThreadId::new(mail.lease.clone())],
            Mutation::Remind {
                at: saturday,
                keep_on_reply: true,
                snooze: true,
            },
        )
        .await
        .expect("snoozed by hand");
    assert_eq!(take_back(store, &act).await, 1);
    let now = looks(store, &[&mail.figma, &mail.lease]).await;
    assert!(!now[0].done, "Figma's is back in the inbox");
    assert_eq!(now[0].reminder, None);
    assert!(now[1].done, "Lena's stays snoozed");
    assert_eq!(
        now[1].reminder,
        Some(ReminderStatus::Set {
            at: saturday,
            keep_on_reply: true
        })
    );

    // A thread that had a reminder gets that one back when the agent's snooze is undone.
    let (_, data) = found(
        &toolbox,
        "snooze_threads",
        json!({ "thread_ids": [mail.lease], "until": "2026-11-23 09:15" }),
    )
    .await;
    assert_eq!(
        data["did"],
        json!("Snoozed 1 thread until Mon, Nov 23, 9:15 AM.")
    );
    let over = recorded(store, &chat).await.remove(1);
    assert_eq!(
        over.payload["threads"][0]["reminder"],
        json!({ "at": "2026-11-21T15:30:00Z", "keep_on_reply": true })
    );
    assert_eq!(over.payload["threads"][0]["inbox"], json!(false));
    assert_eq!(take_back(store, &over).await, 1);
    let now = looks(store, &[&mail.lease]).await;
    assert!(now[0].done, "still out of the inbox, as it was");
    assert_eq!(
        now[0].reminder,
        Some(ReminderStatus::Set {
            at: saturday,
            keep_on_reply: true
        })
    );
}

#[tokio::test]
async fn a_snooze_must_end_in_the_next_two_years() {
    let mail = mailbox().await;
    let store = &mail.account.store;
    let (toolbox, chat, woken) = mail.account.acting().await;
    let shape = "\"until\" is required and must be a date like 2026-12-11 or a date and time like 2026-12-11T15:30, in the user's own time zone.";
    let past = "\"until\" must be in the future.";
    let far = "\"until\" may be at most two years from now.";
    let wrong = [
        (json!("2026-11-16"), past),
        // This morning at 8:00 is past by noon.
        (json!("2026-11-17"), past),
        (json!("2026-11-17T11:59"), past),
        (json!("2020-01-01T00:00"), past),
        (json!("2028-11-20"), far),
        (json!("2031-01-01T09:00"), far),
        (json!("tomorrow"), shape),
        (json!("Nov 20"), shape),
        (json!("2026-11-20T8am"), shape),
        (json!("2026-11-20T25:00"), shape),
        (json!("2026-13-01"), shape),
        (json!("2026-11-20T08:00:30"), shape),
        (json!(""), shape),
        (json!(1_795_000_000), shape),
        (Value::Null, shape),
    ];
    for (until, sentence) in wrong {
        let said = refused(
            &toolbox,
            "snooze_threads",
            json!({ "thread_ids": [mail.figma], "until": until }),
        )
        .await;
        assert_eq!(said, sentence, "{until}");
    }
    assert_eq!(
        refused(
            &toolbox,
            "snooze_threads",
            json!({ "thread_ids": [mail.figma] })
        )
        .await,
        shape
    );
    let now = looks(store, &[&mail.figma]).await;
    assert!(!now[0].done && now[0].reminder.is_none(), "nothing snoozed");
    assert!(recorded(store, &chat).await.is_empty());
    assert_eq!(woken.load(Ordering::Relaxed), 0);

    // Later today is in the future, and seconds may be written when there are none.
    let (_, data) = found(
        &toolbox,
        "snooze_threads",
        json!({ "thread_ids": [mail.figma], "until": "2026-11-17T17:30:00" }),
    )
    .await;
    assert_eq!(
        data["did"],
        json!("Snoozed 1 thread until Tue, Nov 17, 5:30 PM.")
    );
    // Another year is said with its year.
    let (_, data) = found(
        &toolbox,
        "snooze_threads",
        json!({ "thread_ids": [mail.lease], "until": "2027-01-04" }),
    )
    .await;
    assert_eq!(
        data["did"],
        json!("Snoozed 1 thread until Mon, Jan 4, 2027, 8:00 AM.")
    );
}

#[tokio::test]
async fn a_note_is_added_and_deleted_only_while_it_is_what_the_agent_wrote() {
    let mail = mailbox().await;
    let store = &mail.account.store;
    let (toolbox, chat, woken) = mail.account.acting().await;
    let figma = ThreadId::new(mail.figma.clone());
    let text = "Renews Dec 14 for $180.\nAsk <Priya> & finance about seats first.";

    let (_, data) = found(
        &toolbox,
        "add_note",
        json!({ "thread_id": mail.figma, "text": format!("  {text}\n") }),
    )
    .await;
    assert_eq!(data["did"], json!("Added a note to the thread."));
    assert_eq!(woken.load(Ordering::Relaxed), 0, "a note is sent nowhere");
    let notes = store.thread_notes(&figma).await.expect("notes").notes;
    assert_eq!(notes.len(), 1);
    assert_eq!(notes[0].text, text);
    assert_eq!(notes[0].message_id, None, "a note on the thread");
    assert_eq!(
        notes[0].html,
        "<p>Renews Dec 14 for $180.</p><p>Ask &lt;Priya&gt; &amp; finance about seats first.</p>"
    );

    let act = recorded(store, &chat).await.remove(0);
    assert_eq!(act.kind, "note");
    assert_eq!(act.state, ActState::Done);
    assert_eq!(
        act.payload,
        json!({
            "thread": mail.figma,
            "subject": "Your plan renews Dec 14",
            "note": notes[0].id,
            "text": text,
        })
    );
    let card = acts::card(&act).expect("a card");
    assert_eq!(card.title, "Added a note to Your plan renews Dec 14");
    assert_eq!(card.status, None);
    assert_eq!(card.buttons.len(), 1);
    assert_eq!(card.buttons[0].press, Press::Discard);
    assert_eq!(card.buttons[0].label, "Delete note");
    assert_eq!(card.buttons[0].tone, Tone::Plain);
    assert_eq!(
        acts::told(&act).as_deref(),
        Some("Email did: added a note to Your plan renews Dec 14")
    );

    // The user rewrites the note. It is theirs now, and Delete note keeps it.
    let edit = SaveNote {
        draft_id: "4b1d7c52-0a3e-4f8b-9c61-2f7e5a90d113".to_owned(),
        note_id: Some(notes[0].id.clone()),
        thread_id: figma.clone(),
        message_id: None,
        html: "<p>Renews Dec 14. Dropping to 3 seats.</p>".to_owned(),
        text: "Renews Dec 14. Dropping to 3 seats.".to_owned(),
        files: Vec::new(),
    };
    store.save_note(edit, at(61)).await.expect("saved");
    assert_eq!(
        mail_tools::discarding(store, &act, true, at(62)).await,
        Err("The note was changed since, so it was kept.".to_owned())
    );
    assert_eq!(
        recorded(store, &chat).await[0].state,
        ActState::Done,
        "nothing was claimed"
    );
    let kept = store.thread_notes(&figma).await.expect("notes").notes;
    assert_eq!(kept.len(), 1);

    // A second note, left as written: the first press claims the act and is told which note
    // to delete, and a second press is told there is nothing to do.
    found(
        &toolbox,
        "add_note",
        json!({ "thread_id": mail.lease, "text": "Lena wants the term confirmed by Friday." }),
    )
    .await;
    let second = recorded(store, &chat).await.remove(1);
    let lease = ThreadId::new(mail.lease.clone());
    let on_lease = store.thread_notes(&lease).await.expect("notes").notes;
    let note = on_lease[0].id.clone();
    assert_eq!(
        mail_tools::discarding(store, &second, true, at(62)).await,
        Ok(Some(note.clone()))
    );
    assert_eq!(
        mail_tools::discarding(store, &second, true, at(62)).await,
        Ok(None)
    );
    store.delete_note(&note, at(62)).await.expect("deleted");
    let second = recorded(store, &chat).await.remove(1);
    assert_eq!(second.state, ActState::Undone);
    let card = acts::card(&second).expect("a card");
    assert_eq!(card.status.as_deref(), Some("Note deleted"));
    assert!(card.buttons.is_empty());
    assert_eq!(
        acts::told(&second).as_deref(),
        Some("Email did: added a note to lease renewal (deleted)")
    );
}

#[tokio::test]
async fn a_note_needs_text_and_a_thread_the_store_has() {
    let mail = mailbox().await;
    let store = &mail.account.store;
    let (toolbox, chat, _) = mail.account.acting().await;
    let text = "\"text\" is required and must be text.";
    let wrong = [
        (json!({ "thread_id": mail.figma }), text),
        (json!({ "thread_id": mail.figma, "text": "" }), text),
        (json!({ "thread_id": mail.figma, "text": " \n\t " }), text),
        (
            json!({ "thread_id": mail.figma, "text": "\u{7}\u{1b}" }),
            text,
        ),
        (json!({ "thread_id": mail.figma, "text": ["seats"] }), text),
        (
            json!({ "thread_id": mail.figma, "text": "n".repeat(4_001) }),
            "\"text\" may be at most 4,000 characters.",
        ),
        (
            json!({ "text": "seats" }),
            "\"thread_id\" is required and must be text.",
        ),
        (
            json!({ "thread_id": "19a4c0ffee51d2b7", "text": "seats" }),
            "No thread with the id \"19a4c0ffee51d2b7\" is stored. Search for it first.",
        ),
        (
            json!({ "thread_ids": [mail.figma], "text": "seats" }),
            "\"thread_ids\" isn't an argument of this tool.",
        ),
    ];
    for (arguments, sentence) in wrong {
        assert_eq!(refused(&toolbox, "add_note", arguments).await, sentence);
    }
    let figma = ThreadId::new(mail.figma.clone());
    let notes = store.thread_notes(&figma).await.expect("notes").notes;
    assert!(notes.is_empty());
    assert!(recorded(store, &chat).await.is_empty());

    // 4,000 characters are not too many.
    found(
        &toolbox,
        "add_note",
        json!({ "thread_id": mail.figma, "text": "n".repeat(4_000) }),
    )
    .await;
    let notes = store.thread_notes(&figma).await.expect("notes").notes;
    assert_eq!(notes.len(), 1);
}

#[tokio::test]
async fn proposing_trash_moves_nothing_until_it_is_approved() {
    let mail = mailbox().await;
    let store = &mail.account.store;
    let (toolbox, chat, woken) = mail.account.acting().await;

    let (result, data) = found(
        &toolbox,
        "propose_trash",
        json!({ "thread_ids": [mail.figma, mail.lease, mail.figma] }),
    )
    .await;
    assert_eq!(
        data["proposed"],
        json!(format!(
            "Proposed to the user: move 2 threads to Trash. {DECIDES}"
        ))
    );
    assert!(data.get("did").is_none(), "nothing was done");
    assert_eq!(result.summary, "");
    assert_eq!(woken.load(Ordering::Relaxed), 0, "nothing is sent");
    for thread in looks(store, &[&mail.figma, &mail.lease]).await {
        assert!(!thread.trashed && !thread.done, "where it was");
    }

    let act = recorded(store, &chat).await.remove(0);
    assert_eq!(data["act"], json!(act.id.0));
    assert_eq!(act.kind, "trash");
    assert_eq!(act.state, ActState::Proposed);
    assert_eq!(
        act.payload,
        json!({
            "threads": [
                {
                    "id": mail.figma, "was": false, "done": false, "spam": false, "messages": 1,
                    "sender": "Figma", "subject": "Your plan renews Dec 14",
                },
                {
                    "id": mail.lease, "was": false, "done": false, "spam": false, "messages": 2,
                    "sender": "Lena Ortiz", "subject": "lease renewal",
                },
            ],
            "to": true,
            "proposed": true,
        })
    );
    let card = acts::card(&act).expect("a card");
    assert_eq!(card.title, "Move 2 threads to Trash?");
    assert_eq!(
        card.lines,
        [
            "Figma · Your plan renews Dec 14",
            "Lena Ortiz · lease renewal"
        ]
    );
    assert_eq!(card.status, None);
    let buttons: Vec<(Press, &str, Tone)> = card
        .buttons
        .iter()
        .map(|button| (button.press, button.label.as_str(), button.tone))
        .collect();
    assert_eq!(
        buttons,
        [
            (Press::Approve, "Move to Trash", Tone::Danger),
            (Press::Decline, "Don't", Tone::Plain),
        ]
    );
    assert_eq!(
        acts::told(&act).as_deref(),
        Some("Proposed: move 2 threads to Trash (waiting)")
    );
    let declined = moved(&act, ActState::Declined, Some("Not done"));
    assert_eq!(
        acts::told(&declined).as_deref(),
        Some("Proposed: move 2 threads to Trash (declined)")
    );
    let card = acts::card(&declined).expect("a card");
    assert_eq!(card.status.as_deref(), Some("Not done"));
    assert!(card.buttons.is_empty());

    // Approved: the threads are read again, and the two are what is moved.
    let approval = mail_tools::approve(store, &act).await.expect("approved");
    assert_eq!(
        approval.threads,
        [
            ThreadId::new(mail.figma.clone()),
            ThreadId::new(mail.lease.clone())
        ]
    );
    assert_eq!(approval.mutation, Mutation::Trash);
    assert_eq!(approval.note.as_deref(), Some("Moved 2 threads to Trash"));
    store
        .apply(&approval.threads, approval.mutation)
        .await
        .expect("trashed");
    for thread in looks(store, &[&mail.figma, &mail.lease]).await {
        assert!(thread.trashed);
    }
    let mut approved = recorded(store, &chat).await.remove(0);
    assert_eq!(approved.payload["applied"], json!(true));
    approved.state = ActState::Approved;
    approved.note = approval.note;
    let card = acts::card(&approved).expect("a card");
    assert_eq!(card.title, "Move 2 threads to Trash?");
    assert_eq!(card.status.as_deref(), Some("Moved 2 threads to Trash"));
    assert_eq!(card.lines.len(), 2, "what was moved is still listed");
    assert_eq!(card.buttons.len(), 1);
    assert_eq!(card.buttons[0].press, Press::Undo);
    assert_eq!(
        acts::told(&approved).as_deref(),
        Some("Proposed: move 2 threads to Trash (done)")
    );

    // The user takes Lena's thread out of Trash by hand. Undo takes out Figma's only.
    store
        .apply(&[ThreadId::new(mail.lease.clone())], Mutation::Untrash)
        .await
        .expect("untrashed");
    assert_eq!(take_back(store, &approved).await, 1);
    for thread in looks(store, &[&mail.figma, &mail.lease]).await {
        assert!(!thread.trashed && !thread.done, "back in the inbox");
    }

    // What is in Trash already isn't proposed again.
    store
        .apply(&[ThreadId::new(mail.figma.clone())], Mutation::Trash)
        .await
        .expect("trashed");
    assert_eq!(
        refused(
            &toolbox,
            "propose_trash",
            json!({ "thread_ids": [mail.figma] })
        )
        .await,
        "That thread is already in Trash, so nothing was changed."
    );
    assert_eq!(recorded(store, &chat).await.len(), 1);
}

#[tokio::test]
async fn approving_trash_is_refused_when_a_thread_has_changed_since() {
    let mail = mailbox().await;
    let store = &mail.account.store;
    let (toolbox, chat, _) = mail.account.acting().await;
    found(
        &toolbox,
        "propose_trash",
        json!({ "thread_ids": [mail.figma, mail.datadog] }),
    )
    .await;
    let act = recorded(store, &chat).await.remove(0);

    // Figma writes again before the user decides: the card didn't show that mail.
    mail.account
        .deliver(
            30,
            json!({
                "from": "Figma <billing@figma.com>",
                "threadId": mail.figma,
                "text": "Your payment failed. Update your card to keep your files.",
            }),
        )
        .await;
    mail.account.sync().await;
    assert_eq!(
        mail_tools::approve(store, &act).await.err().as_deref(),
        Some("These changed after it was proposed. Ask again.")
    );
    for thread in looks(store, &[&mail.figma, &mail.datadog]).await {
        assert!(!thread.trashed, "nothing was moved");
    }
    assert_eq!(
        recorded(store, &chat).await[0].payload,
        act.payload,
        "and the act is as it was"
    );

    // A done thread that is trashed goes back to done when that is undone.
    store
        .apply(&[ThreadId::new(mail.datadog.clone())], Mutation::MarkDone)
        .await
        .expect("done");
    found(
        &toolbox,
        "propose_trash",
        json!({ "thread_ids": [mail.datadog] }),
    )
    .await;
    let act = recorded(store, &chat).await.remove(1);
    assert_eq!(act.payload["threads"][0]["done"], json!(true));
    let approval = mail_tools::approve(store, &act).await.expect("approved");
    store
        .apply(&approval.threads, approval.mutation)
        .await
        .expect("trashed");
    let approved = recorded(store, &chat).await.remove(1);
    assert_eq!(take_back(store, &approved).await, 1);
    let now = looks(store, &[&mail.datadog]).await;
    assert!(!now[0].trashed && now[0].done, "done, not in the inbox");
}

#[tokio::test]
async fn more_than_25_threads_are_proposed_and_nothing_is_changed() {
    let mail = mailbox().await;
    let store = &mail.account.store;
    let invoices = invoices(&mail.account, 26).await;
    let (toolbox, chat, woken) = mail.account.acting().await;
    let all: Vec<&String> = invoices.iter().collect();
    let first: Vec<ThreadId> = invoices[..25]
        .iter()
        .map(|id| ThreadId::new(id.as_str()))
        .collect();

    // 25 are done at once.
    let (_, data) = found(
        &toolbox,
        "star_threads",
        json!({ "thread_ids": invoices[..25] }),
    )
    .await;
    assert_eq!(data["did"], json!("Starred 25 threads."));
    store
        .apply(&first, Mutation::Unstar)
        .await
        .expect("unstarred");
    let woken_by_25 = woken.load(Ordering::Relaxed);

    // 26 are proposed, by every tool that would have changed them: what there is to do, the
    // button that does it, and the step's line.
    let calls = [
        (
            "star_threads",
            json!({}),
            "star 26 threads",
            "Star",
            "Proposed to star 26 threads",
        ),
        (
            "mark_read",
            json!({}),
            "mark 26 threads read",
            "Mark read",
            "Proposed to mark 26 threads read",
        ),
        (
            "mark_done",
            json!({}),
            "mark 26 threads done",
            "Mark done",
            "Proposed to mark 26 threads done",
        ),
        (
            "label_threads",
            json!({ "label": "Receipts" }),
            "label 26 threads Receipts",
            "Label",
            "Proposed to label 26 threads",
        ),
        (
            "snooze_threads",
            json!({ "until": "2026-11-20" }),
            "snooze 26 threads until Fri, Nov 20, 8:00 AM",
            "Snooze",
            "Proposed to snooze 26 threads",
        ),
    ];
    let before = looks(store, &all).await;
    for (number, (tool, mut arguments, to_do, verb, line)) in calls.into_iter().enumerate() {
        arguments["thread_ids"] = json!(invoices);
        let (result, data) = found(&toolbox, tool, arguments.clone()).await;
        assert_eq!(
            data["proposed"],
            json!(format!("Proposed to the user: {to_do}. {DECIDES}")),
            "{tool}"
        );
        assert!(data.get("did").is_none(), "{tool}");
        assert_eq!(result.summary, "", "{tool}");
        let act = recorded(store, &chat).await.remove(number + 1);
        assert_eq!(data["act"], json!(act.id.0));
        assert_eq!(act.state, ActState::Proposed, "{tool}");
        assert_eq!(act.payload["proposed"], json!(true), "{tool}");
        assert_eq!(
            act.payload["threads"].as_array().map(Vec::len),
            Some(26),
            "{tool}"
        );
        assert_eq!(
            act.payload["subjects"],
            json!([
                "Invoice 4100 is ready",
                "Invoice 4101 is ready",
                "Invoice 4102 is ready",
                "Invoice 4103 is ready",
                "Invoice 4104 is ready",
            ]),
            "{tool}"
        );
        let card = acts::card(&act).expect("a card");
        let mut asked = to_do.to_owned();
        asked[..1].make_ascii_uppercase();
        assert_eq!(card.title, format!("{asked}?"), "{tool}");
        assert_eq!(card.lines.len(), 6, "{tool}");
        assert_eq!(card.lines[0], "Invoice 4100 is ready", "{tool}");
        assert_eq!(card.lines[5], "and 21 more", "{tool}");
        let buttons: Vec<(Press, &str, Tone)> = card
            .buttons
            .iter()
            .map(|button| (button.press, button.label.as_str(), button.tone))
            .collect();
        assert_eq!(
            buttons,
            [
                (Press::Approve, verb, Tone::Primary),
                (Press::Decline, "Don't", Tone::Plain),
            ],
            "{tool}"
        );
        assert_eq!(
            acts::told(&act),
            Some(format!("Proposed: {to_do} (waiting)")),
            "{tool}"
        );
        assert_eq!(step_line(tool, &arguments, Some((true, ""))), line);
    }
    assert_eq!(
        looks(store, &all).await,
        before,
        "not one thread was changed"
    );
    assert_eq!(
        woken.load(Ordering::Relaxed),
        woken_by_25,
        "nothing is sent"
    );

    // The user stars one by hand, then approves the proposal to star: the 25 others are
    // starred, and Undo will leave the user's own star alone.
    store
        .apply(&[ThreadId::new(invoices[3].clone())], Mutation::Star)
        .await
        .expect("starred by hand");
    let star = recorded(store, &chat).await.remove(1);
    assert_eq!(star.kind, "star");
    let approval = mail_tools::approve(store, &star).await.expect("approved");
    assert_eq!(approval.threads.len(), 25);
    assert_eq!(approval.mutation, Mutation::Star);
    assert_eq!(approval.note, None);
    store
        .apply(&approval.threads, approval.mutation)
        .await
        .expect("starred");
    let mut approved = recorded(store, &chat).await.remove(1);
    approved.state = ActState::Approved;
    let card = acts::card(&approved).expect("a card");
    assert_eq!(card.title, "Starred 25 threads");
    assert_eq!(card.status, None);
    assert!(card.lines.is_empty());
    assert_eq!(card.buttons.len(), 1);
    assert_eq!(card.buttons[0].press, Press::Undo);
    assert_eq!(
        acts::told(&approved).as_deref(),
        Some("Proposed: star 25 threads (done)")
    );
    assert_eq!(take_back(store, &approved).await, 25);
    let starred: Vec<bool> = looks(store, &all)
        .await
        .iter()
        .map(|thread| thread.starred)
        .collect();
    let mut expected = vec![false; 26];
    expected[3] = true;
    assert_eq!(starred, expected, "only the user's own star is left");

    // An approval that was never carried out says so, and can still be undone.
    let mut stuck = recorded(store, &chat).await.remove(3);
    assert_eq!(stuck.kind, "done");
    stuck.state = ActState::Approved;
    let card = acts::card(&stuck).expect("a card");
    assert_eq!(card.status.as_deref(), Some("May not have finished"));
    assert_eq!(card.buttons[0].press, Press::Undo);
}

#[tokio::test]
async fn a_label_that_a_proposal_names_is_made_only_when_it_is_approved() {
    let mail = mailbox().await;
    let store = &mail.account.store;
    let invoices = invoices(&mail.account, 26).await;
    let (toolbox, chat, _) = mail.account.acting().await;

    let (_, data) = found(
        &toolbox,
        "label_threads",
        json!({ "thread_ids": invoices, "label": "Paid" }),
    )
    .await;
    assert_eq!(
        data["proposed"],
        json!(format!(
            "Proposed to the user: label 26 threads Paid. {DECIDES}"
        ))
    );
    assert_eq!(label_id(store, "Paid").await, None, "no label yet");
    let act = recorded(store, &chat).await.remove(0);
    assert_eq!(act.payload["label"], json!({ "id": null, "name": "Paid" }));
    assert_eq!(act.payload["created"], json!(true));
    let card = acts::card(&act).expect("a card");
    assert_eq!(card.title, "Label 26 threads Paid?");
    assert_eq!(card.lines[0], "The label Paid will be made");

    let approval = mail_tools::approve(store, &act).await.expect("approved");
    let paid = label_id(store, "Paid").await.expect("the label is made");
    assert_eq!(approval.threads.len(), 26);
    assert_eq!(approval.mutation, Mutation::AddLabel(paid.clone()));
    let approved = recorded(store, &chat).await.remove(0);
    assert_eq!(
        approved.payload["label"],
        json!({ "id": paid, "name": "Paid" })
    );
    assert_eq!(approved.payload["created"], json!(true));
}

#[tokio::test]
async fn more_than_500_ids_are_refused_by_every_tool() {
    let mail = mailbox().await;
    let store = &mail.account.store;
    let (toolbox, chat, woken) = mail.account.acting().await;
    let list = "\"thread_ids\" is required and must be a list of 1 to 500 texts.";
    let same = vec![mail.figma.clone(); 501];
    let calls = [
        ("mark_done", json!({})),
        ("label_threads", json!({ "label": "Receipts" })),
        ("snooze_threads", json!({ "until": "2026-11-20" })),
        ("propose_trash", json!({})),
    ];
    for (tool, arguments) in calls {
        for ids in [
            json!(made_up_ids(501)),
            json!(same),
            json!([]),
            json!("all"),
        ] {
            let mut arguments = arguments.clone();
            arguments["thread_ids"] = ids;
            assert_eq!(refused(&toolbox, tool, arguments).await, list, "{tool}");
        }
        // A thread the store doesn't have is refused by name, with a real one before it.
        let mut arguments = arguments.clone();
        arguments["thread_ids"] = json!([mail.figma, "19a4c0ffee51d2b7"]);
        assert_eq!(
            refused(&toolbox, tool, arguments.clone()).await,
            "No thread with the id \"19a4c0ffee51d2b7\" is stored. Search for it first.",
            "{tool}"
        );
        arguments["thread_ids"] = json!([mail.figma]);
        arguments["everything"] = json!(true);
        assert_eq!(
            refused(&toolbox, tool, arguments).await,
            "\"everything\" isn't an argument of this tool.",
            "{tool}"
        );
    }
    let now = looks(store, &[&mail.figma]).await;
    assert!(!now[0].done && !now[0].trashed && now[0].reminder.is_none());
    assert!(recorded(store, &chat).await.is_empty());
    assert_eq!(woken.load(Ordering::Relaxed), 0);
}

#[test]
fn step_lines_of_the_mail_tools_say_how_many_threads_and_nothing_of_them() {
    let two = json!(["18c2a91f0b3d77e4", "18c3b07d5e1a9c42"]);
    let cases = [
        ("mark_done", json!({}), "Marked 2 threads done"),
        (
            "mark_done",
            json!({ "done": false }),
            "Marked 2 threads not done",
        ),
        (
            "label_threads",
            json!({ "label": "Renewals · failed" }),
            "Labelled 2 threads",
        ),
        (
            "label_threads",
            json!({ "label": "Renewals", "remove": true }),
            "Took a label off 2 threads",
        ),
        (
            "snooze_threads",
            json!({ "until": "2026-11-20" }),
            "Snoozed 2 threads",
        ),
        (
            "propose_trash",
            json!({}),
            "Proposed to move 2 threads to Trash",
        ),
    ];
    for (tool, mut arguments, line) in cases {
        arguments["thread_ids"] = two.clone();
        assert_eq!(step_line(tool, &arguments, None), line, "{tool}");
        assert_eq!(
            step_line(&format!("mcp__exo__{tool}"), &arguments, Some((true, ""))),
            line,
            "{tool}"
        );
    }
    assert_eq!(
        step_line(
            "propose_trash",
            &json!({ "thread_ids": two }),
            Some((false, "failed"))
        ),
        "Tried to move 2 threads to Trash · failed"
    );
    assert_eq!(
        step_line(
            "snooze_threads",
            &json!({ "thread_ids": two, "until": "never" }),
            Some((false, "failed"))
        ),
        "Tried to snooze 2 threads · failed"
    );
    let note = json!({ "thread_id": "18c2a91f0b3d77e4", "text": "Renews Dec 14 for $180." });
    assert_eq!(step_line("add_note", &note, None), "Added a note");
    assert_eq!(
        step_line("add_note", &note, Some((false, "failed"))),
        "Tried to add a note · failed"
    );
    // More than 25 threads are only proposed, and the line says so.
    let many = json!({ "thread_ids": made_up_ids(26) });
    assert_eq!(
        step_line("star_threads", &many, Some((true, ""))),
        "Proposed to star 26 threads"
    );
    assert_eq!(
        step_line("mark_done", &many, None),
        "Proposed to mark 26 threads done"
    );
}
