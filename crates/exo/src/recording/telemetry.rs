//! A debugging aid kept beside each recording: `<movie's name>.telemetry.jsonl`, in the movie's
//! folder, one JSON object a line, saying what the recorder and the Mac's hardware did while the
//! movie was made (a Bluetooth headset connecting, the microphone changing its format, a display
//! going away, the Mac sleeping).
//!
//! It holds no sound and no picture. It holds only device names, formats, counts, timings and
//! error texts. It is never sent anywhere: it stays on this Mac, beside its movie, until someone
//! deletes it.
//!
//! Nothing depends on it. When it's no longer wanted, this whole module and every `note` call
//! (with the code that only gathers what those calls say) can be deleted, and recording is
//! unchanged.

use std::{
    fmt::Write as _,
    fs::File,
    io::Write as _,
    path::{Path, PathBuf},
    sync::{Mutex, PoisonError},
    time::Instant,
};

use serde_json::{Map, Value};

/// The telemetry of one recording: a file that takes a line for each thing noted. Any thread may
/// note. Nothing it does can fail its caller: a file that can't be opened or written is logged
/// once, and the notes are dropped.
pub(crate) struct Telemetry {
    /// When the telemetry was opened, which each line's `t` counts from.
    opened: Instant,
    /// The file, with the lock that keeps two threads' lines apart.
    file: Mutex<Option<File>>,
}

impl Telemetry {
    /// Opens the telemetry of the recording at `movie`, emptying what an earlier one of the same
    /// name left. When the file can't be opened, that's logged, and the telemetry notes nothing.
    pub(crate) fn beside(movie: &Path) -> Self {
        let path = path_beside(movie);
        let file = match File::create(&path) {
            Ok(file) => Some(file),
            Err(error) => {
                log::warn!(
                    "no telemetry for this recording: opening {}: {error}",
                    path.display()
                );
                None
            }
        };
        Self {
            opened: Instant::now(),
            file: Mutex::new(file),
        }
    }

    /// Appends a line saying that `event` happened: the seconds since the telemetry was opened
    /// (`t`), the time of day (`at`), `event`, and `fields`' members beside them. `fields` that
    /// isn't an object goes in whole, as `fields`. The line is on its way to the disk before this
    /// returns, so a crash right after doesn't lose it. A line that can't be written is logged,
    /// and nothing is noted from then on.
    pub(crate) fn note(&self, event: &str, fields: Value) {
        let mut file = self.file.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(open) = file.as_mut() else {
            return;
        };
        let mut line = self.line(event, fields);
        line.push('\n');
        // One write for the whole line, so a line is never half there.
        let written = open.write_all(line.as_bytes()).and_then(|()| open.flush());
        if let Err(error) = written {
            log::warn!("the recording's telemetry stops here: {error}");
            *file = None;
        }
    }

    /// The line for `event` now, without its newline.
    fn line(&self, event: &str, fields: Value) -> String {
        let seconds = (self.opened.elapsed().as_secs_f64() * 1000.0).round() / 1000.0;
        let mut object = Map::new();
        object.insert("t".to_owned(), Value::from(seconds));
        object.insert("at".to_owned(), Value::from(wall_clock()));
        object.insert("event".to_owned(), Value::from(event));
        match fields {
            Value::Object(fields) => {
                for (name, value) in fields {
                    // A field never takes the place of the time or the event.
                    if !object.contains_key(&name) {
                        object.insert(name, value);
                    }
                }
            }
            Value::Null => {}
            other => {
                object.insert("fields".to_owned(), other);
            }
        }
        Value::Object(object).to_string()
    }
}

/// Where the telemetry of the recording at `movie` goes: in the movie's folder, under the movie's
/// name with `.telemetry.jsonl` for its extension.
fn path_beside(movie: &Path) -> PathBuf {
    let mut name = movie.file_stem().unwrap_or_default().to_owned();
    name.push(".telemetry.jsonl");
    movie.with_file_name(name)
}

