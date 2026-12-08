//! The agent's chats: kept in the account's store, in order, apart from the mail's own changes,
//! and read as stopped when the app quit while one ran.

use crate::support;

use exo_store::{
    Chat, ChatId, ChatMessage, ChatRole, ChatState, NewChatMessage, StepOutcome, Store, ThreadId,
};
use jiff::Timestamp;
use serde_json::json;
use support::{ACCOUNT, Harness};

/// `minutes` after the morning the chats here are started on.
fn at(minutes: i64) -> Timestamp {
    let morning: Timestamp = "2026-12-06T09:30:00Z".parse().expect("a time");
    morning
        .checked_add(jiff::SignedDuration::from_mins(minutes))
        .expect("a time")
}

/// The user's question.
fn question(text: &str) -> NewChatMessage {
    NewChatMessage {
        role: ChatRole::User,
        text: text.to_owned(),
        context: Vec::new(),
        state: ChatState::Done,
    }
}

/// An answer about to be worked on.
fn answer(text: &str) -> NewChatMessage {
    NewChatMessage {
        role: ChatRole::Assistant,
        text: text.to_owned(),
        context: Vec::new(),
        state: ChatState::Running,
    }
}

async fn titles(store: &Store) -> Vec<String> {
    store
        .chats()
        .await
        .expect("lists")
        .into_iter()
        .map(|chat| chat.title)
        .collect()
}

async fn create(store: &Store, title: &str, minutes: i64) -> Chat {
    store
        .create_chat(title, at(minutes))
        .await
        .expect("creates")
}

async fn add(store: &Store, chat: &ChatId, new: NewChatMessage, minutes: i64) -> ChatMessage {
    store
        .add_chat_message(chat, new, at(minutes))
        .await
        .expect("adds")
        .expect("the chat is there")
}

async fn messages(store: &Store, chat: &ChatId) -> Vec<ChatMessage> {
    store
        .chat_messages(chat)
        .await
        .expect("reads")
        .expect("the chat is there")
}

/// How many rows `table` has in the account's database.
fn rows(harness: &Harness, table: &str) -> i64 {
    rusqlite::Connection::open(harness.dir.path().join(format!("{ACCOUNT}.sqlite3")))
        .and_then(|db| {
            db.query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
                row.get::<_, i64>(0)
            })
        })
        .expect("counts")
}

#[tokio::test]
async fn a_chat_is_created_listed_renamed_and_deleted() {
    let harness = Harness::synced().await;
    let store = &harness.store;
    assert!(titles(store).await.is_empty(), "a new store has no chats");

    let renewals = create(store, "Renewals to answer", 0).await;
    let monday = create(store, "Prep for Monday", 5).await;
    assert_eq!(renewals.id.0.len(), 16, "{:?}", renewals.id);
    assert!(
        renewals
            .id
            .0
            .chars()
            .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c)),
        "16 lower-case hex digits: {:?}",
        renewals.id
    );
    assert_ne!(renewals.id, monday.id);
    assert_eq!(
        (renewals.created, renewals.updated),
        (at(0), at(0)),
        "started when it was made"
    );
    assert_eq!(
        titles(store).await,
        ["Prep for Monday", "Renewals to answer"],
        "the newest first"
    );
    assert_eq!(
        store.chats().await.expect("lists")[1],
        renewals,
        "as it was made"
    );

    store
        .rename_chat(&monday.id, "Monday prep")
        .await
        .expect("renames");
    assert_eq!(titles(store).await, ["Monday prep", "Renewals to answer"]);
    store
        .rename_chat(&monday.id, "  \n ")
        .await
        .expect("an empty title is ignored");
    assert_eq!(titles(store).await, ["Monday prep", "Renewals to answer"]);

    store.delete_chat(&renewals.id).await.expect("deletes");
    assert_eq!(titles(store).await, ["Monday prep"]);
    assert_eq!(
        store.chat_messages(&renewals.id).await.expect("reads"),
        None,
        "there is no such chat any more"
    );
    assert_eq!(
        store.chat_messages(&monday.id).await.expect("reads"),
        Some(Vec::new()),
        "the other is there, with nothing said yet"
    );
    store
        .delete_chat(&renewals.id)
        .await
        .expect("deleting it twice is fine");
    store
        .rename_chat(&renewals.id, "Renewals")
        .await
        .expect("renaming a deleted chat changes nothing");
    assert_eq!(titles(store).await, ["Monday prep"]);
}

