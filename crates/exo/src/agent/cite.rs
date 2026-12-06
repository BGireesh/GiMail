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

use jiff::civil::Date;

/// The most characters a cited id or key has.
const MAX_ID: usize = 200;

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
    let mut pieces = Vec::new();
    // Where the text not yet given out starts, and where the search for `[[` goes on from.
    let (mut text_from, mut at) = (0, 0);
    while let Some(found) = answer[at..].find("[[") {
        let open = at + found;
        let after = &answer[open + 2..];
        let Some((kind, body_at, exact)) = start_of(after) else {
            // Some other `[[`. A citation may start at its second bracket.
            at = open + 1;
            continue;
        };
        if let Some(text) = tidy(&answer[text_from..open]) {
            pieces.push(Piece::Text(text));
        }
        let body = &after[body_at..];
        let line = body.find(['\n', '\r']).unwrap_or(body.len());
        let (inner, taken) = match body[..line].find("]]") {
            Some(close) => (Some(&body[..close]), close + 2),
            None => (None, line),
        };
        let cite = inner.filter(|_| exact).and_then(|inner| parse(kind, inner));
        if let Some(cite) = cite {
            pieces.push(Piece::Cite(cite));
        }
        at = open + 2 + body_at + taken;
        text_from = at;
    }
    if let Some(text) = tidy(&answer[text_from..]) {
        pieces.push(Piece::Text(text));
    }
    pieces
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
            is_id(key).then(|| Cite::Event {
                day,
                key: key.to_owned(),
            })
        }
    }
}

/// Whether `id` can be a thread's id or an event's key: 1 to [`MAX_ID`] characters, none of
/// them a `]`, white space or a control character.
fn is_id(id: &str) -> bool {
    !id.is_empty()
        && id.chars().count() <= MAX_ID
        && !id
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

    #[test]
    fn debug_shows_lengths_and_none_of_the_words() {
        let shown = format!("{:?}", split(&format!("Lena's lease [[thread:{LENA}]]")));
        assert!(!shown.contains("Lena") && !shown.contains(LENA), "{shown}");
        assert!(shown.contains("12 characters"), "{shown}");
    }
}
