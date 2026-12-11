//! The agent's acts: kept in the account's store by chat, in the order they were made, moved from
//! one state to another once however many callers ask, and deleted with their chat.

use crate::support;

use exo_store::{
    Act, ActId, ActState, Chat, ChatId, ChatMessage, ChatRole, ChatState, NewAct, NewChatMessage,
    Store,
};
use jiff::Timestamp;
use serde_json::{Value, json};
use support::{ACCOUNT, Harness};

/// `minutes` after the morning the chats here are started on.
fn at(minutes: i64) -> Timestamp {
    let morning: Timestamp = "2026-12-08T09:30:00Z".parse().expect("a time");
    morning
        .checked_add(jiff::SignedDuration::from_mins(minutes))
        .expect("a time")
}

/// A chat titled `title` with the user's question and the answer the agent is working on.
async fn chat(store: &Store, title: &str) -> (Chat, ChatMessage) {
    let chat = store.create_chat(title, at(0)).await.expect("creates");
    for (role, text, state) in [
        (
            ChatRole::User,
            "star the renewal emails I haven't answered and draft a reply to Lena",
            ChatState::Done,
        ),
        (ChatRole::Assistant, "", ChatState::Running),
    ] {
        store
            .add_chat_message(
                &chat.id,
                NewChatMessage {
                    role,
                    text: text.to_owned(),
                    context: Vec::new(),
                    state,
                },
                at(1),
            )
            .await
            .expect("adds")
            .expect("the chat is there");
    }
    let answer = store
        .chat_messages(&chat.id)
        .await
        .expect("reads")
        .expect("the chat is there")
        .pop()
        .expect("the answer");
    (chat, answer)
}

/// What starring two renewal threads records: the threads, and what each was before.
fn starred() -> Value {
    json!({
        "starred": true,
        "threads": [
            {"id": "18c2a91f0b3d77e4", "subject": "Figma renewal on January 4", "was": false},
            {"id": "18c2a91f0b3d77e9", "subject": "Lease renewal: 41 Alder St", "was": false}
        ]
    })
}

/// What a proposal to send a reply records: everything its card shows.
fn reply() -> Value {
    json!({
        "draft": "r-4417902355187214",
        "to": ["Lena Ortiz <lena@ortizproperty.com>"],
        "subject": "Re: Lease renewal: 41 Alder St",
        "body": "Hi Lena,\n\nThursday at 4 works for the walkthrough.\n\nMaya"
    })
}

/// An act of `kind` to record for `answer` of `chat`.
fn new(chat: &Chat, answer: &ChatMessage, kind: &str, state: ActState, payload: Value) -> NewAct {
    NewAct {
        chat: chat.id.clone(),
        message: answer.id.clone(),
        kind: kind.to_owned(),
        state,
        payload,
    }
}

async fn add(store: &Store, new: NewAct, minutes: i64) -> Act {
    store
        .add_act(new, at(minutes))
        .await
        .expect("adds")
        .expect("the chat and its answer are there")
}

async fn read(store: &Store, id: &ActId) -> Act {
    store
        .act(id)
        .await
        .expect("reads")
        .expect("the act is there")
}

/// The file of the account's database.
fn database(harness: &Harness) -> rusqlite::Connection {
    rusqlite::Connection::open(harness.dir.path().join(format!("{ACCOUNT}.sqlite3")))
        .expect("opens the store")
}

/// How many acts the account's database has.
fn rows(harness: &Harness) -> i64 {
    database(harness)
        .query_row("SELECT count(*) FROM agent_acts", [], |row| {
            row.get::<_, i64>(0)
        })
        .expect("counts")
}

