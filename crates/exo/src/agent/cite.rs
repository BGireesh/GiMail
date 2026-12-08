//! Citations: the `[[thread:ID]]` and `[[event:DAY:KEY]]` marks in an answer.
//!
//! The agent's tools hand it a ready mark with every thread and event, and its instructions tell
//! it to copy the mark onto a line of its own. [`split`] cuts an answer into its text and its
//! citations ([`Piece`], [`Cite`]). Wherever a citation stands it ends the text before it and
//! starts the text after it, so the card drawn for it is always a block of its own.
//!
//! A citation that is malformed is removed, up to its `]]` or the end of its line, so no raw
//! `[[thread:…` or `[[event:…` is ever shown. Text left with nothing but a list marker or
//! punctuation, as a bullet whose whole content was a citation is, is dropped with it.
//!
//! An answer is read once from its start to its end ([`pieces`]), in time in proportion to its
//! length whatever it holds: it may be a megabyte, and what it says may have been steered by a
//! mail the model read.

use jiff::civil::Date;

/// The most characters a cited thread's id has.
const MAX_ID: usize = 200;
/// The most bytes a cited event's key has: what a link to an event may carry (`MAX_EVENT_KEY` in
/// `links.rs`, which is private to it, so the number is written again here; the two must stay
/// the same, or a card would be drawn that can't be linked to). A key is a calendar's id, an
/// event's and for an instance its start, and Outlook's ids alone run to 150 characters each.
const MAX_EVENT_KEY: usize = 1024;

/// What a citation names.
#[derive(Clone, PartialEq, Eq, Hash)]
pub(crate) enum Cite {
    /// A thread, by its id.
    Thread(String),
    /// An event, by the day it is on and its key.
    Event {
        /// The day the event is on.
        day: Date,
        /// The event's key, as the calendar makes it.
        key: String,
    },
}

/// Shows which kind it is and how long its id is, and not the id.
impl std::fmt::Debug for Cite {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Thread(id) => write!(f, "Thread({} characters)", id.chars().count()),
            Self::Event { key, .. } => write!(f, "Event({} characters)", key.chars().count()),
        }
    }
}

/// One part of an answer.
#[derive(Clone, PartialEq, Eq)]
pub(crate) enum Piece<'a> {
    /// Text between citations, as the answer has it.
    Text(&'a str),
    /// A citation.
    Cite(Cite),
}

/// Shows how long a text is, and none of its words.
impl std::fmt::Debug for Piece<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Text(text) => write!(f, "Text({} characters)", text.chars().count()),
            Self::Cite(cite) => write!(f, "Cite({cite:?})"),
        }
    }
}

/// Which citation a `[[` starts.
#[derive(Clone, Copy)]
enum Kind {
    /// `[[thread:`.
    Thread,
    /// `[[event:`.
    Event,
}

/// `answer` as its text and its citations, in order. Malformed citations are removed from the
/// text, and so is text left with only a list marker, punctuation or white space.
pub(crate) fn split(answer: &str) -> Vec<Piece<'_>> {
    pieces(answer).collect()
}

/// The pieces of `answer`, in order, each read when it is asked for: what [`split`] gathers. For
/// a reader that stops early, as the one that takes an answer's first citations does.
pub(crate) fn pieces(answer: &str) -> Pieces<'_> {
    Pieces {
        answer,
        text_from: 0,
        at: 0,
        held: None,
        ended: false,
    }
}

/// An answer being read into its [`Piece`]s.
pub(crate) struct Pieces<'a> {
    /// The answer.
    answer: &'a str,
    /// Where the text not yet given out starts.
    text_from: usize,
    /// Where the search for `[[` goes on from.
    at: usize,
    /// A citation found behind text that was given out first.
    held: Option<Cite>,
    /// Whether the answer's last text has been given out.
    ended: bool,
}

/// Shows how far the reading has got, and nothing of the answer.
impl std::fmt::Debug for Pieces<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Pieces({} of {} bytes)", self.at, self.answer.len())
    }
}

impl<'a> Iterator for Pieces<'a> {
    type Item = Piece<'a>;