#[tokio::test]
async fn messages_and_steps_come_back_in_order() {
    let harness = Harness::synced().await;
    let store = &harness.store;
    let chat = create(store, "Renewals to answer", 0).await;
    let lease = ThreadId::new("18c2a91f0b3d77e4");
    let asked = add(
        store,
        &chat.id,
        NewChatMessage {
            context: vec![lease.clone()],
            ..question("are there renewal emails I haven't responded to?")
        },
        1,
    )
    .await;
    let answered = add(store, &chat.id, answer(""), 1).await;
    assert_eq!((asked.number, answered.number), (1, 2));
    assert_ne!(asked.id, answered.id);

    let search = json!({"query": "renewal"});
    let read = json!({"thread_id": "18c2a91f0b3d77e4"});
    let first = store
        .start_chat_step(&answered.id, "search_mail", &search)
        .await
        .expect("starts");
    let found = StepOutcome {
        ok: true,
        summary: "3 threads".to_owned(),
        cut_short: false,
    };
    store
        .finish_chat_step(&answered.id, 1, found.clone())
        .await
        .expect("finishes");
    let second = store
        .start_chat_step(&answered.id, "read_thread", &read)
        .await
        .expect("starts");
    assert_eq!((first, second), (Some(1), Some(2)));
    store
        .set_chat_text(&answered.id, "Three renewals are")
        .await
        .expect("writes");

    let stored = messages(store, &chat.id).await;
    assert_eq!(
        stored
            .iter()
            .map(|message| (message.number, message.role, message.state))
            .collect::<Vec<_>>(),
        [
            (1, ChatRole::User, ChatState::Done),
            (2, ChatRole::Assistant, ChatState::Running)
        ]
    );
    assert_eq!(stored[0], asked, "the question, as it was added");
    assert_eq!(stored[0].context, [lease], "with the thread it was about");
    assert_eq!(stored[0].at, at(1));
    assert_eq!(stored[1].text, "Three renewals are");
    assert_eq!(
        stored[1]
            .steps
            .iter()
            .map(|step| (step.number, step.tool.as_str(), &step.arguments))
            .collect::<Vec<_>>(),
        [(1, "search_mail", &search), (2, "read_thread", &read)]
    );
    assert_eq!(stored[1].steps[0].outcome, Some(found));
    assert_eq!(stored[1].steps[1].outcome, None, "the second still runs");

    store
        .finish_chat_message(
            &answered.id,
            ChatState::Failed,
            "Three renewals are",
            Some("Claude Code failed: it went quiet for 2 minutes, so it was stopped"),
            at(3),
        )
        .await
        .expect("finishes");
    let stored = messages(store, &chat.id).await;
    assert_eq!(stored[1].state, ChatState::Failed);
    assert_eq!(
        stored[1].note.as_deref(),
        Some("Claude Code failed: it went quiet for 2 minutes, so it was stopped")
    );
    assert_eq!(stored[1].steps.len(), 2, "its steps stay");
    assert_eq!(stored[0].note, None);
}

#[tokio::test]
async fn a_message_left_running_by_an_earlier_launch_reads_as_stopped() {
    let mut harness = Harness::synced().await;
    let chat = create(&harness.store, "Renewals to answer", 0).await;
    add(
        &harness.store,
        &chat.id,
        question("are there renewal emails I haven't responded to?"),
        1,
    )
    .await;
    let running = add(&harness.store, &chat.id, answer("Three renewals are"), 1).await;
    harness
        .store
        .start_chat_step(&running.id, "search_mail", &json!({"query": "renewal"}))
        .await
        .expect("starts");
    let before = messages(&harness.store, &chat.id).await;
    assert_eq!(
        before[1].state,
        ChatState::Running,
        "it runs in this launch"
    );
    // A second tab of the account shares the store, so it reads the run as running too.
    assert_eq!(
        messages(&harness.store.clone(), &chat.id).await[1].state,
        ChatState::Running
    );

    harness.reopen().await;
    let after = messages(&harness.store, &chat.id).await;
    assert_eq!(
        after[1].state,
        ChatState::Stopped,
        "the app quit while it ran"
    );
    assert_eq!(
        after[1].text, "Three renewals are",
        "what it had said stays"
    );
    assert_eq!(after[1].steps.len(), 1);
    assert_eq!(
        after[1].steps[0].outcome, None,
        "its unfinished step never finished"
    );
    assert_eq!(after[0].state, ChatState::Done, "the question is as it was");

    // An answer started in this launch runs, beside the one the earlier launch left.
    let again = add(&harness.store, &chat.id, answer(""), 2).await;
    let now = messages(&harness.store, &chat.id).await;
    assert_eq!(
        now.iter()
            .map(|message| (message.number, message.state))
            .collect::<Vec<_>>(),
        [
            (1, ChatState::Done),
            (2, ChatState::Stopped),
            (3, ChatState::Running)
        ]
    );
    harness
        .store
        .finish_chat_message(
            &again.id,
            ChatState::Done,
            "Three renewals are waiting.",
            None,
            at(3),
        )
        .await
        .expect("finishes");
    harness.reopen().await;
    assert_eq!(
        messages(&harness.store, &chat.id).await[2].state,
        ChatState::Done,
        "a finished answer stays finished"
    );
}