#[tokio::test]
async fn acts_are_numbered_in_the_order_they_were_made_and_read_back_whole() {
    let harness = Harness::synced().await;
    let store = &harness.store;
    let (renewals, answer) = chat(store, "Renewals to answer").await;
    assert_eq!(
        store.chat_acts(&renewals.id).await.expect("reads"),
        Vec::<Act>::new(),
        "a new chat has none"
    );

    let star = add(
        store,
        new(&renewals, &answer, "star", ActState::Doing, starred()),
        2,
    )
    .await;
    let send = add(
        store,
        new(&renewals, &answer, "send", ActState::Proposed, reply()),
        3,
    )
    .await;
    let trash = add(
        store,
        new(
            &renewals,
            &answer,
            "trash",
            ActState::Proposed,
            json!({"threads": [{"id": "18c2a91f0b3d77f2", "subject": "Your Notion receipt"}]}),
        ),
        3,
    )
    .await;

    for act in [&star, &send, &trash] {
        assert_eq!(act.id.0.len(), 16, "{:?}", act.id);
        assert!(
            act.id
                .0
                .chars()
                .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c)),
            "16 lower-case hex digits: {:?}",
            act.id
        );
    }
    assert_ne!(star.id, send.id);
    assert_eq!(
        star,
        Act {
            id: star.id.clone(),
            chat: renewals.id.clone(),
            message: answer.id.clone(),
            number: 1,
            kind: "star".to_owned(),
            state: ActState::Doing,
            payload: starred(),
            note: None,
            created: at(2),
            decided: None,
        },
        "as it was recorded"
    );
    assert_eq!(
        (send.number, trash.number),
        (2, 3),
        "one more than the last"
    );

    assert_eq!(
        store.chat_acts(&renewals.id).await.expect("reads"),
        [star, send.clone(), trash],
        "in the order they were made"
    );
    assert_eq!(read(store, &send.id).await, send, "and one by its id");
    assert_eq!(
        store
            .act(&ActId("0000000000000000".to_owned()))
            .await
            .expect("reads"),
        None,
        "there is no such act"
    );
}

#[tokio::test]
async fn a_chat_reads_only_its_own_acts_and_numbers_them_itself() {
    let harness = Harness::synced().await;
    let store = &harness.store;
    let (renewals, answer) = chat(store, "Renewals to answer").await;
    let (monday, prep) = chat(store, "Prep for Monday").await;

    let star = add(
        store,
        new(&renewals, &answer, "star", ActState::Done, starred()),
        2,
    )
    .await;
    let read_all = add(
        store,
        new(
            &monday,
            &prep,
            "read",
            ActState::Done,
            json!({"read": true, "threads": [{"id": "18c2a91f0b3d7801", "was": true}]}),
        ),
        3,
    )
    .await;
    let send = add(
        store,
        new(&renewals, &answer, "send", ActState::Proposed, reply()),
        4,
    )
    .await;

    assert_eq!(
        (star.number, read_all.number, send.number),
        (1, 1, 2),
        "each chat counts its own"
    );
    assert_eq!(
        store.chat_acts(&renewals.id).await.expect("reads"),
        [star, send]
    );
    assert_eq!(
        store.chat_acts(&monday.id).await.expect("reads"),
        [read_all]
    );
    assert_eq!(
        store
            .chat_acts(&ChatId("0000000000000000".to_owned()))
            .await
            .expect("reads"),
        Vec::<Act>::new(),
        "and a chat that isn't there has none"
    );
}

#[tokio::test]
async fn an_act_moves_only_from_a_state_it_is_in() {
    let harness = Harness::synced().await;
    let store = &harness.store;
    let (renewals, answer) = chat(store, "Renewals to answer").await;
    let send = add(
        store,
        new(&renewals, &answer, "send", ActState::Proposed, reply()),
        2,
    )
    .await;

    // Undo is for what was done, and this was only proposed.
    assert!(
        !store
            .move_act(
                &send.id,
                &[ActState::Done, ActState::Doing],
                ActState::Undone,
                Some("Taken back"),
                at(3),
            )
            .await
            .expect("is refused quietly")
    );
    assert!(
        !store
            .move_act(&send.id, &[], ActState::Approved, None, at(3))
            .await
            .expect("is refused quietly"),
        "from no state at all"
    );
    assert_eq!(
        read(store, &send.id).await,
        send,
        "the state, the note and the time are as they were"
    );

    assert!(
        store
            .move_act(
                &send.id,
                &[ActState::Proposed],
                ActState::Approved,
                None,
                at(4)
            )
            .await
            .expect("moves")
    );
    let approved = read(store, &send.id).await;
    assert_eq!(
        (approved.state, approved.note.as_deref(), approved.decided),
        (ActState::Approved, None, Some(at(4)))
    );

    // A second press of Send, or of Don't send, finds it decided.
    for to in [ActState::Approved, ActState::Declined] {
        assert!(
            !store
                .move_act(&send.id, &[ActState::Proposed], to, Some("Not sent"), at(5))
                .await
                .expect("is refused quietly"),
            "{to:?}"
        );
    }
    assert_eq!(read(store, &send.id).await, approved);
    assert!(
        !store
            .move_act(
                &ActId("0000000000000000".to_owned()),
                &[ActState::Proposed],
                ActState::Approved,
                None,
                at(5)
            )
            .await
            .expect("is refused quietly"),
        "an act that isn't there"
    );
    assert_eq!(rows(&harness), 1, "and none is made for it");
}

