//! The names recordings are saved under.

use std::path::{Path, PathBuf};

/// What a recording with no event, or an event with nothing usable for a title, is called.
const UNTITLED: &str = "Recording";

/// What a recording's name ends with.
const EXTENSION: &str = ".mov";

/// The most bytes a recording's name takes, well under the 255 a file name may have.
const MAX_NAME: usize = 200;

/// The bytes kept free in a name for the number a taken name gets.
const NUMBER_ROOM: usize = 8;

/// `2026-11-17 09.00 Eng Review.mov`, or `… Recording.mov` without a title.
pub(crate) fn file_name(started: &jiff::Zoned, title: Option<&str>) -> String {
    let stamp = started.strftime("%Y-%m-%d %H.%M").to_string();
    // The stamp, a space, the title, the extension, and room for a number.
    let room = MAX_NAME.saturating_sub(stamp.len() + 1 + EXTENSION.len() + NUMBER_ROOM);
    let title = title.map(|title| clean(title, room)).unwrap_or_default();
    let title = if title.is_empty() { UNTITLED } else { &title };
    format!("{stamp} {title}{EXTENSION}")
}

/// `name` in `folder`, or `name 2`, `name 3`… when `taken` says the path exists.
pub(crate) fn available(folder: &Path, name: &str, taken: impl Fn(&Path) -> bool) -> PathBuf {
    let path = folder.join(name);
    if !taken(&path) {
        return path;
    }
    let (stem, extension) = match name.rsplit_once('.') {
        Some((stem, extension)) if !stem.is_empty() => (stem, Some(extension)),
        _ => (name, None),
    };
    let mut number: u64 = 2;
    loop {
        let numbered = match extension {
            Some(extension) => format!("{stem} {number}.{extension}"),
            None => format!("{stem} {number}"),
        };
        let path = folder.join(numbered);
        if !taken(&path) {
            return path;
        }
        number += 1;
    }
}

/// An event's title as part of a file name, in at most `room` bytes: what a file name can't
/// have becomes a space, runs of spaces become one, and dots and spaces at the front go, so the
/// file is never hidden.
fn clean(title: &str, room: usize) -> String {
    let spaced: String = title
        .chars()
        .map(|c| if unusable(c) { ' ' } else { c })
        .collect();
    let joined = spaced.split_whitespace().collect::<Vec<_>>().join(" ");
    let shown = joined.trim_start_matches(['.', ' ']);
    cut(shown, room).trim_end().to_owned()
}

/// Whether a file name can't have this character: a path's separators, the colon the Finder
/// shows as one, and anything that isn't printed.
fn unusable(c: char) -> bool {
    matches!(c, '/' | ':' | '\\') || c.is_control()
}

/// The start of `text` that fits in `room` bytes without splitting a character.
fn cut(text: &str, room: usize) -> &str {
    let mut end = room.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Nine in the morning on 17 November 2026, in New York.
    fn started() -> jiff::Zoned {
        "2026-11-17T09:00[America/New_York]"
            .parse()
            .expect("a time")
    }

    /// Where `X.mov` is saved when the names in `taken` exist.
    fn saved(taken: &[&str]) -> PathBuf {
        let folder = Path::new("/recordings");
        available(folder, "X.mov", |path| {
            taken.iter().any(|name| path == folder.join(name))
        })
    }

    #[test]
    fn a_recording_is_named_after_its_start_and_event() {
        assert_eq!(
            file_name(&started(), Some("Eng Review")),
            "2026-11-17 09.00 Eng Review.mov"
        );
    }

    #[test]
    fn an_unlinked_recording_is_called_recording() {
        assert_eq!(
            file_name(&started(), None),
            "2026-11-17 09.00 Recording.mov"
        );
    }

    #[test]
    fn a_title_is_cleaned_for_a_file_name() {
        assert_eq!(
            file_name(&started(), Some("Q4: plan/review\nnotes")),
            "2026-11-17 09.00 Q4 plan review notes.mov"
        );
        assert_eq!(
            file_name(&started(), Some("  ..hidden  ")),
            "2026-11-17 09.00 hidden.mov",
            "leading dots and surrounding spaces"
        );
        assert_eq!(
            file_name(&started(), Some("a\\b\0c\td")),
            "2026-11-17 09.00 a b c d.mov",
            "a backslash and control characters"
        );
        for empty in ["", "   ", "...", "/:\n", ". ."] {
            assert_eq!(
                file_name(&started(), Some(empty)),
                "2026-11-17 09.00 Recording.mov",
                "{empty:?}"
            );
        }
    }

    #[test]
    fn a_long_title_is_cut_to_fit() {
        let name = file_name(&started(), Some(&"é".repeat(300)));
        assert!(name.len() <= 200, "{} bytes", name.len());
        assert!(name.starts_with("2026-11-17 09.00 é"), "{name}");
        assert!(name.ends_with("é.mov"), "{name}");
        // A cut that lands inside a two-byte character moves back to its start.
        assert_eq!(cut("ééé", 3), "é");
        assert_eq!(cut("ééé", 0), "");
        assert_eq!(cut("é", 9), "é");
        // The longest name still fits once it's numbered.
        let taken = |path: &Path| !path.to_string_lossy().ends_with(" 1000.mov");
        let numbered = available(Path::new("/recordings"), &name, taken);
        let numbered = numbered.file_name().expect("a name").to_string_lossy();
        assert!(numbered.len() <= 200, "{} bytes", numbered.len());
    }

    #[test]
    fn a_taken_name_gets_a_number() {
        let folder = Path::new("/recordings");
        assert_eq!(saved(&[]), folder.join("X.mov"));
        assert_eq!(saved(&["X.mov"]), folder.join("X 2.mov"));
        assert_eq!(saved(&["X.mov", "X 2.mov"]), folder.join("X 3.mov"));
        // Only the last dot starts the extension.
        let taken = |path: &Path| path == folder.join("v1.2 plan.mov");
        assert_eq!(
            available(folder, "v1.2 plan.mov", taken),
            folder.join("v1.2 plan 2.mov")
        );
    }
}