#[tokio::test]
async fn adding_a_message_moves_its_chat_to_the_top() {
    let harness = Harness::synced().await;
    let store = &harness.store;
    let renewals = create(store, "Renewals to answer", 0).await;
    create(store, "Prep for Monday", 5).await;
    assert_eq!(
        titles(store).await,
        ["Prep for Monday", "Renewals to answer"]
    );

    let running = add(store, &renewals.id, answer(""), 10).await;
    assert_eq!(
        titles(store).await,
        ["Renewals to answer", "Prep for Monday"]
    );
    let chats = store.chats().await.expect("lists");
    assert_eq!(
        (chats[0].created, chats[0].updated),
        (at(0), at(10)),
        "it was started when it was, and last added to now"
    );

    // An answer that arrives is news too.
    let monday = chats[1].id.clone();
    let prep = add(store, &monday, answer(""), 11).await;
    assert_eq!(
        titles(store).await,
        ["Prep for Monday", "Renewals to answer"]
    );
    store
        .finish_chat_message(
            &running.id,
            ChatState::Done,
            "Three renewals are waiting.",
            None,
            at(12),
        )
        .await
        .expect("finishes");
    assert_eq!(
        titles(store).await,
        ["Renewals to answer", "Prep for Monday"]
    );
    // Its text arriving a piece at a time isn't.
    store
        .set_chat_text(&prep.id, "Monday has")
        .await
        .expect("writes");
    assert_eq!(
        titles(store).await,
        ["Renewals to answer", "Prep for Monday"]
    );
}

#[tokio::test]
async fn deleting_a_chat_removes_its_messages_and_steps() {
    let harness = Harness::synced().await;
    let store = &harness.store;
    let chat = create(store, "Renewals to answer", 0).await;
    let kept = create(store, "Prep for Monday", 1).await;
    add(
        store,
        &chat.id,
        question("are there renewal emails I haven't responded to?"),
        2,
    )
    .await;
    let running = add(store, &chat.id, answer("Three renewals are"), 2).await;
    store
        .start_chat_step(&running.id, "search_mail", &json!({"query": "renewal"}))
        .await
        .expect("starts");
    assert_eq!(
        (
            rows(&harness, "agent_messages"),
            rows(&harness, "agent_steps")
        ),
        (2, 1)
    );

    store.delete_chat(&chat.id).await.expect("deletes");
    assert_eq!(
        (
            rows(&harness, "agent_messages"),
            rows(&harness, "agent_steps")
        ),
        (0, 0),
        "its messages and steps go with it"
    );

    // What a run still going writes after that changes nothing.
    assert_eq!(
        store
            .add_chat_message(&chat.id, answer("Three renewals"), at(3))
            .await
            .expect("is refused quietly"),
        None
    );
    assert_eq!(
        store
            .start_chat_step(
                &running.id,
                "read_thread",
                &json!({"thread_id": "18c2a91f0b3d77e4"})
            )
            .await
            .expect("is refused quietly"),
        None
    );
    store
        .set_chat_text(&running.id, "Three renewals are waiting")
        .await
        .expect("changes nothing");
    store
        .finish_chat_step(
            &running.id,
            1,
            StepOutcome {
                ok: true,
                summary: "3 threads".to_owned(),
                cut_short: false,
            },
        )
        .await
        .expect("changes nothing");
    store
        .finish_chat_message(
            &running.id,
            ChatState::Done,
            "Three renewals are waiting.",
            None,
            at(4),
        )
        .await
        .expect("changes nothing");
    assert_eq!(
        (
            rows(&harness, "agent_chats"),
            rows(&harness, "agent_messages"),
            rows(&harness, "agent_steps")
        ),
        (1, 0, 0),
        "only the other chat is left"
    );
    assert_eq!(
        store.chats().await.expect("lists"),
        [kept],
        "and it is as it was"
    );
}