    fn next(&mut self) -> Option<Piece<'a>> {
        if let Some(cite) = self.held.take() {
            return Some(Piece::Cite(cite));
        }
        if self.ended {
            return None;
        }
        let answer = self.answer;
        while let Some(found) = answer[self.at..].find("[[") {
            let open = self.at + found;
            let after = &answer[open + 2..];
            let Some((kind, body_at, exact)) = start_of(after) else {
                // Some other `[[`. A citation may start at its second bracket.
                self.at = open + 1;
                continue;
            };
            let text = tidy(&answer[self.text_from..open]);
            let body = &after[body_at..];
            let (inner, taken) = match end_of(body) {
                (Some(close), taken) => (Some(&body[..close]), taken),
                (None, taken) => (None, taken),
            };
            let cite = inner.filter(|_| exact).and_then(|inner| parse(kind, inner));
            self.at = open + 2 + body_at + taken;
            self.text_from = self.at;
            match (text, cite) {
                (Some(text), cite) => {
                    self.held = cite;
                    return Some(Piece::Text(text));
                }
                (None, Some(cite)) => return Some(Piece::Cite(cite)),
                (None, None) => {}
            }
        }
        self.ended = true;
        tidy(&answer[self.text_from..]).map(Piece::Text)
    }
}

/// Where the citation whose inside starts `body` ends: where its `]]` stands, if it has one on
/// its line, and how many bytes of `body` go with the citation (through the `]]`, or else up to
/// the end of the line). Nothing past the `]]` is read, so a line of many citations is read
/// once and not once for each.
fn end_of(body: &str) -> (Option<usize>, usize) {
    let mut from = 0;
    while let Some(found) = body[from..].find([']', '\n', '\r']) {
        let at = from + found;
        if body[at..].starts_with("]]") {
            return (Some(at), at + 2);
        }
        if !body[at..].starts_with(']') {
            // The line ended first.
            return (None, at);
        }
        from = at + 1;
    }
    (None, body.len())
}

/// Whether what follows a `[[` starts a citation: `thread` or `event` in any case, with spaces
/// around it or not, then a colon. Returns which, where what follows the colon starts, and
/// whether it is written exactly (`thread:` or `event:`), which a citation that counts is.
fn start_of(after: &str) -> Option<(Kind, usize, bool)> {
    let word_at = after.trim_start_matches(' ');
    for (word, kind) in [("thread", Kind::Thread), ("event", Kind::Event)] {
        let Some(written) = word_at.get(..word.len()) else {
            continue;
        };
        if !written.eq_ignore_ascii_case(word) {
            continue;
        }
        let rest = &word_at[word.len()..];
        let Some(body) = rest.trim_start_matches(' ').strip_prefix(':') else {
            continue;
        };
        let exact = word_at.len() == after.len() && written == word && rest.starts_with(':');
        return Some((kind, after.len() - body.len(), exact));
    }
    None
}

/// The citation of `kind` written as `inner` (what stands between the colon and the `]]`), if
/// it is well formed.
fn parse(kind: Kind, inner: &str) -> Option<Cite> {
    match kind {
        Kind::Thread => is_id(inner).then(|| Cite::Thread(inner.to_owned())),
        Kind::Event => {
            let (day, key) = inner.split_once(':')?;
            let day = day_of(day)?;
            is_key(key).then(|| Cite::Event {
                day,
                key: key.to_owned(),
            })
        }
    }
}

/// Whether `id` can be a thread's id: 1 to [`MAX_ID`] characters, each of which an id may
/// hold.
fn is_id(id: &str) -> bool {
    !id.is_empty() && id.chars().count() <= MAX_ID && is_plain(id)
}

/// Whether `key` can be an event's key: 1 to [`MAX_EVENT_KEY`] bytes, each character of which a
/// key may hold. A key is whatever the calendar made it: a Google calendar's id has `@`, `.`
/// and `#` in it, and an Outlook id has letters, digits, `-`, `_`, `=`, `/` and `+`.
fn is_key(key: &str) -> bool {
    !key.is_empty() && key.len() <= MAX_EVENT_KEY && is_plain(key)
}

/// Whether no character of `written` is a `]`, white space or a control character.
fn is_plain(written: &str) -> bool {
    !written
        .chars()
        .any(|c| c == ']' || c.is_whitespace() || c.is_control())
}

/// The day written as `YYYY-MM-DD` and nothing else, if it is a day of the calendar.
fn day_of(written: &str) -> Option<Date> {
    let bytes = written.as_bytes();
    let shaped = bytes.len() == 10
        && bytes.iter().enumerate().all(|(at, byte)| match at {
            4 | 7 => *byte == b'-',
            _ => byte.is_ascii_digit(),
        });
    if !shaped {
        return None;
    }
    written.parse().ok()
}