/// The time of day in RFC 3339 to the millisecond, with this Mac's offset from UTC, as in
/// `2026-11-17T09:00:00.123+01:00`.
fn wall_clock() -> String {
    let mut text = String::new();
    // A time that can't be told this way leaves the text short, and the line is written anyway.
    let _ = write!(
        text,
        "{}",
        jiff::Zoned::now().strftime("%Y-%m-%dT%H:%M:%S%.3f%:z")
    );
    text
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// A new empty folder for one test, under the system's temporary folder.
    fn scratch(test: &str) -> PathBuf {
        let folder =
            std::env::temp_dir().join(format!("exo-telemetry-{test}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).expect("a scratch folder");
        folder
    }

    /// The lines of the file at `path`, each read as JSON.
    fn lines(path: &Path) -> Vec<Value> {
        std::fs::read_to_string(path)
            .expect("the telemetry file")
            .lines()
            .map(|line| serde_json::from_str(line).expect("a line of JSON"))
            .collect()
    }

    #[test]
    fn the_file_is_named_after_the_movie_and_kept_beside_it() {
        let scratch = scratch("named");
        let movie = scratch.join("2026-11-17 09.00 Eng Review.mov");

        let telemetry = Telemetry::beside(&movie);
        telemetry.note("start", Value::Null);

        let expected = scratch.join("2026-11-17 09.00 Eng Review.telemetry.jsonl");
        assert_eq!(path_beside(&movie), expected);
        assert!(expected.is_file());
        let names: Vec<_> = std::fs::read_dir(&scratch)
            .expect("the folder")
            .map(|entry| entry.expect("an entry").file_name())
            .collect();
        assert_eq!(
            names,
            ["2026-11-17 09.00 Eng Review.telemetry.jsonl"],
            "and nothing else is made"
        );
        let _ = std::fs::remove_dir_all(&scratch);
    }

    #[test]
    fn a_dot_in_the_movies_name_is_kept() {
        assert_eq!(
            path_beside(Path::new("/films/2026-11-17 09.00 v1.2 review.mov")),
            Path::new("/films/2026-11-17 09.00 v1.2 review.telemetry.jsonl")
        );
    }

    #[test]
    fn each_line_is_json_with_its_time_its_event_and_its_fields() {
        let scratch = scratch("lines");
        let movie = scratch.join("Recording.mov");

        let telemetry = Telemetry::beside(&movie);
        telemetry.note(
            "audio_devices",
            json!({ "input": { "name": "AirPods Pro", "rate": 24000.0 }, "count": 2 }),
        );

        let lines = lines(&path_beside(&movie));
        assert_eq!(lines.len(), 1);
        let line = &lines[0];
        assert_eq!(line["event"], "audio_devices");
        assert_eq!(line["input"]["name"], "AirPods Pro");
        assert_eq!(line["input"]["rate"], 24000.0);
        assert_eq!(line["count"], 2);
        let t = line["t"].as_f64().expect("seconds since it was opened");
        assert!((0.0..60.0).contains(&t), "{t} seconds");
        let at = line["at"].as_str().expect("the time of day");
        let read: jiff::Timestamp = at.parse().expect("RFC 3339 with an offset");
        let ago = jiff::Timestamp::now().duration_since(read);
        assert!(ago.as_secs().abs() < 60, "{at} is now");
        assert_eq!(
            at.len(),
            "2026-11-17T09:00:00.123+01:00".len(),
            "{at} is to the millisecond, with its offset"
        );
        let _ = std::fs::remove_dir_all(&scratch);
    }

    #[test]
    fn a_second_note_appends_a_line_and_time_goes_on() {
        let scratch = scratch("appends");
        let movie = scratch.join("Recording.mov");

        let telemetry = Telemetry::beside(&movie);
        telemetry.note("start", json!({ "display": 7 }));
        telemetry.note("finished", json!({ "bytes": 1234 }));

        let lines = lines(&path_beside(&movie));
        assert_eq!(lines.len(), 2);
        assert_eq!(
            (&lines[0]["event"], &lines[0]["display"]),
            (&json!("start"), &json!(7))
        );
        assert_eq!(
            (&lines[1]["event"], &lines[1]["bytes"]),
            (&json!("finished"), &json!(1234))
        );
        assert!(
            lines[1]["display"].is_null(),
            "each line has its own fields"
        );
        assert!(lines[0]["t"].as_f64() <= lines[1]["t"].as_f64());
        let raw = std::fs::read_to_string(path_beside(&movie)).expect("the telemetry file");
        assert!(raw.ends_with('\n'), "every line is whole");
        let _ = std::fs::remove_dir_all(&scratch);
    }

    #[test]
    fn a_field_cant_take_the_place_of_the_time_or_the_event() {
        let scratch = scratch("reserved");
        let movie = scratch.join("Recording.mov");

        let telemetry = Telemetry::beside(&movie);
        telemetry.note("stats", json!({ "event": "mine", "t": "never", "at": 3 }));
        telemetry.note("odd", json!([1, 2]));

        let lines = lines(&path_beside(&movie));
        assert_eq!(lines[0]["event"], "stats");
        assert!(lines[0]["t"].is_f64());
        assert!(lines[0]["at"].is_string());
        assert_eq!(lines[1]["event"], "odd");
        assert_eq!(
            lines[1]["fields"],
            json!([1, 2]),
            "what isn't an object goes in whole"
        );
        let _ = std::fs::remove_dir_all(&scratch);
    }

    #[test]
    fn a_new_recording_of_the_same_name_starts_its_telemetry_again() {
        let scratch = scratch("truncates");
        let movie = scratch.join("Recording.mov");
        Telemetry::beside(&movie).note("start", Value::Null);
        Telemetry::beside(&movie).note("start", json!({ "again": true }));

        let lines = lines(&path_beside(&movie));
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0]["again"], true);
        let _ = std::fs::remove_dir_all(&scratch);
    }

    #[test]
    fn notes_from_many_threads_are_each_a_whole_line() {
        let scratch = scratch("threads");
        let movie = scratch.join("Recording.mov");

        let telemetry = Telemetry::beside(&movie);
        std::thread::scope(|scope| {
            for thread in 0..4 {
                let telemetry = &telemetry;
                scope.spawn(move || {
                    for count in 0..50 {
                        telemetry.note("stats", json!({ "thread": thread, "count": count }));
                    }
                });
            }
        });

        assert_eq!(lines(&path_beside(&movie)).len(), 200);
        let _ = std::fs::remove_dir_all(&scratch);
    }

    #[test]
    fn a_folder_that_cant_be_written_to_notes_nothing_and_doesnt_panic() {
        let scratch = scratch("unopenable");
        let file = scratch.join("not a folder");
        std::fs::write(&file, b"in the way").expect("a file in the way");
        let movie = file.join("Exo Recordings").join("Recording.mov");

        let telemetry = Telemetry::beside(&movie);
        telemetry.note("start", json!({ "display": 7 }));
        telemetry.note("finished", Value::Null);

        assert!(!path_beside(&movie).exists());
        assert_eq!(
            std::fs::read(&file).expect("still there"),
            b"in the way",
            "and what was in the way is left alone"
        );
        let _ = std::fs::remove_dir_all(&scratch);
    }
}
