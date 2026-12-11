//! Clearing an account's cache (Clear Cache and Restart). Its database is made again and its
//! mail downloaded again. When the old file still reads, the store keeps what Gmail doesn't have:
//! the settings, drafts, held sends, queued changes, reminders, unsubscribes to retry, the
//! calendar's queued changes, the notes and the agent's chats.

use crate::support;

use std::path::{Path, PathBuf};

use exo_store::{
    Address, CalendarChange, ChatRole, ChatState, ContactList, Draft, DraftAction, DraftRecord,
    Error, ListId, Mutation, NewChatMessage, NoteChange, NoteFile, ProviderContact,
    ProviderContacts, SaveNote, Settings, Store, Theme, Unusable,
};
use jiff::Timestamp;
use support::{ACCOUNT, Harness};

fn draft(id: &str, subject: &str) -> Draft {
    let record = DraftRecord {
        action: DraftAction::Compose,
        from: Some(Address {
            name: Some("Maya Okafor".into()),
            email: ACCOUNT.into(),
        }),
        to: vec![Address {
            name: Some("Ann".into()),
            email: "ann@example.com".into(),
        }],
        cc: Vec::new(),
        bcc: Vec::new(),
        subject: subject.into(),
        body: format!("<div>{subject}</div>"),
        quoted_content: None,
        quoted_inlined: false,
        in_reply_to: None,
        in_reply_to_rfc822: None,
        references: Vec::new(),
        rfc822_id: format!("{id}@exo"),
        fingerprint: String::new(),
        attachments: Vec::new(),
        send_later: None,
        reminder: None,
    };
    let email = gmail::mime::Email {
        from: Some(gmail::mime::Mailbox::new("Maya Okafor", ACCOUNT)),
        to: vec![gmail::mime::Mailbox::new("Ann", "ann@example.com")],
        subject: subject.into(),
        html: Some(format!("<div>{subject}</div>")),
        message_id: Some(format!("{id}@exo")),
        ..gmail::mime::Email::default()
    };
    let raw = String::from_utf8(email.to_rfc822()).expect("MIME is ASCII");
    Draft {
        id: id.into(),
        thread: None,
        adopted: None,
        record,
        raw,
        complete: true,
        sending: false,
    }
}

fn database(dir: &Path) -> PathBuf {
    dir.join(format!("{ACCOUNT}.sqlite3"))
}

/// The files in `dir` named for the account's database.
fn files(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .expect("lists")
        .filter_map(Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with(&format!("{ACCOUNT}.sqlite3")))
        .collect();
    names.sort();
    names
}

async fn drafts(store: &Store) -> Vec<(String, Option<Timestamp>)> {
    let mut drafts: Vec<_> = store
        .drafts()
        .await
        .expect("reads")
        .into_iter()
        .map(|draft| (draft.record.subject, draft.send_at))
        .collect();
    drafts.sort();
    drafts
}