#[tokio::test]
async fn the_note_and_the_time_it_was_decided_are_stored() {
    let harness = Harness::synced().await;
    let store = &harness.store;
    let (renewals, answer) = chat(store, "Renewals to answer").await;
    let send = add(
        store,
        new(&renewals, &answer, "send", ActState::Proposed, reply()),
        2,
    )
    .await;
    assert_eq!((send.note.as_deref(), send.decided), (None, None));

    assert!(
        store
            .move_act(
                &send.id,
                &[ActState::Proposed],
                ActState::Approved,
                Some("Sending to Lena Ortiz"),
                at(6)
            )
            .await
            .expect("moves")
    );
    let approved = read(store, &send.id).await;
    assert_eq!(
        (approved.state, approved.note.as_deref(), approved.decided),
        (
            ActState::Approved,
            Some("Sending to Lena Ortiz"),
            Some(at(6))
        )
    );

    // A move without a note keeps the one it had, and a move with one replaces it.
    assert!(
        store
            .move_act(
                &send.id,
                &[ActState::Approved],
                ActState::Approved,
                None,
                at(7)
            )
            .await
            .expect("moves")
    );
    let kept = read(store, &send.id).await;
    assert_eq!(
        (kept.note.as_deref(), kept.decided),
        (Some("Sending to Lena Ortiz"), Some(at(7)))
    );
    assert!(
        store
            .move_act(
                &send.id,
                &[ActState::Approved],
                ActState::Failed,
                Some("This changed after it was proposed. Ask again."),
                at(8)
            )
            .await
            .expect("moves")
    );
    let failed = read(store, &send.id).await;
    assert_eq!(
        (failed.state, failed.note.as_deref(), failed.decided),
        (
            ActState::Failed,
            Some("This changed after it was proposed. Ask again."),
            Some(at(8))
        )
    );
    assert_eq!(
        (failed.created, &failed.payload, failed.number),
        (at(2), &reply(), 1),
        "the rest is as it was recorded"
    );
}

#[tokio::test]
async fn two_presses_at_once_move_an_act_once() {
    let harness = Harness::synced().await;
    let store = &harness.store;
    let (renewals, answer) = chat(store, "Renewals to answer").await;

    // Send pressed in two tabs.
    let send = add(
        store,
        new(&renewals, &answer, "send", ActState::Proposed, reply()),
        2,
    )
    .await;
    let (one, other) = tokio::join!(
        store.move_act(
            &send.id,
            &[ActState::Proposed],
            ActState::Approved,
            Some("first tab"),
            at(3)
        ),
        store.move_act(
            &send.id,
            &[ActState::Proposed],
            ActState::Approved,
            Some("second tab"),
            at(4)
        ),
    );
    let (one, other) = (one.expect("answers"), other.expect("answers"));
    assert!(one != other, "one of them moved it: {one} {other}");
    let approved = read(store, &send.id).await;
    assert_eq!(approved.state, ActState::Approved);
    assert_eq!(
        (approved.note.as_deref(), approved.decided),
        if one {
            (Some("first tab"), Some(at(3)))
        } else {
            (Some("second tab"), Some(at(4)))
        },
        "and the one that lost wrote nothing"
    );

    // Send in one tab and Don't send in the other: whichever is first decides.
    let trash = add(
        store,
        new(
            &renewals,
            &answer,
            "trash",
            ActState::Proposed,
            json!({"threads": [{"id": "18c2a91f0b3d77f2", "subject": "Your Notion receipt"}]}),
        ),
        5,
    )
    .await;
    let (yes, no) = tokio::join!(
        store.move_act(
            &trash.id,
            &[ActState::Proposed],
            ActState::Approved,
            None,
            at(6)
        ),
        store.move_act(
            &trash.id,
            &[ActState::Proposed],
            ActState::Declined,
            None,
            at(6)
        ),
    );
    let (yes, no) = (yes.expect("answers"), no.expect("answers"));
    assert!(yes != no, "one of them decided: {yes} {no}");
    assert_eq!(
        read(store, &trash.id).await.state,
        if yes {
            ActState::Approved
        } else {
            ActState::Declined
        }
    );

    // Many at once, from tasks of their own.
    let star = add(
        store,
        new(&renewals, &answer, "star", ActState::Done, starred()),
        7,
    )
    .await;
    let mut presses = Vec::new();
    for _ in 0..8 {
        let (store, id) = (store.clone(), star.id.clone());
        presses.push(tokio::spawn(async move {
            store
                .move_act(
                    &id,
                    &[ActState::Done, ActState::Doing],
                    ActState::Undone,
                    None,
                    at(8),
                )
                .await
                .expect("answers")
        }));
    }
    let mut moved = 0;
    for press in presses {
        if press.await.expect("runs") {
            moved += 1;
        }
    }
    assert_eq!(moved, 1, "undone once");
}

