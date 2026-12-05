//! The list of recordings and the events they belong to, in `recordings.json`.
//!
//! It's one list for the whole app, kept in the state folder beside `downloads.json`, so it
//! outlives Clear Cache and signing out. The recorder adds to it when a recording starts and takes
//! off it a recording that left no movie, and an event's details read it to find that event's
//! recordings.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use serde::{Deserialize, Serialize};

/// The file in the state folder.
const FILE_NAME: &str = "recordings.json";

/// Where a file that couldn't be read as a list is put aside, so adding a recording doesn't
/// destroy it.
const BROKEN_NAME: &str = "recordings.broken.json";

/// One recording.
#[derive(Clone, Serialize, Deserialize, PartialEq, Debug)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Entry {
    /// Its movie.
    pub path: PathBuf,
    /// When it started.
    pub started: jiff::Timestamp,
    /// The event it belongs to, or `None` for a recording made outside a meeting.
    pub event: Option<Linked>,
}

/// The event a recording belongs to.
#[derive(Clone, Serialize, Deserialize, PartialEq, Debug)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Linked {
    /// The account whose calendar has the event.
    pub account: String,
    /// The event's key in that account.
    pub key: String,
    /// The event's title when the recording started.
    pub title: String,
}

/// What the file holds, under `recordings`.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Saved {
    /// Every recording, in the order they were added.
    recordings: Vec<Entry>,
}

/// The list and where it's kept.
#[derive(Debug)]
struct Inner {
    /// `recordings.json`.
    file: PathBuf,
    /// Every recording, in the order they were added.
    entries: Vec<Entry>,
    /// Whether the file is there but couldn't be read as a list. It's put aside before the list
    /// is first written.
    broken: bool,
}

impl Inner {
    /// Writes the list to its file. A list that can't be written stays in memory for this run. A
    /// file that couldn't be read as a list is first renamed `recordings.broken.json`, in place
    /// of an older one.
    fn save(&mut self) {
        if std::mem::take(&mut self.broken) {
            let aside = self.file.with_file_name(BROKEN_NAME);
            if let Err(error) = std::fs::rename(&self.file, &aside) {
                log::warn!("putting {} aside: {error}", self.file.display());
            }
        }
        let saved = Saved {
            recordings: self.entries.clone(),
        };
        let json = serde_json::to_vec_pretty(&saved).expect("the list always serializes");
        if let Err(error) = fastframe_file::write(&self.file, json) {
            log::warn!("saving {}: {error}", self.file.display());
        }
    }
}

/// The app's recordings. Every clone is the same list.
#[derive(Clone, Debug)]
pub(crate) struct Library {
    /// The list, shared by the recorder and the calendar.
    inner: Arc<Mutex<Inner>>,
}

impl Library {
    /// Reads the list saved in `state` (the state folder). A file that's missing or can't be
    /// read is an empty list, and it's left as it is until a recording is added. One that isn't
    /// a list is then kept as `recordings.broken.json`.
    pub(crate) fn load(state: &Path) -> Self {
        let file = state.join(FILE_NAME);
        let mut broken = false;
        let saved = match std::fs::read(&file) {
            Ok(bytes) => serde_json::from_slice::<Saved>(&bytes).unwrap_or_else(|error| {
                log::warn!("ignoring {}: {error}", file.display());
                broken = true;
                Saved::default()
            }),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Saved::default(),
            Err(error) => {
                log::warn!("reading {}: {error}", file.display());
                Saved::default()
            }
        };
        Self {
            inner: Arc::new(Mutex::new(Inner {
                file,
                entries: saved.recordings,
                broken,
            })),
        }
    }

    /// The list, whatever happened to a thread that held it.
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Adds a recording and saves the list.
    pub(crate) fn add(&self, entry: Entry) {
        let mut inner = self.lock();
        inner.entries.push(entry);
        inner.save();
    }

    /// Takes the recording whose movie is at `path` off the list, and saves the list. Nothing
    /// changes when no recording is there.
    pub(crate) fn remove(&self, path: &Path) {
        let mut inner = self.lock();
        let listed = inner.entries.len();
        inner.entries.retain(|entry| entry.path != path);
        if inner.entries.len() != listed {
            inner.save();
        }
    }