#[tokio::test]
async fn clearing_a_newer_exos_cache_keeps_what_gmail_doesnt_have() {
    let harness = Harness::synced_with(support::unpaced()).await;
    let held: Timestamp = "2030-01-01T00:00:00Z".parse().expect("a time");
    harness
        .store
        .save_draft(draft("draft00000000000001", "Held send"))
        .await
        .expect("saves");
    harness.store.push_drafts().await.expect("pushes");
    harness
        .store
        .send_draft("draft00000000000001", held)
        .await
        .expect("holds");
    harness
        .store
        .save_draft(draft("draft00000000000003", "Pushed Exo draft"))
        .await
        .expect("saves");
    harness.store.push_drafts().await.expect("pushes");
    let pushed_draft_thread = harness
        .store
        .draft("draft00000000000003")
        .await
        .expect("reads")
        .and_then(|d| d.thread)
        .expect("Gmail assigned a thread");
    harness
        .store
        .save_draft(draft("draft00000000000002", "Only here"))
        .await
        .expect("saves");
    let thread = harness.all(&ListId::Inbox).await.remove(0).id;
    harness
        .store
        .apply(std::slice::from_ref(&thread), Mutation::Star)
        .await
        .expect("queues");
    let noted = thread.clone();
    let quote = NoteFile {
        uuid: "f1".into(),
        name: "quote.pdf".into(),
        mime_type: "application/pdf".into(),
        size: 2048,
        content_id: None,
    };
    let note = SaveNote {
        draft_id: "n1".into(),
        note_id: None,
        thread_id: noted.clone(),
        message_id: None,
        html: "<p>The quokka renewal</p>".into(),
        text: "The quokka renewal".into(),
        files: vec![quote.clone()],
    };
    let saved_at = Timestamp::now();
    harness
        .store
        .save_note(note.clone(), saved_at)
        .await
        .expect("saves")
        .expect("a note");
    let note = harness
        .store
        .save_note(
            SaveNote {
                note_id: Some("n1".into()),
                html: "<p>The quokka renewal, signed</p>".into(),
                text: "The quokka renewal, signed".into(),
                ..note
            },
            saved_at,
        )
        .await
        .expect("saves")
        .expect("a note");
    let remind_at: Timestamp = "2030-02-01T13:00:00Z".parse().expect("a time");
    harness
        .store
        .apply(
            &[thread],
            Mutation::Remind {
                at: remind_at,
                keep_on_reply: false,
                snooze: true,
            },
        )
        .await
        .expect("reminds");
    harness
        .store
        .queue_unsubscribe("https://lists.example.com/unsubscribe/1")
        .await
        .expect("queues");
    let offline_event = exo_store::CalendarEvent {
        id: Some("e0offline0001".into()),
        summary: Some("Made offline".into()),
        ..exo_store::CalendarEvent::default()
    };
    harness
        .store
        .queue_calendar_change(
            1,
            CalendarChange::Create {
                calendar: ACCOUNT.into(),
                event: offline_event,
            },
            None,
        )
        .await
        .expect("queues");
    let mut settings: Settings = harness.store.settings().await.expect("reads");
    settings.theme = Theme::Carbon;
    harness.store.save_settings(&settings).await.expect("saves");
    let unsent = harness.store.unsent().await.expect("counts");
    let kept = drafts(&harness.store).await;
    assert_eq!(kept.len(), 3);

    let Harness {
        server, dir, store, ..
    } = harness;
    drop(store);
    // Leave the database as a newer Exo would, with a migration this one doesn't have.
    rusqlite::Connection::open(database(dir.path())).and_then(|db| db.execute_batch("INSERT INTO __toasty_migrations (id, name, applied_at) VALUES (99, '0002_from_a_newer_exo.sql', datetime('now'))")).expect("a newer migration");
    let error = support::try_open(&server, dir.path())
        .await
        .expect_err("isn't opened");
    assert!(matches!(error, Error::UnknownSchema { .. }), "{error}");
    assert_eq!(error.unusable(), Some(Unusable::Corrupt));

    Store::clear_cache(dir.path(), ACCOUNT)
        .await
        .expect("clears");
    assert_eq!(
        files(dir.path())
            .iter()
            .filter(|name| name.contains("cleared"))
            .count(),
        0,
        "the old files are gone: {:?}",
        files(dir.path())
    );
    let store = support::open(&server, dir.path()).await;
    assert_eq!(
        drafts(&store).await,
        kept,
        "the held send and the draft only on this device"
    );
    assert_eq!(
        store.unsent().await.expect("counts"),
        unsent,
        "and the star Gmail hasn't got"
    );
    assert_eq!(
        store.settings::<Settings>().await.expect("reads").theme,
        Theme::Carbon
    );
    assert_eq!(
        store.next_reminder().await.expect("reads"),
        Some(remind_at),
        "the reminder, whose schedule is only here"
    );
    assert_eq!(
        store.pending_unsubscribes().await.expect("reads").len(),
        1,
        "the unsubscribe still to retry"
    );
    assert_eq!(
        store.calendar_pending().await.expect("counts"),
        1,
        "the calendar's change Calendar hasn't got"
    );
    assert_eq!(
        store.thread_notes(&noted).await.expect("reads").notes,
        vec![note],
        "the note, with its file"
    );
    assert_eq!(
        store
            .note_versions("n1")
            .await
            .expect("reads")
            .iter()
            .map(|version| (version.change, version.files.clone()))
            .collect::<Vec<_>>(),
        [
            (NoteChange::Edited, vec![quote.clone()]),
            (NoteChange::Created, vec![quote])
        ],
        "and its versions"
    );
    assert_eq!(
        rusqlite::Connection::open(database(dir.path()))
            .and_then(|db| db.query_row(
                "SELECT count(*) FROM notes_fts WHERE notes_fts MATCH 'quokka'",
                [],
                |row| row.get::<_, i64>(0)
            ))
            .expect("searches"),
        1,
        "and search finds it"
    );
    assert!(
        store
            .list(&ListId::Inbox, None, 50)
            .await
            .expect("lists")
            .threads
            .is_empty(),
        "the mail itself is gone"
    );
    let mut backfilling = true;
    for _ in 0..50 {
        backfilling = store.sync().await.expect("syncs").backfilling;
        if !backfilling {
            break;
        }
    }
    assert!(!backfilling, "the backfill finishes");
    let inbox_after = store.list(&ListId::Inbox, None, 50).await.expect("lists");
    assert!(!inbox_after.threads.is_empty(), "and comes back from Gmail");
    assert!(
        inbox_after
            .threads
            .iter()
            .any(|row| row.id == pushed_draft_thread && row.drafts == 1),
        "Exo's pushed draft still routes to Inbox as Exo's own after clear_cache + sync"
    );
}