#[tokio::test]
async fn a_payload_is_replaced_whole() {
    let harness = Harness::synced().await;
    let store = &harness.store;
    let (renewals, answer) = chat(store, "Renewals to answer").await;
    let star = add(
        store,
        new(
            &renewals,
            &answer,
            "star",
            ActState::Doing,
            json!({"starred": true, "threads": []}),
        ),
        2,
    )
    .await;
    let other = add(
        store,
        new(&renewals, &answer, "send", ActState::Proposed, reply()),
        2,
    )
    .await;

    store
        .set_act_payload(&star.id, &starred())
        .await
        .expect("writes");
    assert_eq!(
        read(store, &star.id).await,
        Act {
            payload: starred(),
            ..star.clone()
        },
        "the payload and nothing else"
    );
    assert_eq!(read(store, &other.id).await, other, "nor another act's");

    // One too big to keep leaves the one it had.
    let huge = json!({"body": "é".repeat(140 * 1024)});
    store
        .set_act_payload(&star.id, &huge)
        .await
        .expect("is refused quietly");
    assert_eq!(read(store, &star.id).await.payload, starred());

    store
        .set_act_payload(&ActId("0000000000000000".to_owned()), &starred())
        .await
        .expect("an act that isn't there is left gone");
    assert_eq!(rows(&harness), 2);
}

#[tokio::test]
async fn deleting_a_chat_deletes_its_acts_and_no_others() {
    let harness = Harness::synced().await;
    let store = &harness.store;
    let (renewals, answer) = chat(store, "Renewals to answer").await;
    let (monday, prep) = chat(store, "Prep for Monday").await;
    let star = add(
        store,
        new(&renewals, &answer, "star", ActState::Done, starred()),
        2,
    )
    .await;
    let send = add(
        store,
        new(&renewals, &answer, "send", ActState::Proposed, reply()),
        3,
    )
    .await;
    let kept = add(
        store,
        new(&monday, &prep, "star", ActState::Done, starred()),
        4,
    )
    .await;
    assert_eq!(rows(&harness), 3);

    store.delete_chat(&renewals.id).await.expect("deletes");
    assert_eq!(rows(&harness), 1, "its acts go with it");
    for id in [&star.id, &send.id] {
        assert_eq!(store.act(id).await.expect("reads"), None);
    }
    assert!(
        store
            .chat_acts(&renewals.id)
            .await
            .expect("reads")
            .is_empty()
    );
    assert_eq!(
        store.chat_acts(&monday.id).await.expect("reads"),
        std::slice::from_ref(&kept),
        "the other chat's is as it was"
    );

    // A press on a card of the deleted chat, and a run still going for it, change nothing.
    assert!(
        !store
            .move_act(
                &send.id,
                &[ActState::Proposed],
                ActState::Approved,
                None,
                at(5)
            )
            .await
            .expect("is refused quietly")
    );
    store
        .set_act_payload(&star.id, &starred())
        .await
        .expect("changes nothing");
    assert_eq!(
        store
            .add_act(
                new(&renewals, &answer, "star", ActState::Doing, starred()),
                at(5)
            )
            .await
            .expect("is refused quietly"),
        None
    );
    assert_eq!(rows(&harness), 1);
    assert_eq!(read(store, &kept.id).await, kept);
}

#[tokio::test]
async fn an_act_needs_its_chat_and_its_answer() {
    let harness = Harness::synced().await;
    let store = &harness.store;
    let (renewals, answer) = chat(store, "Renewals to answer").await;
    let (monday, prep) = chat(store, "Prep for Monday").await;

    let missing_chat = NewAct {
        chat: ChatId("0000000000000000".to_owned()),
        ..new(&renewals, &answer, "star", ActState::Doing, starred())
    };
    let missing_answer = NewAct {
        message: "0000000000000000".to_owned(),
        ..new(&renewals, &answer, "star", ActState::Doing, starred())
    };
    // An answer of another chat is not this chat's answer.
    let anothers_answer = NewAct {
        message: prep.id.clone(),
        ..new(&renewals, &answer, "star", ActState::Doing, starred())
    };
    for (refused, why) in [
        (missing_chat, "no such chat"),
        (missing_answer, "no such answer"),
        (anothers_answer, "another chat's answer"),
    ] {
        assert_eq!(
            store
                .add_act(refused, at(2))
                .await
                .expect("is refused quietly"),
            None,
            "{why}"
        );
    }
    assert_eq!(rows(&harness), 0, "and nothing was written");
    assert!(
        store
            .chat_acts(&renewals.id)
            .await
            .expect("reads")
            .is_empty()
    );
    assert!(store.chat_acts(&monday.id).await.expect("reads").is_empty());
}