/// `text` without the lines at its start and its end that say nothing, or `None` when no line of
/// it says anything.
fn tidy(text: &str) -> Option<&str> {
    let mut kept: Option<(usize, usize)> = None;
    let mut at = 0;
    for line in text.split_inclusive('\n') {
        if !is_bare(line) {
            let end = at + line.len();
            kept = Some((kept.map_or(at, |(start, _)| start), end));
        }
        at += line.len();
    }
    let (start, end) = kept?;
    Some(text[start..end].trim_end())
}

/// Whether `line` says nothing: it is white space, a list marker (`-`, `*`, `1.`), or
/// punctuation a citation was written inside (`(`, `,`, `**`).
fn is_bare(line: &str) -> bool {
    let line = line.trim();
    let digits = line.trim_start_matches(|c: char| c.is_ascii_digit());
    // `1.` and `2)` are list markers. A number alone is not.
    let rest = if digits.len() < line.len() && digits.starts_with(['.', ')']) {
        &digits[1..]
    } else {
        line
    };
    rest.chars()
        .all(|c| c.is_whitespace() || ",;:.()-–—·•*+_>".contains(c))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The Figma thread of the mock's mailbox.
    const FIGMA: &str = "18c2a91f0b3d77e4";
    /// Lena Ortiz's thread.
    const LENA: &str = "18c3b07d5e1a9c42";

    fn thread(id: &str) -> Piece<'static> {
        Piece::Cite(Cite::Thread(id.to_owned()))
    }

    /// The texts among `pieces`.
    fn texts<'a>(pieces: &[Piece<'a>]) -> Vec<&'a str> {
        pieces
            .iter()
            .filter_map(|piece| match piece {
                Piece::Text(text) => Some(*text),
                Piece::Cite(_) => None,
            })
            .collect()
    }

    /// The citations among `pieces`.
    fn cites(pieces: &[Piece<'_>]) -> Vec<Cite> {
        pieces
            .iter()
            .filter_map(|piece| match piece {
                Piece::Cite(cite) => Some(cite.clone()),
                Piece::Text(_) => None,
            })
            .collect()
    }

    #[test]
    fn citations_on_their_own_lines_are_split_out() {
        let answer = format!(
            "Two renewals are waiting on you:\n[[thread:{FIGMA}]]\n[[thread:{LENA}]]\n\nFigma's is the more urgent."
        );
        assert_eq!(
            split(&answer),
            vec![
                Piece::Text("Two renewals are waiting on you:"),
                thread(FIGMA),
                thread(LENA),
                Piece::Text("Figma's is the more urgent."),
            ]
        );
        // An answer with none is its own text, and an empty one is nothing.
        assert_eq!(
            split("Nothing is waiting on you."),
            vec![Piece::Text("Nothing is waiting on you.")]
        );
        assert!(split("").is_empty());
        assert!(split(" \n\n").is_empty());
    }

    #[test]
    fn citations_inside_a_sentence_break_it_in_two() {
        let answer =
            format!("Figma's renewal [[thread:{FIGMA}]] is due Dec 14, before Lena's lease.");
        assert_eq!(
            split(&answer),
            vec![
                Piece::Text("Figma's renewal"),
                thread(FIGMA),
                Piece::Text(" is due Dec 14, before Lena's lease."),
            ]
        );
        // Brackets and commas written around citations go with them.
        let answer = format!("See both ([[thread:{FIGMA}]], [[thread:{LENA}]]).");
        assert_eq!(
            split(&answer),
            vec![Piece::Text("See both ("), thread(FIGMA), thread(LENA)]
        );
        // Other double brackets are text.
        assert_eq!(
            split("The wiki page [[Lease terms]] has it."),
            vec![Piece::Text("The wiki page [[Lease terms]] has it.")]
        );
        // A citation right behind a stray bracket is still found.
        assert_eq!(
            cites(&split(&format!("[[[thread:{FIGMA}]]"))),
            vec![Cite::Thread(FIGMA.to_owned())]
        );
    }

    #[test]
    fn citations_in_a_list_leave_no_empty_bullets() {
        let answer = format!(
            "Waiting on you:\n- [[thread:{FIGMA}]]\n- [[thread:{LENA}]]\n\n1. [[thread:{FIGMA}]]\n2. **[[thread:{LENA}]]**\n* \n"
        );
        let pieces = split(&answer);
        assert_eq!(texts(&pieces), vec!["Waiting on you:"]);
        assert_eq!(cites(&pieces).len(), 4);
        // A bullet that says something beside its citation keeps it.
        let answer = format!("- Figma, due Dec 14: [[thread:{FIGMA}]]\n- Lena [[thread:{LENA}]]");
        assert_eq!(
            split(&answer),
            vec![
                Piece::Text("- Figma, due Dec 14:"),
                thread(FIGMA),
                Piece::Text("- Lena"),
                thread(LENA),
            ]
        );
    }

    #[test]
    fn citations_that_are_malformed_are_removed() {
        for malformed in [
            "[[thread: 18c2]]",
            "[[thread:]]",
            "[[thread:18c2",
            "[[event:Dec 8:k]]",
            "[[event:2026-13-40:k]]",
            "[[event:2026-12-08]]",
            "[[event:2026-12-08:]]",
            "[[event:20261208:k]]",
            "[[ thread:18c2a91f0b3d77e4]]",
            "[[Thread:18c2a91f0b3d77e4]]",
            "[[thread :18c2a91f0b3d77e4]]",
            "[[thread:18c2]a91f]]",
            "[[thread:18c2\u{a0}a91f]]",
            "[[thread:18c2\u{7}a91f]]",
        ] {
            for answer in [
                malformed.to_owned(),
                format!("Lena's lease {malformed} is waiting."),
                format!("Lena's lease:\n- {malformed}\n- and Figma's plan"),
                format!("{malformed}\n{malformed}"),
            ] {
                let pieces = split(&answer);
                assert!(
                    cites(&pieces).is_empty(),
                    "{malformed:?} is a citation in {answer:?}"
                );
                for text in texts(&pieces) {
                    assert!(!text.contains("[["), "{text:?} from {answer:?}");
                }
            }
        }
        // One left open is removed to the end of its line and no further.
        assert_eq!(
            split("Lena's lease [[thread:18c2 is waiting\nFigma's plan renews Dec 14."),
            vec![
                Piece::Text("Lena's lease"),
                Piece::Text("Figma's plan renews Dec 14."),
            ]
        );
        // An id of 200 characters is one, and of 201 isn't.
        let long = "a".repeat(200);
        assert_eq!(
            cites(&split(&format!("[[thread:{long}]]"))),
            vec![Cite::Thread(long.clone())]
        );
        assert!(cites(&split(&format!("[[thread:{long}a]]"))).is_empty());
    }

    #[test]
    fn citations_keep_keys_with_at_signs_and_underscores() {
        let answer =
            "Your one meeting:\n[[event:2026-12-08:maya@brightmoor.co_4k2j9_1796688000000]]";
        assert_eq!(
            split(answer),
            vec![
                Piece::Text("Your one meeting:"),
                Piece::Cite(Cite::Event {
                    day: jiff::civil::date(2026, 12, 8),
                    key: "maya@brightmoor.co_4k2j9_1796688000000".to_owned(),
                }),
            ]
        );
        // A key may hold colons, as an Outlook event's does.
        assert_eq!(
            cites(&split("[[event:2026-12-08:AAMkAGI2:THVQ=_1]]")),
            vec![Cite::Event {
                day: jiff::civil::date(2026, 12, 8),
                key: "AAMkAGI2:THVQ=_1".to_owned(),
            }]
        );
    }

    /// A key as an Outlook calendar makes it: the calendar's id and the series' id, each 156
    /// characters of URL-safe base64 with its padding, and the instance's start.
    fn outlook_key() -> String {
        let id = |folder: &str| {
            format!(
                "AAMkAGI2NGVhZTk0LTVhODgtNGQ0NC1hYTI2LThlNzYzMmM1NzFjZABGAAAAAADc{}AAA=",
                folder.repeat(2)
            )
        };
        format!(
            "{}_{}_1796688000000",
            id("Qx8W967B7TKBjgx9rVEURAQAiIsqMbYjsT5e-T7Kzow_"),
            id("iIsqMbYjsT5e-T7KzowPTAAAAAAFNAAABx8W967B7TKB")
        )
    }

    #[test]
    fn citations_keep_an_outlook_event_s_long_key() {
        let key = outlook_key();
        assert!(
            (280..=400).contains(&key.len()),
            "as long as a real one: {}",
            key.len()
        );
        for mark in ['-', '_', '='] {
            assert!(key.contains(mark), "{mark}");
        }
        let day = jiff::civil::date(2026, 12, 8);
        assert_eq!(
            split(&format!("Your one meeting:\n[[event:2026-12-08:{key}]]")),
            vec![
                Piece::Text("Your one meeting:"),
                Piece::Cite(Cite::Event {
                    day,
                    key: key.clone(),
                }),
            ]
        );
        // Every character a calendar's id or an event's may hold: an older Outlook id's `/` and
        // `+`, and a Google holiday calendar's `#`, `@` and `.`.
        for key in [
            "AAMkAGI2/TG93+AAA=_1765180800000",
            "en.usa#holiday@group.v.calendar.google.com_20261225",
            "maya@brightmoor.co_4k2j9_1796688000000",
        ] {
            assert_eq!(
                cites(&split(&format!("[[event:2026-12-08:{key}]]"))),
                vec![Cite::Event {
                    day,
                    key: key.to_owned(),
                }],
                "{key}"
            );
        }
        // A key is at most the 1024 bytes a link to an event carries, counted as the link
        // counts them. A thread's id is still at most 200 characters.
        let longest = "k".repeat(MAX_EVENT_KEY);
        assert_eq!(
            cites(&split(&format!("[[event:2026-12-08:{longest}]]"))),
            vec![Cite::Event {
                day,
                key: longest.clone(),
            }]
        );
        assert!(cites(&split(&format!("[[event:2026-12-08:{longest}k]]"))).is_empty());
        let wide = "é".repeat(MAX_EVENT_KEY / 2);
        assert_eq!(
            cites(&split(&format!("[[event:2026-12-08:{wide}]]"))).len(),
            1
        );
        assert!(cites(&split(&format!("[[event:2026-12-08:{wide}é]]"))).is_empty());
        assert!(cites(&split(&format!("[[thread:{key}]]"))).is_empty());
        // What a key may not hold is the same as ever.
        for malformed in ["a]b", "a b", "a\u{7}b", ""] {
            assert!(
                cites(&split(&format!("[[event:2026-12-08:{malformed}]]"))).is_empty(),
                "{malformed:?}"
            );
        }
    }

    #[test]
    fn pieces_are_read_one_at_a_time() {
        let answer = format!(
            "Figma's renewal [[thread:{FIGMA}]] is due first.\n[[thread:18c2 \n- [[thread:{LENA}]]\nThen rest."
        );
        // The same pieces as `split`, and nothing after the last.
        let mut read = pieces(&answer);
        let mut gathered = Vec::new();
        for piece in read.by_ref() {
            gathered.push(piece);
        }
        assert_eq!(gathered, split(&answer));
        assert_eq!(
            gathered,
            vec![
                Piece::Text("Figma's renewal"),
                thread(FIGMA),
                Piece::Text(" is due first."),
                thread(LENA),
                Piece::Text("Then rest."),
            ]
        );
        assert_eq!(read.next(), None);
        assert_eq!(read.next(), None);
        // A reader that stops early has read no further than it asked.
        assert_eq!(pieces(&answer).nth(1), Some(thread(FIGMA)));
        let shown = format!("{:?}", pieces(&answer));
        assert!(
            !shown.contains("Figma") && !shown.contains(FIGMA),
            "{shown}"
        );
    }

    #[test]
    fn a_megabyte_of_citations_is_read_in_time_in_proportion_to_its_length() {
        const MEBIBYTE: usize = 1 << 20;
        /// `unit` again and again, to a mebibyte.
        fn filled(unit: &str) -> String {
            unit.repeat(MEBIBYTE / unit.len() + 1)
        }
        let cited = format!("[[thread:{FIGMA}]]");
        // Each on one line, where the end of the line is a megabyte away from every citation
        // and every opening bracket.
        for (answer, cites_at_least) in [
            (filled(&cited), MEBIBYTE / cited.len()),
            (filled(&format!("{cited} ")), MEBIBYTE / (cited.len() + 1)),
            (filled("[[thread:18c2] "), 0),
            (filled("[[event:2026-12-08:k] "), 0),
            (filled("[[ thread "), 0),
            (filled("[["), 0),
            (filled("[[thread:"), 0),
            (filled("[[thread:18c2\n"), 0),
            (filled("- \n"), 0),
        ] {
            let started = std::time::Instant::now();
            let found = cites(&split(&answer)).len();
            let took = started.elapsed();
            assert!(
                found >= cites_at_least,
                "{found} citations, not {cites_at_least}"
            );
            // Read once, this takes a few hundredths of a second. Read again from every
            // citation, it took minutes.
            assert!(
                took < std::time::Duration::from_secs(5),
                "{took:?} for a megabyte that starts {:?}",
                &answer[..24]
            );
        }
    }

    #[test]
    fn debug_shows_lengths_and_none_of_the_words() {
        let shown = format!("{:?}", split(&format!("Lena's lease [[thread:{LENA}]]")));
        assert!(!shown.contains("Lena") && !shown.contains(LENA), "{shown}");
        assert!(shown.contains("12 characters"), "{shown}");
    }
}
