//! The notes tool: `read_notes`, one thread's notes or the threads that have any.
//!
//! Notes are the user's own, kept in the account's store beside its mail. Only live notes are
//! given: a deleted note isn't read, and neither is one still being typed. A noted thread whose
//! mail isn't stored any more is listed without a `cite`, since no card could be drawn for it.

use exo_ai::agent::ToolSpec;
use exo_store::ThreadId;
use serde_json::{Value, json};

use super::{
    Args, Found, MAX_BODY, Outcome, Toolbox, clean, count_of, cut, fit_list, one_line, schema,
    store_failed,
};

/// The most noted threads listed.
const MOST: usize = 50;
/// The longest id a thread can have.
const LONGEST_ID: usize = 200;

/// The notes tool, as a run lists it.
pub(super) fn specs() -> Vec<ToolSpec> {
    vec![ToolSpec {
        name: "read_notes",
        description: "Reads the user's own notes. With a thread's `id`: that thread's notes, oldest first, each with its label, text and date. Without one: the threads that have notes, the most recently noted first, at most 50, each with how many notes it has and a `cite` when its mail is stored."
            .to_owned(),
        schema: schema(
            json!({
                "thread_id": { "type": "string", "description": "A thread's `id`, to read its notes. Leave out to list the threads that have notes." },
            }),
            &[],
        ),
    }]
}

/// `read_notes`: one thread's notes, or the threads that have any.
pub(super) async fn read_notes(toolbox: &Toolbox, arguments: &Value) -> Outcome {
    let args = Args::read(arguments, &["thread_id"])?;
    match args.optional_text("thread_id")? {
        Some(id) => of_thread(toolbox, id).await,
        None => noted_threads(toolbox).await,
    }
}

/// The live notes of the thread with `id`, oldest first. A thread nobody has, or one without
/// notes, has none.
async fn of_thread(toolbox: &Toolbox, id: &str) -> Outcome {
    // Nothing a mail server gives as an id looks like this, so the store isn't asked.
    let notes = if id.len() > LONGEST_ID || id.chars().any(char::is_whitespace) {
        Vec::new()
    } else {
        toolbox
            .store()
            .thread_notes(&ThreadId::new(id))
            .await
            .map_err(store_failed)?
            .notes
    };
    let mut truncated = false;
    let read: Vec<Value> = notes
        .iter()
        .map(|note| {
            let text = clean(&note.text);
            let (text, cut_here) = cut(text.trim(), MAX_BODY);
            truncated |= cut_here;
            json!({
                "label": note.label(),
                "text": text,
                "text_truncated": cut_here,
                "date": toolbox.stamp(note.updated_at),
            })
        })
        .collect();
    let mut data = json!({ "notes": read, "more": false });
    let dropped = fit_list(&mut data, "notes");
    if dropped {
        data["more"] = json!(true);
    }
    let found = data["notes"].as_array().map_or(0, Vec::len);
    Ok(Found {
        data,
        summary: count_of(found, "note", dropped),
        cut_short: truncated || dropped,
    })
}

/// The threads that have live notes, the most recently noted first.
async fn noted_threads(toolbox: &Toolbox) -> Outcome {
    let store = toolbox.store();
    let mut noted: Vec<_> = store
        .all_notes()
        .await
        .map_err(store_failed)?
        .into_iter()
        .filter_map(|(thread, notes, _)| {
            let live = notes.iter().filter(|note| note.deleted_at.is_none());
            let latest = live.clone().map(|note| note.updated_at).max()?;
            Some((thread, live.count(), latest))
        })
        .collect();
    noted.sort_by(|a, b| {
        b.2.cmp(&a.2)
            .then_with(|| a.0.thread_id.cmp(&b.0.thread_id))
    });
    let mut more = noted.len() > MOST;
    let mut threads = Vec::new();
    for (thread, notes, latest) in noted.iter().take(MOST) {
        let stored = store
            .has_thread(&thread.thread_id)
            .await
            .map_err(store_failed)?;
        let mut row = json!({
            "id": thread.thread_id.as_str(),
            "subject": one_line(&thread.subject, 300),
            "notes": notes,
            "last_note": toolbox.stamp(*latest),
            "mail_stored": stored,
        });
        if stored {
            row["cite"] = json!(format!("[[thread:{}]]", thread.thread_id.as_str()));
        }
        threads.push(row);
    }
    let mut data = json!({ "threads": threads, "more": more });
    if fit_list(&mut data, "threads") {
        more = true;
        data["more"] = json!(true);
    }
    let found = data["threads"].as_array().map_or(0, Vec::len);
    Ok(Found {
        data,
        summary: count_of(found, "thread", more),
        cut_short: more,
    })
}