    /// The recordings of the event `key` in `account`, oldest first.
    pub(crate) fn of(&self, account: &str, key: &str) -> Vec<Entry> {
        let mut entries: Vec<Entry> = self
            .lock()
            .entries
            .iter()
            .filter(|entry| {
                entry
                    .event
                    .as_ref()
                    .is_some_and(|event| event.account == account && event.key == key)
            })
            .cloned()
            .collect();
        entries.sort_by_key(|entry| entry.started);
        entries
    }

    /// Points the recording whose movie was at `old` to `new`, where the user found it again
    /// (`Locate…`), and saves the list. Its event and start stay. Nothing changes when no
    /// recording was at `old`.
    pub(crate) fn relocate(&self, old: &Path, new: PathBuf) {
        let mut inner = self.lock();
        let mut found = false;
        for entry in inner.entries.iter_mut().filter(|entry| entry.path == old) {
            entry.path.clone_from(&new);
            found = true;
        }
        if found {
            inner.save();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A state folder of `test`'s own.
    fn state(test: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "exo-recordings-list-{test}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir_all(&dir).expect("a temp folder");
        dir
    }

    /// A recording called `name` that started at `started`, of the event `(account, key)`.
    fn entry(name: &str, started: &str, event: Option<(&str, &str)>) -> Entry {
        Entry {
            path: PathBuf::from("/Users/me/Movies/Exo Recordings").join(name),
            started: started.parse().expect("a time"),
            event: event.map(|(account, key)| Linked {
                account: account.to_owned(),
                key: key.to_owned(),
                title: "Eng Review".to_owned(),
            }),
        }
    }

    #[test]
    fn recordings_are_listed_for_their_event_oldest_first() {
        let dir = state("oldest-first");
        let library = Library::load(&dir);
        let later = entry(
            "2026-11-17 09.30 Eng Review.mov",
            "2026-11-17T09:30:00Z",
            Some(("me@example.com", "event-1")),
        );
        let earlier = entry(
            "2026-11-17 09.00 Eng Review.mov",
            "2026-11-17T09:00:00Z",
            Some(("me@example.com", "event-1")),
        );
        library.add(later.clone());
        library.add(earlier.clone());
        library.add(entry(
            "2026-11-17 09.10 Eng Review.mov",
            "2026-11-17T09:10:00Z",
            Some(("me@example.com", "event-2")),
        ));
        library.add(entry(
            "2026-11-17 09.20 Eng Review.mov",
            "2026-11-17T09:20:00Z",
            Some(("other@example.com", "event-1")),
        ));
        library.add(entry(
            "2026-11-17 09.40 Recording.mov",
            "2026-11-17T09:40:00Z",
            None,
        ));
        assert_eq!(
            library.of("me@example.com", "event-1"),
            vec![earlier, later],
            "this event's only, the oldest first"
        );
        assert!(library.of("me@example.com", "event-3").is_empty());
        std::fs::remove_dir_all(dir).expect("cleans up");
    }

    #[test]
    fn the_list_survives_a_reload() {
        let dir = state("reload");
        let linked = entry(
            "2026-11-17 09.00 Eng Review.mov",
            "2026-11-17T09:00:00Z",
            Some(("me@example.com", "event-1")),
        );
        let unlinked = entry(
            "2026-11-17 11.00 Recording.mov",
            "2026-11-17T11:00:00Z",
            None,
        );
        let library = Library::load(&dir);
        library.add(linked.clone());
        library.add(unlinked.clone());
        assert_eq!(
            library.clone().of("me@example.com", "event-1"),
            vec![linked.clone()],
            "a clone is the same list"
        );

        let json: serde_json::Value =
            serde_json::from_slice(&std::fs::read(dir.join(FILE_NAME)).expect("written"))
                .expect("JSON");
        let first = &json["recordings"][0];
        assert_eq!(
            first["path"],
            linked.path.to_string_lossy().as_ref(),
            "the movie's key"
        );
        assert_eq!(first["started"], "2026-11-17T09:00:00Z");
        assert_eq!(first["event"]["account"], "me@example.com");
        assert_eq!(first["event"]["key"], "event-1");
        assert_eq!(first["event"]["title"], "Eng Review");
        assert!(json["recordings"][1]["event"].is_null());

        let relaunched = Library::load(&dir);
        assert_eq!(relaunched.of("me@example.com", "event-1"), vec![linked]);
        assert_eq!(
            relaunched.lock().entries.last(),
            Some(&unlinked),
            "one with no event is kept too"
        );
        std::fs::remove_dir_all(dir).expect("cleans up");
    }

    #[test]
    fn a_broken_file_is_an_empty_list_and_is_not_overwritten_until_something_is_added() {
        let dir = state("broken");
        let file = dir.join(FILE_NAME);
        let broken = b"{ \"recordings\": [ not json".to_vec();
        std::fs::write(&file, &broken).expect("a broken file");
        let library = Library::load(&dir);
        assert!(library.of("me@example.com", "event-1").is_empty());
        library.relocate(Path::new("/nowhere.mov"), PathBuf::from("/somewhere.mov"));
        assert_eq!(
            std::fs::read(&file).expect("still there"),
            broken,
            "left as it was"
        );

        let added = entry(
            "2026-11-17 09.00 Eng Review.mov",
            "2026-11-17T09:00:00Z",
            Some(("me@example.com", "event-1")),
        );
        library.add(added.clone());
        assert_eq!(
            Library::load(&dir).of("me@example.com", "event-1"),
            vec![added],
            "the file is a list again"
        );
        assert_eq!(
            std::fs::read(dir.join(BROKEN_NAME)).expect("put aside"),
            broken,
            "what couldn't be read is kept beside it"
        );
        std::fs::remove_dir_all(dir).expect("cleans up");
    }

    #[test]
    fn a_recording_removed_is_gone_from_the_list_and_its_file() {
        let dir = state("remove");
        let library = Library::load(&dir);
        library.remove(Path::new("/nowhere.mov"));
        assert!(
            !dir.join(FILE_NAME).exists(),
            "removing what isn't listed writes nothing"
        );

        let empty = entry(
            "2026-11-17 09.00 Eng Review.mov",
            "2026-11-17T09:00:00Z",
            Some(("me@example.com", "event-1")),
        );
        let kept = entry(
            "2026-11-17 09.30 Eng Review.mov",
            "2026-11-17T09:30:00Z",
            Some(("me@example.com", "event-1")),
        );
        let unlinked = entry(
            "2026-11-17 11.00 Recording.mov",
            "2026-11-17T11:00:00Z",
            None,
        );
        library.add(empty.clone());
        library.add(kept.clone());
        library.add(unlinked.clone());
        library.remove(&empty.path);
        assert_eq!(
            library.of("me@example.com", "event-1"),
            vec![kept.clone()],
            "only the one at that path goes"
        );
        let relaunched = Library::load(&dir);
        assert_eq!(
            relaunched.lock().entries,
            vec![kept.clone(), unlinked],
            "and that's what the file holds"
        );

        // One with no event goes the same way.
        relaunched.remove(Path::new(
            "/Users/me/Movies/Exo Recordings/2026-11-17 11.00 Recording.mov",
        ));
        assert_eq!(Library::load(&dir).lock().entries, vec![kept]);
        std::fs::remove_dir_all(dir).expect("cleans up");
    }

    #[test]
    fn a_recording_found_again_keeps_its_event() {
        let dir = state("relocate");
        let library = Library::load(&dir);
        let moved = entry(
            "2026-11-17 09.00 Eng Review.mov",
            "2026-11-17T09:00:00Z",
            Some(("me@example.com", "event-1")),
        );
        let other = entry(
            "2026-11-17 09.30 Eng Review.mov",
            "2026-11-17T09:30:00Z",
            Some(("me@example.com", "event-1")),
        );
        library.add(moved.clone());
        library.add(other.clone());
        let found = PathBuf::from("/Volumes/Archive/Eng Review.mov");
        library.relocate(&moved.path, found.clone());
        let expected = vec![
            Entry {
                path: found,
                ..moved
            },
            other,
        ];
        assert_eq!(
            library.of("me@example.com", "event-1"),
            expected,
            "the same event and start, at the new place"
        );
        assert_eq!(
            Library::load(&dir).of("me@example.com", "event-1"),
            expected,
            "and that's what the file holds"
        );
        std::fs::remove_dir_all(dir).expect("cleans up");
    }
}