#[tokio::test]
async fn clearing_a_file_that_isnt_a_database_starts_afresh() {
    let server = mock_servers::MockServer::start(mock_servers::Config::default())
        .await
        .expect("the mock starts");
    let dir = support::TempDir::new();
    std::fs::write(database(dir.path()), vec![0x5a; 8192]).expect("writes");
    let error = support::try_open(&server, dir.path())
        .await
        .expect_err("isn't opened");
    assert_eq!(error.unusable(), Some(Unusable::Corrupt), "{error}");

    Store::clear_cache(dir.path(), ACCOUNT)
        .await
        .expect("clears");
    let store = support::open(&server, dir.path()).await;
    assert!(drafts(&store).await.is_empty(), "nothing could be kept");
    assert_eq!(
        store.settings::<Settings>().await.expect("reads").theme,
        Settings::default().theme
    );
    assert!(!store.sync().await.expect("syncs").rebuilt);
}

#[tokio::test]
async fn contacts_are_kept_until_the_cache_is_cleared() {
    let harness = Harness::start().await;
    let listing = ProviderContacts {
        listed: "2026-11-17T14:00:00Z".parse().expect("a time"),
        saved: ContactList {
            sync_token: Some("^token".into()),
            contacts: vec![ProviderContact {
                person: "people/c1".into(),
                email: "tom@brightmoor.co".into(),
                name: Some("Tom Becker".into()),
                photo: Some("https://lh3.googleusercontent.com/a-/tom=s100".into()),
                company: Some("Brightmoor".into()),
                title: Some("Product Designer".into()),
            }],
        },
        directory: ContactList::default(),
        other: ContactList::default(),
    };
    harness.store.save_contacts(&listing).await.expect("saves");
    let Harness {
        server, dir, store, ..
    } = harness;
    drop(store);
    let store = support::open(&server, dir.path()).await;
    assert_eq!(
        store.contacts().await.expect("reads"),
        Some(listing),
        "the next launch has them"
    );
    drop(store);

    Store::clear_cache(dir.path(), ACCOUNT)
        .await
        .expect("clears");
    let store = support::open(&server, dir.path()).await;
    assert_eq!(
        store.contacts().await.expect("reads"),
        None,
        "provider has them"
    );
}