#[tokio::test]
async fn a_title_is_one_line_of_at_most_80_characters() {
    let harness = Harness::synced().await;
    let store = &harness.store;
    let chat = create(store, "Renewals\nto answer", 0).await;
    assert_eq!(chat.title, "Renewals to answer");
    assert_eq!(titles(store).await, ["Renewals to answer"]);

    store
        .rename_chat(&chat.id, &"é".repeat(200))
        .await
        .expect("renames");
    assert_eq!(titles(store).await, ["é".repeat(80)]);

    store
        .rename_chat(&chat.id, "  Renewals\r\n\tto   answer before Friday \n")
        .await
        .expect("renames");
    assert_eq!(titles(store).await, ["Renewals to answer before Friday"]);

    let long = create(
        store,
        &format!(
            "{} are there renewal emails",
            "what about Lena, ".repeat(10)
        ),
        1,
    )
    .await;
    assert_eq!(long.title.chars().count(), 80, "{:?}", long.title.len());
    assert!(!long.title.ends_with(' '), "no space is left at its end");
}

#[tokio::test]
async fn chat_writes_do_not_tick_the_stores_changes() {
    let harness = Harness::synced().await;
    let store = &harness.store;
    let before = *store.changes().borrow();

    let chat = create(store, "Renewals to answer", 0).await;
    add(
        store,
        &chat.id,
        question("are there renewal emails I haven't responded to?"),
        1,
    )
    .await;
    let running = add(store, &chat.id, answer(""), 1).await;
    store
        .start_chat_step(&running.id, "search_mail", &json!({"query": "renewal"}))
        .await
        .expect("starts");
    store
        .finish_chat_step(
            &running.id,
            1,
            StepOutcome {
                ok: true,
                summary: "3 threads".to_owned(),
                cut_short: true,
            },
        )
        .await
        .expect("finishes");
    store
        .set_chat_text(&running.id, "Three renewals are")
        .await
        .expect("writes");
    store
        .finish_chat_message(
            &running.id,
            ChatState::StepLimit,
            "Three renewals are waiting.",
            None,
            at(2),
        )
        .await
        .expect("finishes");
    store
        .rename_chat(&chat.id, "Renewals")
        .await
        .expect("renames");
    store.set_agent_notice("claude").await.expect("writes");
    store.delete_chat(&chat.id).await.expect("deletes");

    assert_eq!(
        *store.changes().borrow(),
        before,
        "the mail list has nothing to read again for a chat"
    );
}

#[tokio::test]
async fn the_notice_is_remembered() {
    let mut harness = Harness::synced().await;
    assert_eq!(harness.store.agent_notice().await.expect("reads"), None);
    harness
        .store
        .set_agent_notice("claude")
        .await
        .expect("writes");
    assert_eq!(
        harness
            .store
            .agent_notice()
            .await
            .expect("reads")
            .as_deref(),
        Some("claude")
    );
    harness.reopen().await;
    assert_eq!(
        harness
            .store
            .agent_notice()
            .await
            .expect("reads")
            .as_deref(),
        Some("claude"),
        "the next launch knows the user was told"
    );
}