#[tokio::test]
async fn a_payload_over_256_kib_is_refused() {
    let harness = Harness::synced().await;
    let store = &harness.store;
    let (renewals, answer) = chat(store, "Renewals to answer").await;

    // A JSON string of `n` letters is `n + 2` bytes, and the object around it 9 more.
    let body = |bytes: usize| json!({"body": "a".repeat(bytes - 11)});
    let (fits, over) = (body(256 * 1024), body(256 * 1024 + 1));
    assert_eq!(
        (fits.to_string().len(), over.to_string().len()),
        (262_144, 262_145)
    );

    assert_eq!(
        store
            .add_act(
                new(&renewals, &answer, "draft", ActState::Doing, over),
                at(2)
            )
            .await
            .expect("is refused quietly"),
        None,
        "one byte over"
    );
    assert_eq!(rows(&harness), 0);

    let kept = add(
        store,
        new(&renewals, &answer, "draft", ActState::Doing, fits.clone()),
        2,
    )
    .await;
    assert_eq!(
        read(store, &kept.id).await.payload,
        fits,
        "256 KiB exactly is kept"
    );

    // Characters of more than one byte count by their bytes.
    assert_eq!(
        store
            .add_act(
                new(
                    &renewals,
                    &answer,
                    "draft",
                    ActState::Doing,
                    json!({"body": "é".repeat(140 * 1024)})
                ),
                at(3)
            )
            .await
            .expect("is refused quietly"),
        None
    );
    assert_eq!(rows(&harness), 1);
}

#[tokio::test]
async fn a_state_this_exo_does_not_know_reads_as_failed() {
    let harness = Harness::synced().await;
    let store = &harness.store;
    let (renewals, answer) = chat(store, "Renewals to answer").await;
    let send = add(
        store,
        new(&renewals, &answer, "send", ActState::Proposed, reply()),
        2,
    )
    .await;

    // As a later Exo might have left it.
    let changed = database(&harness)
        .execute(
            "UPDATE agent_acts SET state = 'sending' WHERE id = ?1",
            [send.id.0.as_str()],
        )
        .expect("writes");
    assert_eq!(changed, 1);

    assert_eq!(read(store, &send.id).await.state, ActState::Failed);
    assert_eq!(
        store
            .chat_acts(&renewals.id)
            .await
            .expect("reads")
            .iter()
            .map(|act| act.state)
            .collect::<Vec<_>>(),
        [ActState::Failed]
    );
    for to in [ActState::Approved, ActState::Declined] {
        assert!(
            !store
                .move_act(&send.id, &[ActState::Proposed], to, None, at(3))
                .await
                .expect("is refused quietly"),
            "it can't be decided as if it were still proposed: {to:?}"
        );
    }
    assert!(
        !store
            .move_act(
                &send.id,
                &[ActState::Done, ActState::Doing],
                ActState::Undone,
                None,
                at(3)
            )
            .await
            .expect("is refused quietly"),
        "nor taken back as if it were done"
    );
}

#[tokio::test]
async fn act_writes_do_not_tick_the_stores_changes() {
    let harness = Harness::synced().await;
    let store = &harness.store;
    let (renewals, answer) = chat(store, "Renewals to answer").await;
    let before = *store.changes().borrow();

    let star = add(
        store,
        new(
            &renewals,
            &answer,
            "star",
            ActState::Doing,
            json!({"starred": true, "threads": []}),
        ),
        2,
    )
    .await;
    store
        .set_act_payload(&star.id, &starred())
        .await
        .expect("writes");
    assert!(
        store
            .move_act(&star.id, &[ActState::Doing], ActState::Done, None, at(3))
            .await
            .expect("moves")
    );
    assert!(
        store
            .move_act(
                &star.id,
                &[ActState::Done, ActState::Doing],
                ActState::Undone,
                Some("Took back 2 of 2"),
                at(4)
            )
            .await
            .expect("moves")
    );
    store.delete_chat(&renewals.id).await.expect("deletes");

    assert_eq!(
        *store.changes().borrow(),
        before,
        "the mail list has nothing to read again for an act"
    );
}