/// The agent's chats are the user's own and the mail server has no copy, so they are kept: each
/// chat, its messages and their steps. An answer that was running reads as stopped afterwards.
#[tokio::test]
async fn chats_survive_clear_cache() {
    let harness = Harness::synced().await;
    let started: Timestamp = "2026-12-06T09:30:00Z".parse().expect("a time");
    let chat = harness
        .store
        .create_chat("Renewals to answer", started)
        .await
        .expect("creates");
    let asked = harness
        .store
        .add_chat_message(
            &chat.id,
            NewChatMessage {
                role: ChatRole::User,
                text: "are there renewal emails I haven't responded to?".into(),
                context: Vec::new(),
                state: ChatState::Done,
            },
            started,
        )
        .await
        .expect("adds")
        .expect("the chat is there");
    let running = harness
        .store
        .add_chat_message(
            &chat.id,
            NewChatMessage {
                role: ChatRole::Assistant,
                text: "Three renewals are".into(),
                context: Vec::new(),
                state: ChatState::Running,
            },
            started,
        )
        .await
        .expect("adds")
        .expect("the chat is there");
    let search = serde_json::json!({"query": "renewal"});
    harness
        .store
        .start_chat_step(&running.id, "search_mail", &search)
        .await
        .expect("starts");
    let Harness {
        server, dir, store, ..
    } = harness;
    drop(store);

    Store::clear_cache(dir.path(), ACCOUNT)
        .await
        .expect("clears");
    let store = support::open(&server, dir.path()).await;
    assert_eq!(
        store.chats().await.expect("lists"),
        std::slice::from_ref(&chat)
    );
    let messages = store
        .chat_messages(&chat.id)
        .await
        .expect("reads")
        .expect("the chat is there");
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0], asked, "the question, word for word");
    assert_eq!(
        (messages[1].state, messages[1].text.as_str()),
        (ChatState::Stopped, "Three renewals are"),
        "the answer the restart cut off, as far as it got"
    );
    assert_eq!(
        messages[1]
            .steps
            .iter()
            .map(|step| (step.number, step.tool.as_str(), &step.arguments))
            .collect::<Vec<_>>(),
        [(1, "search_mail", &search)],
        "and its steps"
    );
    assert!(
        store
            .list(&ListId::Inbox, None, 50)
            .await
            .expect("lists")
            .threads
            .is_empty(),
        "the mail itself is gone"
    );
}

/// Every table is either kept by Clear Cache and Restart (`db::KEPT_TABLES`, and `kv`'s own
/// records) or one Gmail fills again. A new table fails this until it's one or the other.
#[tokio::test]
async fn every_table_is_kept_or_refilled() {
    let harness = Harness::synced_with(support::unpaced()).await;
    let Harness { dir, store, .. } = harness;
    drop(store);
    let db = rusqlite::Connection::open(database(dir.path())).expect("opens");
    let mut statement = db.prepare("SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' AND name NOT LIKE '__toasty%' AND name NOT LIKE 'search_fts%' AND name NOT LIKE 'notes_fts%'").expect("prepares");
    let mut tables: Vec<String> = statement
        .query_map([], |row| row.get(0))
        .expect("queries")
        .collect::<Result<_, _>>()
        .expect("reads");
    tables.sort();
    let kept = [
        "agent_acts",
        "agent_chats",
        "agent_messages",
        "agent_steps",
        "bulk_actions",
        "calendar_changes",
        "drafts",
        "kv",
        "note_drafts",
        "note_files",
        "note_threads",
        "note_versions",
        "notes",
        "outbox",
        "reminders",
        "settings",
    ];
    let refilled = [
        "attachments",
        "bodies",
        "calendars",
        "events",
        "guest_cache",
        "labels",
        "list_ids",
        "lists",
        "messages",
        "participants",
        "sync_cursors",
        "text_due",
        "threads",
    ];
    let mut known: Vec<String> = kept
        .iter()
        .chain(&refilled)
        .map(|table| (*table).to_owned())
        .collect();
    known.sort();
    assert_eq!(
        tables, known,
        "a new table: keep it in Clear Cache and Restart (db::KEPT_TABLES) if Gmail doesn't have it, or list it here as refilled"
    );
}