#[tokio::test]
async fn a_message_that_has_ended_is_left_as_it_ended() {
    let harness = Harness::synced().await;
    let store = &harness.store;
    let chat = create(store, "Renewals to answer", 0).await;
    add(store, &chat.id, question("which renewals are waiting?"), 1).await;
    let answered = add(store, &chat.id, answer(""), 1).await;
    store
        .set_chat_text(&answered.id, "Two renewals")
        .await
        .expect("writes");
    let found = StepOutcome {
        ok: true,
        summary: "2 threads".to_owned(),
        cut_short: false,
    };
    let searched = store
        .start_chat_step(&answered.id, "search_mail", &json!({"query": "renewal"}))
        .await
        .expect("starts");
    store
        .finish_chat_step(&answered.id, 1, found.clone())
        .await
        .expect("finishes");
    // The tool call the user's Stop cuts off.
    let reading = store
        .start_chat_step(
            &answered.id,
            "read_thread",
            &json!({"thread_id": "18c2a91f0b3d77e4"}),
        )
        .await
        .expect("starts");
    assert_eq!((searched, reading), (Some(1), Some(2)));
    store
        .finish_chat_message(
            &answered.id,
            ChatState::Stopped,
            "Two renewals",
            None,
            at(2),
        )
        .await
        .expect("stops");

    // What a run that was stopped a moment too late still has to say. The call it was in the
    // middle of comes back, and the next one it had queued starts.
    store
        .finish_chat_step(
            &answered.id,
            2,
            StepOutcome {
                ok: true,
                summary: "4 messages from Lena Ortiz".to_owned(),
                cut_short: true,
            },
        )
        .await
        .expect("is ignored");
    assert_eq!(
        store
            .start_chat_step(
                &answered.id,
                "list_waiting",
                &json!({"who": "on_me", "days": 30}),
            )
            .await
            .expect("is refused quietly"),
        None,
        "a stopped answer starts no new step"
    );
    store
        .set_chat_text(&answered.id, "Two renewals are waiting on you")
        .await
        .expect("is ignored");
    store
        .finish_chat_message(
            &answered.id,
            ChatState::Done,
            "Two renewals are waiting on you.",
            None,
            at(3),
        )
        .await
        .expect("is ignored");

    let stored = messages(store, &chat.id).await;
    assert_eq!(stored[1].state, ChatState::Stopped, "the first ending wins");
    assert_eq!(stored[1].text, "Two renewals");
    assert_eq!(
        stored[1]
            .steps
            .iter()
            .map(|step| (step.number, step.tool.as_str()))
            .collect::<Vec<_>>(),
        [(1, "search_mail"), (2, "read_thread")],
        "the steps it had when it was stopped, and no more"
    );
    assert_eq!(
        stored[1].steps[0].outcome,
        Some(found),
        "a step that finished before the stop keeps how it ended"
    );
    assert_eq!(
        stored[1].steps[1].outcome, None,
        "the step the stop cut off stays unfinished"
    );
}

#[tokio::test]
async fn nothing_is_added_while_this_launch_is_still_writing_the_chats_answer() {
    let mut harness = Harness::synced().await;
    let chat = create(&harness.store, "Renewals to answer", 0).await;
    add(
        &harness.store,
        &chat.id,
        question("are there renewal emails I haven't responded to?"),
        1,
    )
    .await;
    let running = add(&harness.store, &chat.id, answer("Three renewals are"), 1).await;
    let before = rows(&harness, "agent_messages");

    // A second tab of the account, which shares the store, sends into the chat: its question
    // first, as a run does, and then the answer to be.
    let other_tab = harness.store.clone();
    for new in [question("and anything from Lena Ortiz?"), answer("")] {
        let refused = other_tab
            .add_chat_message(&chat.id, new, at(2))
            .await
            .expect("the store answers");
        assert_eq!(refused, None, "the first answer is still being written");
    }
    assert_eq!(
        rows(&harness, "agent_messages"),
        before,
        "nothing is written"
    );
    // The chat is still there, which is how this differs from a chat that is gone.
    let stored = messages(&harness.store, &chat.id).await;
    assert_eq!(stored.len(), 2);
    assert_eq!(stored[1].state, ChatState::Running);
    assert_eq!(
        harness
            .store
            .chats()
            .await
            .expect("lists")
            .first()
            .map(|chat| chat.updated),
        Some(at(1)),
        "and a refusal doesn't move it"
    );

    // Another chat isn't held up by it.
    let other = create(&harness.store, "Monday prep", 3).await;
    add(&harness.store, &other.id, question("what's on Monday?"), 3).await;

    // Once the answer has ended, the next question goes in after it.
    harness
        .store
        .finish_chat_message(
            &running.id,
            ChatState::Stopped,
            "Three renewals are",
            None,
            at(4),
        )
        .await
        .expect("stops");
    let asked = add(
        &harness.store,
        &chat.id,
        question("and anything from Lena Ortiz?"),
        5,
    )
    .await;
    assert_eq!(asked.number, 3);
    let again = add(&harness.store, &chat.id, answer(""), 5).await;
    assert_eq!(again.number, 4);

    // An answer an earlier launch left running is in nobody's way: it reads as stopped, and
    // the chat takes a question.
    harness.reopen().await;
    let later = add(&harness.store, &chat.id, question("and from Figma?"), 6).await;
    assert_eq!(later.number, 5);
    assert_eq!(
        messages(&harness.store, &chat.id).await[3].state,
        ChatState::Stopped
    );
}
