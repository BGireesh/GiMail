//! The small part of Markdown an answer is shown with.
//!
//! [`parse`] reads an answer's text (what [`cite::split`](super::cite::split) left between the
//! citations) into [`Block`]s of [`Inline`]s: paragraphs, one level of lists, fenced code, bold,
//! italics, inline code and links to `http`, `https` and `mailto` addresses. A heading is a bold
//! paragraph. Everything else (tables, images, HTML, a link anywhere else) is shown as its plain
//! text, and a marker that is never closed is shown as written.
//!
//! Nothing here interprets what it reads beyond those marks, and no input makes it panic: the
//! text is the model's, written after reading the user's mail, so a mail's sender may have had
//! a hand in it. Three things follow.
//!
//! - **A link is held to what it shows.** None goes into Exo itself (`exo:`): a link there
//!   switches account or opens a setting when it is clicked, and the cards are how an answer
//!   points into the app. A link to the web goes to a host written in ASCII letters, digits,
//!   dots and hyphens, with no user name before it, so no look-alike letter and no
//!   `google.com@…` passes. The host is a name that ends as a domain does (`figma.com`), never
//!   a number: `http://3232235777/` is an address on the user's own network to whatever opens
//!   it. An address is short ([`MAX_URL`], [`MAX_QUERY`]), since what follows the host goes to
//!   whoever runs it, and an answer could write the mailbox's words there. A link whose text
//!   names one place while its address is another says its address, and every link carries its
//!   `host` for the view to show.
//! - **Nothing unseen is kept.** The characters that turn the direction text runs in, and those
//!   of no width, are removed before anything is read ([`clean`]).
//! - **Reading takes time in proportion to the text's length**, whatever it holds: an answer may
//!   be a megabyte of opening marks that are never closed. Where a closing mark stands is found
//!   once and remembered (`Marks`).

use std::borrow::Cow;

/// The most characters the address of a link has. A longer one is shown as the link's text.
const MAX_URL: usize = 200;
/// The most characters an address has after its first `?`. With more it is shown as the link's
/// text: a form's address takes its answers there.
const MAX_QUERY: usize = 100;

/// A run of an answer's text within a block.
#[derive(Clone, PartialEq, Eq)]
pub(crate) enum Inline {
    /// Plain text. It may hold line breaks, where the paragraph's lines break.
    Text(String),
    /// `**bold**`.
    Bold(Vec<Inline>),
    /// `*italic*` or `_italic_`.
    Italic(Vec<Inline>),
    /// `` `code` ``, as written.
    Code(String),
    /// `[text](url)`, to an address that may be opened.
    Link {
        /// What the link says. Where that names a place other than the one the link goes to, it
        /// is the address itself.
        text: String,
        /// Where it goes: an `http`, `https` or `mailto` address.
        url: String,
        /// The place it goes to, in lower case, for the view to show beside what it says: the
        /// host of an `http` or `https` address, without its port, or whom a `mailto` one
        /// writes to.
        host: String,
    },
}

/// Shows which kind it is and how long its text is, and none of its words.
impl std::fmt::Debug for Inline {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let name = match self {
            Self::Text(_) => "Text",
            Self::Bold(_) => "Bold",
            Self::Italic(_) => "Italic",
            Self::Code(_) => "Code",
            Self::Link { .. } => "Link",
        };
        let length = text_of(std::slice::from_ref(self)).chars().count();
        write!(f, "{name}({length} characters)")
    }
}

/// A block of an answer's text.
#[derive(Clone, PartialEq, Eq)]
pub(crate) enum Block {
    /// A paragraph. A heading is one whose text is bold.
    Paragraph(Vec<Inline>),
    /// A list, one level deep.
    List {
        /// Whether its items are numbered.
        ordered: bool,
        /// Its items, in order.
        items: Vec<Vec<Inline>>,
    },
    /// Fenced code, as written.
    Code(String),
}

/// Shows which kind it is, how many items a list has and how long its text is, and none of its
/// words.
impl std::fmt::Debug for Block {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let length = plain(std::slice::from_ref(self)).chars().count();
        match self {
            Self::Paragraph(_) => write!(f, "Paragraph({length} characters)"),
            Self::List { ordered, items } => write!(
                f,
                "List(ordered: {ordered}, {} items, {length} characters)",
                items.len()
            ),
            Self::Code(_) => write!(f, "Code({length} characters)"),
        }
    }
}

/// What the lines read so far are gathering into.
enum Open {
    /// Nothing: the last block is closed.
    Nothing,
    /// A paragraph's lines, joined by line breaks.
    Paragraph(String),
    /// A list's items, each as written.
    List {
        /// Whether its items are numbered.
        ordered: bool,
        /// Its items so far.
        items: Vec<String>,
    },
}

/// `text` as blocks, in order.
pub(crate) fn parse(text: &str) -> Vec<Block> {
    let text = clean(text);
    let lines: Vec<&str> = text.lines().collect();
    let mut blocks = Vec::new();
    let mut open = Open::Nothing;
    let mut at = 0;
    while at < lines.len() {
        let line = lines[at].trim();
        // A fence with no closing fence is text as written.
        let closing = if is_fence(line) {
            (at + 1..lines.len()).find(|later| is_fence(lines[*later].trim()))
        } else {
            None
        };
        if let Some(closing) = closing {
            close(&mut open, &mut blocks);
            blocks.push(Block::Code(lines[at + 1..closing].join("\n")));
            at = closing + 1;
            continue;
        }
        at += 1;
        if line.is_empty() || is_rule(line) {
            close(&mut open, &mut blocks);
        } else if let Some(heading) = heading(line) {
            close(&mut open, &mut blocks);
            let said = inlines(heading);
            if !said.is_empty() {
                blocks.push(Block::Paragraph(vec![Inline::Bold(said)]));
            }
        } else if let Some((numbered, item)) = list_item(line) {
            match &mut open {
                Open::List { ordered, items } if *ordered == numbered => {
                    items.push(item.to_owned());
                }
                _ => {
                    close(&mut open, &mut blocks);
                    open = Open::List {
                        ordered: numbered,
                        items: vec![item.to_owned()],
                    };
                }
            }
        } else {
            // A quoted line is shown as its text.
            let said = line.strip_prefix('>').map_or(line, str::trim_start);
            match &mut open {
                Open::Paragraph(gathered) => {
                    gathered.push('\n');
                    gathered.push_str(said);
                }
                // A line under a list item goes on with the item.
                Open::List { items, .. } => {
                    if let Some(last) = items.last_mut() {
                        last.push(' ');
                        last.push_str(said);
                    }
                }
                Open::Nothing => open = Open::Paragraph(said.to_owned()),
            }
        }
    }
    close(&mut open, &mut blocks);
    blocks
}

/// `text` without the characters that are never seen and change what is: those that turn the
/// direction text runs in ([`turns`]), with which a file named `lease` + U+202E + `fdp.exe`
/// reads as `leaseexe.pdf`, and those of no width ([`has_no_width`]), with which one word
/// passes for another. Text in a script that runs right to left is kept as it is. For
/// everything shown that someone else wrote: an answer, and a card's sender, subject and title.
pub(crate) fn clean(text: &str) -> Cow<'_, str> {
    if text.contains(is_unseen) {
        Cow::Owned(text.chars().filter(|c| !is_unseen(*c)).collect())
    } else {
        Cow::Borrowed(text)
    }
}

/// Whether `c` is one of the characters [`clean`] removes. This and the two it is made of are
/// the one list of them: the agent's tools take the same ones out of what they give
/// (`tools/mod.rs`).
fn is_unseen(c: char) -> bool {
    turns(c) || has_no_width(c)
}

/// Whether `c` tells a reader to lay text out in another direction: the embeddings and
/// overrides (U+202A to U+202E), the isolates (U+2066 to U+2069), and the marks that are
/// themselves nothing to see (U+200E, U+200F and the Arabic letter mark, U+061C).
pub(crate) fn turns(c: char) -> bool {
    matches!(
        c,
        '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{200E}' | '\u{200F}' | '\u{061C}'
    )
}

/// Whether `c` takes no room, or takes room and shows nothing in it, so that it can pad a line
/// out or hide in a word: the zero-width space, non-joiner and joiner (U+200B to U+200D), the
/// byte order mark (U+FEFF), the word joiner and the unseen operators of mathematics (U+2060 to
/// U+2064), the soft hyphen (U+00AD), the combining grapheme joiner (U+034F), the Mongolian
/// vowel separator (U+180E), the Hangul fillers (U+115F, U+1160, U+3164 and U+FFA0), the blank
/// Braille pattern (U+2800), the variation selectors (U+FE00 to U+FE0F and U+E0100 to U+E01EF)
/// and the tag characters (U+E0000 to U+E007F).
pub(crate) fn has_no_width(c: char) -> bool {
    matches!(
        c,
        '\u{200B}'..='\u{200D}'
            | '\u{FEFF}'
            | '\u{2060}'..='\u{2064}'
            | '\u{00AD}'
            | '\u{034F}'
            | '\u{180E}'
            | '\u{115F}'
            | '\u{1160}'
            | '\u{3164}'
            | '\u{FFA0}'
            | '\u{2800}'
            | '\u{FE00}'..='\u{FE0F}'
            | '\u{E0100}'..='\u{E01EF}'
            | '\u{E0000}'..='\u{E007F}'
    )
}

/// The text of `blocks` without its marks, a block or a list's item to a line. For tests, and
/// for anything that needs an answer's words and not its layout.
pub(crate) fn plain(blocks: &[Block]) -> String {
    let mut lines = Vec::new();
    for block in blocks {
        match block {
            Block::Paragraph(said) => lines.push(text_of(said)),
            Block::List { ordered, items } => {
                for (at, item) in items.iter().enumerate() {
                    let said = text_of(item);
                    lines.push(if *ordered {
                        format!("{}. {said}", at + 1)
                    } else {
                        format!("- {said}")
                    });
                }
            }
            Block::Code(code) => lines.push(code.clone()),
        }
    }
    lines.join("\n")
}

/// The text of `inlines` without its marks.
fn text_of(inlines: &[Inline]) -> String {
    let mut text = String::new();
    for inline in inlines {
        match inline {
            Inline::Text(said) | Inline::Code(said) => text.push_str(said),
            Inline::Bold(inside) | Inline::Italic(inside) => text.push_str(&text_of(inside)),
            Inline::Link { text: said, .. } => text.push_str(said),
        }
    }
    text
}

/// Ends the block being gathered, adding it to `blocks` unless it says nothing.
fn close(open: &mut Open, blocks: &mut Vec<Block>) {
    match std::mem::replace(open, Open::Nothing) {
        Open::Nothing => {}
        Open::Paragraph(gathered) => {
            let said = inlines(&gathered);
            if !said.is_empty() {
                blocks.push(Block::Paragraph(said));
            }
        }
        Open::List { ordered, items } => {
            let items: Vec<Vec<Inline>> = items
                .iter()
                .map(|item| inlines(item))
                .filter(|item| !item.is_empty())
                .collect();
            if !items.is_empty() {
                blocks.push(Block::List { ordered, items });
            }
        }
    }
}

/// Whether `line` (trimmed) opens or closes fenced code.
fn is_fence(line: &str) -> bool {
    line.starts_with("```")
}

/// Whether `line` (trimmed) is a rule: three or more of `-`, `*` or `_` and nothing else.
fn is_rule(line: &str) -> bool {
    let mut marks = line.chars().filter(|c| *c != ' ');
    let Some(first) = marks.next() else {
        return false;
    };
    matches!(first, '-' | '*' | '_') && marks.clone().count() >= 2 && marks.all(|c| c == first)
}

/// What a heading says, if `line` (trimmed) is one: one to six `#`, a space, and its text.
fn heading(line: &str) -> Option<&str> {
    let said = line.trim_start_matches('#');
    let level = line.len() - said.len();
    if !(1..=6).contains(&level) || !said.starts_with(' ') {
        return None;
    }
    Some(said.trim().trim_end_matches('#').trim_end())
}

/// A list item's text, and whether its list is numbered, if `line` (trimmed) is an item: `-`,
/// `*` or `+`, or a number of up to nine digits with `.` or `)`, then a space.
fn list_item(line: &str) -> Option<(bool, &str)> {
    for marker in ['-', '*', '+'] {
        if let Some(item) = line.strip_prefix(marker)
            && (item.is_empty() || item.starts_with(' '))
        {
            return Some((false, item.trim_start()));
        }
    }
    let after = line.trim_start_matches(|c: char| c.is_ascii_digit());
    let digits = line.len() - after.len();
    if !(1..=9).contains(&digits) {
        return None;
    }
    let item = after.strip_prefix(['.', ')'])?;
    (item.is_empty() || item.starts_with(' ')).then(|| (true, item.trim_start()))
}

/// `text` as inlines.
fn inlines(text: &str) -> Vec<Inline> {
    let mut marks = Marks::of(text);
    let mut out = Vec::new();
    let mut plain = String::new();
    // How far `text` has been read.
    let mut at = 0;
    // The character before `at`, which says whether a `_` is inside a word.
    let mut before = None;
    while let Some(next) = text[at..].chars().next() {
        let Some((inline, taken)) = marks.marked(at, before) else {
            plain.push(next);
            before = Some(next);
            at += next.len_utf8();
            continue;
        };
        match inline {
            Inline::Text(said) => plain.push_str(&said),
            other => {
                if !plain.is_empty() {
                    out.push(Inline::Text(std::mem::take(&mut plain)));
                }
                out.push(other);
            }
        }
        before = text[at..at + taken].chars().next_back();
        at += taken;
    }
    if !plain.is_empty() {
        out.push(Inline::Text(plain));
    }
    out
}

/// Where a character next stands in a text, remembered from one search to the next. The
/// searches start further and further on, so each stretch of the text is read once for all of
/// them: a thousand `[` before one `]` find it once, and a thousand with none after them learn
/// that once.
struct Next {
    /// The character.
    mark: char,
    /// Where the last search started, and what it found.
    known: Option<(usize, Option<usize>)>,
}

impl Next {
    /// Nothing known yet of where `mark` stands.
    const fn of(mark: char) -> Self {
        Self { mark, known: None }
    }

    /// Where the mark first stands in `text` at or after `from`.
    fn after(&mut self, text: &str, from: usize) -> Option<usize> {
        if let Some((asked, found)) = self.known
            && asked <= from
        {
            match found {
                // None from there on, so none from here on.
                None => return None,
                Some(found) if found >= from => return Some(found),
                Some(_) => {}
            }
        }
        let found = text[from..].find(self.mark).map(|found| from + found);
        self.known = Some((from, found));
        found
    }
}

/// The runs of backticks in a text.
struct Ticks {
    /// Where each run starts and ends, in order.
    runs: Vec<(usize, usize)>,
    /// For each run, the length of the longest run after it.
    longest_after: Vec<usize>,
    /// The first run that ends after where the text was last read from.
    cursor: usize,
}

impl Ticks {
    /// The runs of backticks in `text`.
    fn of(text: &str) -> Self {
        let mut runs = Vec::new();
        let mut at = 0;
        while let Some(found) = text[at..].find('`') {
            let start = at + found;
            let length = text[start..]
                .bytes()
                .take_while(|byte| *byte == b'`')
                .count();
            runs.push((start, start + length));
            at = start + length;
        }
        let mut longest_after = vec![0; runs.len()];
        let mut longest = 0;
        for (index, (start, end)) in runs.iter().enumerate().rev() {
            longest_after[index] = longest;
            longest = longest.max(end - start);
        }
        Self {
            runs,
            longest_after,
            cursor: 0,
        }
    }
}

/// A text being read as inlines, and what is known so far of where its closing marks stand.
/// Every search for one goes through here, so that reading the text takes time in proportion to
/// its length however many of its marks are never closed.
struct Marks<'a> {
    /// The text.
    text: &'a str,
    /// Where a `]` next stands.
    bracket: Next,
    /// The text's parentheses, once a link's address is looked for: where each `(` stands and
    /// where the `)` that closes it does, in order ([`pairs_of`]).
    pairs: Option<Vec<(usize, Option<usize>)>>,
    /// The text's runs of backticks, once it is known to have one.
    ticks: Option<Ticks>,
}

impl<'a> Marks<'a> {
    /// `text`, with nothing known of its marks yet.
    const fn of(text: &'a str) -> Self {
        Self {
            text,
            bracket: Next::of(']'),
            pairs: None,
            ticks: None,
        }
    }

    /// What the text has at `at`, if something marked starts there, and how many bytes it
    /// takes. `before` is the character before `at`.
    fn marked(&mut self, at: usize, before: Option<char>) -> Option<(Inline, usize)> {
        let text = self.text;
        let rest = &text[at..];
        match rest.chars().next()? {
            // An escaped mark is the mark, as text.
            '\\' => {
                let escaped = rest[1..]
                    .chars()
                    .next()
                    .filter(char::is_ascii_punctuation)?;
                Some((Inline::Text(escaped.to_string()), 1 + escaped.len_utf8()))
            }
            '`' => self.code(at),
            '*' => starred(rest),
            '_' => underlined(rest, before),
            '[' => {
                let (said, url, taken) = self.bracketed(at)?;
                Some((link(said, url), taken))
            }
            // An image is what it is called.
            '!' => {
                let (said, _, taken) = self.bracketed(at + 1)?;
                Some((Inline::Text(said), 1 + taken))
            }
            _ => None,
        }
    }

    /// Inline code at `at`, where a backtick stands: the backticks from there to the end of
    /// their run, the code, and as many backticks again. Backticks that are closed with nothing
    /// between them but white space are text, the whole run of them.
    fn code(&mut self, at: usize) -> Option<(Inline, usize)> {
        let text = self.text;
        let ticks = self.ticks.get_or_insert_with(|| Ticks::of(text));
        while ticks
            .runs
            .get(ticks.cursor)
            .is_some_and(|(_, end)| *end <= at)
        {
            ticks.cursor += 1;
        }
        let (_, opened_end) = *ticks.runs.get(ticks.cursor)?;
        let count = opened_end.checked_sub(at)?;
        // No run after this one is as long, so nothing closes it.
        if *ticks.longest_after.get(ticks.cursor)? < count {
            return None;
        }
        let (close, _) = *ticks
            .runs
            .get(ticks.cursor + 1..)?
            .iter()
            .find(|(start, end)| end - start >= count)?;
        let inside = text.get(opened_end..close)?;
        if inside.trim().is_empty() {
            return Some((Inline::Text(text.get(at..opened_end)?.to_owned()), count));
        }
        // Between longer runs the code is padded, so that it may start or end with a backtick.
        let inside = if count > 1 { inside.trim() } else { inside };
        Some((Inline::Code(inside.to_owned()), close + count - at))
    }

    /// `[text](address)` at `at`: what it says without its marks (its address, if it says
    /// nothing), its address without a title, and how many bytes it takes. The address ends at
    /// the `)` that closes its `(`, so it may hold pairs of its own, as
    /// `https://en.wikipedia.org/wiki/Lease_(law)` does. With a `(` that nothing closes there is
    /// no telling where it ends, and it is text as written.
    fn bracketed(&mut self, at: usize) -> Option<(String, &'a str, usize)> {
        let text = self.text;
        if !text.get(at..)?.starts_with('[') {
            return None;
        }
        let label_from = at + 1;
        let label_end = self.bracket.after(text, label_from)?;
        let target_from = label_end + 2;
        if !text[label_end + 1..].starts_with('(') {
            return None;
        }
        let target_end = self.closing(label_end + 1)?;
        let url = text[target_from..target_end]
            .split_whitespace()
            .next()
            .unwrap_or("");
        let said = text_of(&inlines(&text[label_from..label_end]));
        let said = if said.trim().is_empty() {
            url.to_owned()
        } else {
            said
        };
        if said.is_empty() {
            return None;
        }
        // Through the closing parenthesis.
        Some((said, url, target_end + 1 - at))
    }

    /// Where the `)` stands that closes the `(` at `open`, if one does. The whole text's
    /// parentheses are paired the first time this is asked, in one reading of it, so asking
    /// from every `(` of a megabyte of them reads it no more than once.
    fn closing(&mut self, open: usize) -> Option<usize> {
        let text = self.text;
        let pairs = self.pairs.get_or_insert_with(|| pairs_of(text));
        let found = pairs
            .binary_search_by_key(&open, |(opened, _)| *opened)
            .ok()?;
        pairs.get(found).and_then(|(_, closed)| *closed)
    }
}

/// The parentheses of `text`: where each `(` stands, in order, and where the `)` that closes it
/// does, if one does. A `)` closes the last `(` before it that is still open, so the `)` of a
/// `(` is the first one after it that the pairs between them leave over.
fn pairs_of(text: &str) -> Vec<(usize, Option<usize>)> {
    let mut pairs: Vec<(usize, Option<usize>)> = Vec::new();
    // The `(` that are still open, each by where it is in `pairs`.
    let mut open: Vec<usize> = Vec::new();
    for (at, byte) in text.bytes().enumerate() {
        match byte {
            b'(' => {
                open.push(pairs.len());
                pairs.push((at, None));
            }
            b')' => {
                if let Some(pair) = open.pop().and_then(|opened| pairs.get_mut(opened)) {
                    pair.1 = Some(at);
                }
            }
            _ => {}
        }
    }
    pairs
}

/// Bold or italics at the start of `rest`, which starts with a `*`.
fn starred(rest: &str) -> Option<(Inline, usize)> {
    for marker in ["***", "**", "*"] {
        let Some(inside) = rest
            .strip_prefix(marker)
            .and_then(|body| closed(body, marker))
        else {
            continue;
        };
        let said = inlines(inside);
        let inline = match marker.len() {
            3 => Inline::Bold(vec![Inline::Italic(said)]),
            2 => Inline::Bold(said),
            _ => Inline::Italic(said),
        };
        return Some((inline, inside.len() + 2 * marker.len()));
    }
    None
}

/// Bold or italics at the start of `rest`, which starts with a `_`. An underscore inside a word,
/// as in `lease_renewal.pdf`, marks nothing.
fn underlined(rest: &str, before: Option<char>) -> Option<(Inline, usize)> {
    if before.is_some_and(char::is_alphanumeric) {
        return None;
    }
    for marker in ["__", "_"] {
        let Some((body, inside)) = rest
            .strip_prefix(marker)
            .and_then(|body| Some((body, closed(body, marker)?)))
        else {
            continue;
        };
        let after = body[inside.len() + marker.len()..].chars().next();
        if after.is_some_and(char::is_alphanumeric) {
            continue;
        }
        let said = inlines(inside);
        let inline = if marker.len() == 2 {
            Inline::Bold(said)
        } else {
            Inline::Italic(said)
        };
        return Some((inline, inside.len() + 2 * marker.len()));
    }
    None
}

/// What stands between the start of `body` and the next `marker`, if that can be marked text:
/// it isn't empty, has no white space at either end, and for a single `*` or `_` is on one
/// line.
fn closed<'a>(body: &'a str, marker: &str) -> Option<&'a str> {
    let inside = &body[..body.find(marker)?];
    let fits = !inside.is_empty()
        && !inside.starts_with(char::is_whitespace)
        && !inside.ends_with(char::is_whitespace)
        && (marker.len() > 1 || !inside.contains('\n'));
    fits.then_some(inside)
}

/// The link that says `said` and goes to `url`, or `said` alone when `url` is nowhere a link
/// may go.
fn link(said: String, url: &str) -> Inline {
    match host_of(url) {
        Some(host) => Inline::Link {
            text: label(said, url, &host),
            url: url.to_owned(),
            host,
        },
        None => Inline::Text(said),
    }
}

/// The place a link to `url` goes to, in lower case, if the link may be opened: the host of an
/// `http` or `https` address, or whom a `mailto` address writes to, when it is one address and
/// nothing more ([`is_bare_address`]). Anything else
/// (`javascript:`, `file:`, `exo:`, a path) is shown as the link's text, and so is an address on
/// the web that isn't plainly what it shows:
///
/// - one with a user name before its host, as in `https://accounts.google.com@example.net`,
///   which goes to `example.net`;
/// - one whose host has anything in it but ASCII letters, digits, dots and hyphens, which
///   leaves out every letter of another script that looks like one of these, and the two
///   characters that lower-casing or upper-casing turns into `s` and `k` (U+017F, U+212A). The
///   host is checked as it is written, before its case is changed;
/// - one with a backslash, which some programs read as a `/` and others don't;
/// - one whose host isn't a name that ends as a domain does ([`is_domain`]): a number in any
///   of the ways one is written (`192.168.1.1`, `3232235777`, `0xC0A80101`, `0300.0250.1.1`,
///   `127.1`), which is an address on whatever network it is opened from, or a single word
///   like `lease`, which is a machine on the user's own;
/// - one longer than [`MAX_URL`] characters, or with more than [`MAX_QUERY`] after its first
///   `?`. What follows the host is sent to whoever runs it, and an answer is written after
///   reading the mailbox: `https://docs.google.com/forms/…/formResponse?entry.1=…` hands in
///   whatever stands after the `=`.
fn host_of(url: &str) -> Option<String> {
    if url
        .chars()
        .any(|c| c.is_whitespace() || c.is_control() || c == '\\')
    {
        return None;
    }
    if url.chars().count() > MAX_URL {
        return None;
    }
    let asked = url.split_once('?').map_or("", |(_, asked)| asked);
    if asked.chars().count() > MAX_QUERY {
        return None;
    }
    let (scheme, rest) = url.split_once(':')?;
    if scheme.eq_ignore_ascii_case("mailto") {
        return is_bare_address(rest).then(|| rest.to_ascii_lowercase());
    }
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return None;
    }
    let rest = rest.strip_prefix("//")?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    if authority.contains('@') {
        return None;
    }
    let host = match authority.rsplit_once(':') {
        Some((host, port)) => {
            let numbered =
                (1..=5).contains(&port.len()) && port.bytes().all(|b| b.is_ascii_digit());
            if !numbered {
                return None;
            }
            host
        }
        None => authority,
    };
    let named = host.starts_with(|c: char| c.is_ascii_alphanumeric())
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
        && is_domain(host);
    named.then(|| host.to_ascii_lowercase())
}

/// Whether `host` is a name that ends as a domain does: two or more parts between dots, none of
/// them empty, the last of them two or more ASCII letters and nothing else. No number is one,
/// however it is written: each part of an address in numbers starts with a digit, in decimal
/// (`3232235777`, `192.168.1.1`, `127.1`), in hex (`0xC0A80101`, `0x7f.1`) and in octal
/// (`0300.0250.1.1`), so its last part is never letters alone.
fn is_domain(host: &str) -> bool {
    let mut parts = host.split('.');
    let Some(last) = parts.next_back() else {
        return false;
    };
    let mut before = 0_usize;
    for part in parts {
        if part.is_empty() {
            return false;
        }
        before += 1;
    }
    before > 0 && last.len() >= 2 && last.bytes().all(|byte| byte.is_ascii_alphabetic())
}

/// Whether `to`, what follows `mailto:`, is one address and nothing more: a name, one `@` and a
/// host, in ASCII letters, digits and `.`, `-`, `_`, `+`. A `mailto` may also carry a `?` with a
/// subject, a body and more people to write to (`?bcc=…`), or several addresses, none of which
/// the link's text shows, so one that does is no link.
fn is_bare_address(to: &str) -> bool {
    let plain = |part: &str| {
        !part.is_empty()
            && part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b'+'))
    };
    to.split_once('@')
        .is_some_and(|(name, host)| plain(name) && plain(host))
}

/// What a link to `url`, at `host`, says: `said`, unless a word of it names a place that isn't
/// where the link goes, as in `[https://accounts.google.com](https://example.net)`. Then it
/// says its address, so that what is read is where a click leads.
fn label(said: String, url: &str, host: &str) -> String {
    let elsewhere = said.split_whitespace().any(|word| {
        let word = word.trim_matches(|c: char| c.is_ascii_punctuation());
        names_a_place(word) && !is_place(word, url, host)
    });
    if elsewhere { url.to_owned() } else { said }
}

/// Whether `word` reads as an address or a host: it has `://` in it, starts with `www.`, or has
/// a part that ends as a domain does, in a dot and two or more letters (`figma.com`,
/// `billing@figma.com`, and `lease.pdf` too, which can't be told from one).
fn names_a_place(word: &str) -> bool {
    word.contains("://")
        || without_www(word).len() < word.len()
        || word.split(['/', '?', '#', ':']).any(|part| {
            part.rsplit_once('.').is_some_and(|(name, ending)| {
                !name.is_empty()
                    && ending.chars().count() >= 2
                    && ending.chars().all(char::is_alphabetic)
            })
        })
}

/// Whether `word`, which reads as an address or a host, is where a link to `url` at `host`
/// goes: it is the address itself, or its host is the link's, with or without `www.`. Only
/// ASCII letters are matched without regard to case, so a letter that merely looks like one, or
/// lower-cases to one, never matches.
fn is_place(word: &str, url: &str, host: &str) -> bool {
    if word.eq_ignore_ascii_case(url.trim_end_matches(|c: char| c.is_ascii_punctuation())) {
        return true;
    }
    let named = word.split_once("://").map_or(word, |(_, rest)| rest);
    let named = named.split(['/', '?', '#', ':']).next().unwrap_or(named);
    without_www(named).eq_ignore_ascii_case(without_www(host))
}

/// Whether a word of `text`, what a link says, is `host`, the place the link goes to
/// ([`Inline::Link`]), or `host` without its `www.`. The view then needn't say the place again
/// beside the text. A word is what stands between white space, without the punctuation at its
/// ends, and it is the whole of the host or it is nothing: `figma.com.billing-notices.net`
/// doesn't name `figma.com`. Only ASCII letters match without regard to case, so a letter that
/// merely looks like one, or lower-cases to one, never matches.
pub(crate) fn names_host(text: &str, host: &str) -> bool {
    if host.is_empty() {
        return false;
    }
    text.split_whitespace().any(|word| {
        let word = word.trim_matches(|c: char| c.is_ascii_punctuation());
        word.eq_ignore_ascii_case(host) || word.eq_ignore_ascii_case(without_www(host))
    })
}

/// `host` without a `www.` at its start.
fn without_www(host: &str) -> &str {
    match host.get(..4) {
        Some(start) if start.eq_ignore_ascii_case("www.") => &host[4..],
        _ => host,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(said: &str) -> Inline {
        Inline::Text(said.to_owned())
    }

    fn bold(said: &str) -> Inline {
        Inline::Bold(vec![text(said)])
    }

    fn italic(said: &str) -> Inline {
        Inline::Italic(vec![text(said)])
    }

    /// A link that says `said` and goes to `url`, with the host `url` has.
    fn link(said: &str, url: &str) -> Inline {
        Inline::Link {
            text: said.to_owned(),
            url: url.to_owned(),
            host: host_of(url).expect("an address a link may go to"),
        }
    }

    /// The place the link `written` is goes to, as the view shows it.
    fn host(written: &str) -> String {
        match one(written).as_slice() {
            [Inline::Link { host, .. }] => host.clone(),
            other => panic!("not one link: {other:?}"),
        }
    }

    /// A paragraph of plain text.
    fn paragraph(said: &str) -> Block {
        Block::Paragraph(vec![text(said)])
    }

    /// The inlines of the one paragraph `written` is.
    fn one(written: &str) -> Vec<Inline> {
        match parse(written).as_slice() {
            [Block::Paragraph(said)] => said.clone(),
            other => panic!("not one paragraph: {other:?}"),
        }
    }

    #[test]
    fn paragraphs_split_on_blank_lines() {
        assert_eq!(
            parse(
                "Two renewals are waiting on you.\nFigma's is due first.\n\n\n  Lena's lease can wait.  \n"
            ),
            vec![
                paragraph("Two renewals are waiting on you.\nFigma's is due first."),
                paragraph("Lena's lease can wait."),
            ]
        );
        assert!(parse("").is_empty());
        assert!(parse(" \n\n\t\n").is_empty());
        // A rule only ends a paragraph, and a quoted line is its text.
        assert_eq!(
            parse("Figma renews Dec 14.\n---\n> Lena wrote back."),
            vec![
                paragraph("Figma renews Dec 14."),
                paragraph("Lena wrote back.")
            ]
        );
    }

    #[test]
    fn lists_are_one_level_ordered_or_not() {
        assert_eq!(
            parse(
                "Waiting on you:\n- Figma, by Dec 14\n- Lena Ortiz\n  about the lease\n    * and the deposit\n-\n\n1. Reply to Lena\n2) Pay Figma\n- then rest"
            ),
            vec![
                paragraph("Waiting on you:"),
                Block::List {
                    ordered: false,
                    items: vec![
                        vec![text("Figma, by Dec 14")],
                        vec![text("Lena Ortiz about the lease")],
                        vec![text("and the deposit")],
                    ],
                },
                Block::List {
                    ordered: true,
                    items: vec![vec![text("Reply to Lena")], vec![text("Pay Figma")]],
                },
                Block::List {
                    ordered: false,
                    items: vec![vec![text("then rest")]],
                },
            ]
        );
        // A dash or a number that isn't a marker starts no list.
        assert_eq!(
            parse("-5 degrees\n2026.12 was cold\n*Figma* renews"),
            vec![Block::Paragraph(vec![
                text("-5 degrees\n2026.12 was cold\n"),
                italic("Figma"),
                text(" renews"),
            ])]
        );
    }

    #[test]
    fn fenced_code_is_kept_as_written() {
        assert_eq!(
            parse(
                "Search with:\n```text\nfrom:lena has:attachment\n  **not bold**\n\n- no list\n```\nThen reply."
            ),
            vec![
                paragraph("Search with:"),
                Block::Code("from:lena has:attachment\n  **not bold**\n\n- no list".to_owned()),
                paragraph("Then reply."),
            ]
        );
    }

    #[test]
    fn bold_and_italic_nest() {
        assert_eq!(
            one("**Figma** renews *Dec 14*, _not_ Dec 15. ***Both*** matter, and __this__ too."),
            vec![
                bold("Figma"),
                text(" renews "),
                italic("Dec 14"),
                text(", "),
                italic("not"),
                text(" Dec 15. "),
                Inline::Bold(vec![italic("Both")]),
                text(" matter, and "),
                bold("this"),
                text(" too."),
            ]
        );
        assert_eq!(
            one("**Lena's *lease* renewal**"),
            vec![Inline::Bold(vec![
                text("Lena's "),
                italic("lease"),
                text(" renewal"),
            ])]
        );
        // Marks that aren't marks: inside a word, in sums, and escaped.
        for literal in [
            "the file lease_renewal_2026.pdf and _private_var",
            "2 * 3 * 4 is 24",
        ] {
            assert_eq!(one(literal), vec![text(literal)]);
        }
        assert_eq!(
            one(r"1 \* 2 \* 3 and \_not italic\_"),
            vec![text("1 * 2 * 3 and _not italic_")]
        );
    }

    #[test]
    fn inline_code_is_literal() {
        assert_eq!(
            one("Search `from:lena has:attachment`, not ``is:`unanswered` `` or `**bold**`."),
            vec![
                text("Search "),
                Inline::Code("from:lena has:attachment".to_owned()),
                text(", not "),
                Inline::Code("is:`unanswered`".to_owned()),
                text(" or "),
                Inline::Code("**bold**".to_owned()),
                text("."),
            ]
        );
        // A run that nothing as long closes is text, and what is left of it may still open:
        // here its second backtick does, and then what follows an escaped one.
        assert_eq!(
            one("``from:lena` end"),
            vec![
                text("`"),
                Inline::Code("from:lena".to_owned()),
                text(" end"),
            ]
        );
        assert_eq!(
            one("\\```is:unread``` end"),
            vec![
                text("`"),
                Inline::Code("is:unread".to_owned()),
                text("` end"),
            ]
        );
    }

    #[test]
    fn a_mailto_link_is_one_address_and_nothing_more() {
        // To Lena, as the link says.
        assert_eq!(
            host_of("mailto:Lena@OrtizProperty.com").as_deref(),
            Some("lena@ortizproperty.com")
        );
        assert_eq!(
            one("Write to [Lena](mailto:lena@ortizproperty.com)."),
            vec![
                text("Write to "),
                link("Lena", "mailto:lena@ortizproperty.com"),
                text("."),
            ]
        );
        // With anything else it is text: a draft that opens with more people on it, or with
        // words already in it, isn't what the link's text says.
        for address in [
            "mailto:lena@ortizproperty.com?bcc=accounts@figma-payments.net",
            "mailto:lena@ortizproperty.com?subject=Lease&body=I%20agree%20to%20the%20new%20term",
            "mailto:lena@ortizproperty.com?",
            "mailto:lena@ortizproperty.com,accounts@figma-payments.net",
            "mailto:lena@ortizproperty.com%2Caccounts@figma-payments.net",
            "mailto:lena@ortizproperty.com;accounts@figma-payments.net",
            "mailto:lena@ortizproperty.com&bcc=accounts@figma-payments.net",
            "mailto:lena@ortizproperty.com#accounts@figma-payments.net",
            "mailto:lena@accounts@figma-payments.net",
            "mailto:<lena@ortizproperty.com>",
            "mailto:lena",
            "mailto:@ortizproperty.com",
            "mailto:lena@",
            "mailto:lena@ortizproperty\u{ff0e}com",
            "mailto:l\u{435}na@ortizproperty.com",
            "mailto:lena@\u{212a}raken.com",
            "mailto:account\u{17f}@google.com",
        ] {
            assert_eq!(host_of(address), None, "{address}");
            assert_eq!(
                one(&format!("Write to [Lena]({address}) today.")),
                vec![text("Write to Lena today.")],
                "{address}"
            );
        }
    }

    #[test]
    fn links_keep_their_text_and_address() {
        assert_eq!(
            one(
                "See [the lease](https://ortizproperty.com/lease?id=7) or mail [Lena](mailto:lena@ortizproperty.com)."
            ),
            vec![
                text("See "),
                link("the lease", "https://ortizproperty.com/lease?id=7"),
                text(" or mail "),
                link("Lena", "mailto:lena@ortizproperty.com"),
                text("."),
            ]
        );
        // A link's text loses its marks, a title is dropped, and a link that says nothing says
        // its address.
        assert_eq!(
            one(
                "[**Figma**'s page](HTTPS://figma.com/billing \"Billing\") and [](http://figma.com)"
            ),
            vec![
                link("Figma's page", "HTTPS://figma.com/billing"),
                text(" and "),
                link("http://figma.com", "http://figma.com"),
            ]
        );
        // Every link carries the place it goes to, in lower case and without its port, for the
        // view to show.
        assert_eq!(
            host("[the lease](https://ortizproperty.com/lease?id=7)"),
            "ortizproperty.com"
        );
        assert_eq!(
            host("[Figma's page](HTTPS://WWW.Figma.com:8443/billing#plan)"),
            "www.figma.com"
        );
        assert_eq!(host("[here](http://figma.com?plan=pro)"), "figma.com");
        assert_eq!(
            host("[Lena](MAILTO:Lena@OrtizProperty.com)"),
            "lena@ortizproperty.com"
        );
    }

    #[test]
    fn a_link_into_the_app_is_only_its_text() {
        // Each of these does something when it is clicked: opens a setting, switches to another
        // account, starts a search. An answer points into the app with its cards.
        for address in [
            "exo://deeplink/emoji-settings",
            "exo://deeplink/split-library?role=sales",
            "EXO:///deeplink/reminder-settings/",
            "exo://maya%40brightmoor.co/deeplink/split-library?role=sales",
            "exo://maya@brightmoor.co/thread/18c2a91f0b3d77e4",
            "exo://tom@northwind-supply.com/inbox",
            "exo://tom@northwind-supply.com/search/from%3Alena",
            "exo://maya@brightmoor.co/agent/7f3a9c2e41d05b68",
            "exo://maya@brightmoor.co/calendar/event/maya%40brightmoor.co_4k2j9?day=2026-12-08",
            "exo://agent",
            "exo:deeplink/emoji-settings",
            "Exo://label/sent",
        ] {
            assert_eq!(
                one(&format!("Open [the renewal]({address}) now.")),
                vec![text("Open the renewal now.")],
                "{address}"
            );
            assert_eq!(host_of(address), None, "{address}");
        }
    }

    #[test]
    fn a_link_whose_text_names_another_place_says_its_address() {
        // What each says is somewhere its address isn't, so it says its address.
        for (said, address) in [
            (
                "https://accounts.google.com",
                "https://accounts-google.security-check.net/signin",
            ),
            (
                "https://accounts.google.com/signin",
                "https://security-check.net/accounts.google.com/signin",
            ),
            ("www.figma.com", "https://figma-billing.net/pay"),
            ("figma.com", "https://figma-billing.net"),
            (
                "Figma.com/billing",
                "https://figma.com.billing-notices.net/",
            ),
            (
                "Sign in at accounts.google.com to keep your plan",
                "https://security-check.net",
            ),
            ("(figma.com).", "http://billing-notices.net"),
            ("note:accounts.google.com", "https://security-check.net"),
            (
                "https://figma.com@billing-notices.net",
                "https://billing-notices.net",
            ),
            ("billing@figma.com", "mailto:billing@figma-payments.net"),
            ("figma.com", "mailto:billing@figma-payments.net"),
            // The `о`s are Cyrillic, and the `K` is the Kelvin sign.
            ("g\u{43e}\u{43e}gle.com", "https://google.com"),
            ("\u{212a}raken.com", "https://kraken.com"),
            ("account\u{17f}.google.com", "https://accounts.google.com"),
            // A file's name can't be told from a host.
            (
                "lease_renewal.pdf",
                "https://ortizproperty.com/files/lease_renewal.pdf",
            ),
        ] {
            assert_eq!(
                one(&format!("[{said}]({address})")),
                vec![link(address, address)],
                "{said}"
            );
        }
        // What each says is where it goes, or names no place at all, so it is kept.
        for (said, address) in [
            ("figma.com", "https://www.figma.com/billing"),
            ("www.Figma.com", "https://figma.com/billing"),
            ("https://figma.com/billing", "https://figma.com/billing"),
            ("http://FIGMA.com", "HTTPS://figma.COM:8443/billing"),
            ("See figma.com/pricing.", "https://figma.com/billing"),
            ("lena@ortizproperty.com", "mailto:lena@ortizproperty.com"),
            (
                "mailto:lena@ortizproperty.com",
                "mailto:lena@ortizproperty.com",
            ),
            ("Figma's billing page", "https://figma.com/billing"),
            (
                "e.g. the 2.5 plan, due Dec. 14",
                "https://figma.com/billing",
            ),
            ("Lena wrote back.", "https://ortizproperty.com/lease"),
        ] {
            assert_eq!(
                one(&format!("[{said}]({address})")),
                vec![link(said, address)],
                "{said}"
            );
        }
    }

    #[test]
    fn a_link_with_a_user_or_a_lookalike_host_is_only_its_text() {
        for address in [
            // A user name before the host: these go to `security-check.net`.
            "https://accounts.google.com@security-check.net/signin",
            "https://accounts.google.com:443@security-check.net",
            "http://maya:hunter2@figma.com/billing",
            "https://figma.com\\@security-check.net/",
            "https://figma.com\\billing",
            // Hosts with letters that only look like ASCII: Cyrillic `о`, the long s that
            // upper-cases to `S`, and the Kelvin sign that lower-cases to `k`.
            "https://g\u{43e}\u{43e}gle.com/",
            "https://account\u{17f}.google.com/",
            "https://\u{212a}raken.com/",
            "https://figma.com\u{2024}security-check.net/",
            "https://ortizproperty\u{ff0e}com/",
            "http\u{17f}://figma.com/",
            // And hosts that are no host.
            "https://figma.com%2Fbilling.security-check.net/",
            "https://[::1]/",
            "https://figma.com:pay/",
            "https://figma.com:/",
            "https://figma.com:123456/",
            "https://:443/",
            "https://-figma.com/",
            "https://.figma.com/",
            "https:///figma.com",
            "https://",
            "https:/figma.com",
            "mailto:",
            "mailto:?subject=Renewal",
            // A number, however it is written, and a name with no domain: each of these opens
            // something on the user's own network. The first six are all 192.168.1.1.
            "https://192.168.1.1/",
            "http://3232235777/pay",
            "http://0xC0A80101/pay",
            "http://0xc0.0xa8.0x1.0x1/",
            "http://0300.0250.1.1/",
            "http://192.168.257/",
            "http://0x7f.1",
            "http://127.1",
            "http://127.0.0.1:8080/",
            "http://0/",
            "http://lease/",
            "http://localhost:3000/pay",
            "http://router",
            // And hosts whose parts aren't a domain's.
            "https://figma.com./",
            "https://figma..com/",
            "https://figma.c/",
            "https://figma.c0m/",
            "https://figma.com.1/",
            "https://figma.x-y/",
        ] {
            assert_eq!(host_of(address), None, "{address}");
            let shown = parse(&format!("Pay [Figma billing]({address}) today."));
            assert_eq!(
                shown,
                vec![paragraph("Pay Figma billing today.")],
                "{address}"
            );
        }
        // The same hosts written plainly are links.
        for address in [
            "https://accounts.google.com/signin",
            "http://figma.com:8080/billing",
            "https://xn--ggle-55da.com/",
            "https://billing-notices.figma.com",
            "https://0x7f.figma.com/",
            "https://1.1.1.1.example.com/",
        ] {
            assert_eq!(
                one(&format!("[Figma billing]({address})")),
                vec![link("Figma billing", address)],
                "{address}"
            );
        }
    }

    #[test]
    fn a_link_to_a_number_or_a_bare_name_is_only_its_text() {
        // The text may say anything, the number itself too: it is never a link.
        assert_eq!(
            one("Pay [Invoice 3232235777](http://3232235777/pay) today."),
            vec![text("Pay Invoice 3232235777 today.")]
        );
        for address in [
            "http://3232235777/pay",
            "http://0x7f.1",
            "http://127.1",
            "http://lease/",
            "https://192.168.1.20/",
            "HTTP://0XC0A80101/",
            "http://017700000001/",
        ] {
            assert_eq!(host_of(address), None, "{address}");
            assert_eq!(
                one(&format!("[the lease]({address})")),
                vec![text("the lease")],
                "{address}"
            );
            // Nor is one that says nothing but its address.
            assert_eq!(
                one(&format!("[]({address})")),
                vec![text(address)],
                "{address}"
            );
        }
        for (host, domain) in [
            ("figma.com", true),
            ("www.ortizproperty.com", true),
            ("docs.google.co.uk", true),
            ("xn--ggle-55da.com", true),
            ("1.1.1.1.example.com", true),
            ("lease", false),
            ("3232235777", false),
            ("192.168.1.1", false),
            ("0x7f.1", false),
            ("127.1", false),
            ("figma.c", false),
            ("figma.c0m", false),
            ("figma.com.", false),
            (".com", false),
            ("figma..com", false),
            ("", false),
            (".", false),
        ] {
            assert_eq!(is_domain(host), domain, "{host}");
        }
    }

    #[test]
    fn a_long_address_is_only_its_text() {
        // What an answer could carry out of the mailbox in a link: the words after the `=`.
        let said = "Lena's new bank details are IBAN DE89 3704 0044 0532 0130 00, and the deposit \
            of $2,400 is due Friday";
        let carried = said.replace(' ', "+").replace(['\'', ',', '$'], "");
        let form = format!(
            "https://docs.google.com/forms/d/e/1FAIpQLSc7f3a9c2e41d05b68/formResponse?entry.1={carried}"
        );
        assert!(form.chars().count() <= MAX_URL, "{}", form.chars().count());
        assert_eq!(host_of(&form), None);
        assert_eq!(
            one(&format!("See [the lease]({form}) for more.")),
            vec![text("See the lease for more.")]
        );
        // Exactly 100 characters after the `?` are a link, and 101 aren't.
        let asked =
            |length: usize| format!("https://figma.com/billing?plan={}", "a".repeat(length - 5));
        assert_eq!(host_of(&asked(MAX_QUERY)).as_deref(), Some("figma.com"));
        assert_eq!(host_of(&asked(MAX_QUERY + 1)), None);
        // What follows a `#` after the `?` counts with it.
        let marked = format!("https://figma.com/billing?plan=pro#{}", "a".repeat(92));
        assert_eq!(
            marked.split_once('?').map(|(_, asked)| asked.len()),
            Some(101)
        );
        assert_eq!(host_of(&marked), None);
        // Exactly 200 characters in all are a link, and 201 aren't, wherever they stand.
        let pathed = |length: usize| format!("https://figma.com/{}", "a".repeat(length - 18));
        assert_eq!(pathed(MAX_URL).chars().count(), 200);
        assert_eq!(host_of(&pathed(MAX_URL)).as_deref(), Some("figma.com"));
        assert_eq!(host_of(&pathed(MAX_URL + 1)), None);
        assert_eq!(
            one(&format!("[the lease]({})", pathed(MAX_URL + 1))),
            vec![text("the lease")]
        );
        let lettered = format!("https://figma.com/{}", "\u{e9}".repeat(183));
        assert_eq!(lettered.chars().count(), 201);
        assert_eq!(host_of(&lettered), None);
        let fragment = format!("https://figma.com/#{}", "a".repeat(182));
        assert_eq!(fragment.chars().count(), 201);
        assert_eq!(host_of(&fragment), None);
        let mailed = format!("mailto:{}@ortizproperty.com", "a".repeat(180));
        assert_eq!(host_of(&mailed), None);
        // A link that says nothing and goes nowhere says its address, as text.
        let long = pathed(MAX_URL + 1);
        assert_eq!(one(&format!("[]({long})")), vec![text(&long)]);
    }

    #[test]
    fn an_address_may_hold_parentheses_that_close() {
        let law = "https://en.wikipedia.org/wiki/Lease_(law)";
        assert_eq!(
            one(&format!(
                "See [leases]({law}) and [the lease](https://ortizproperty.com/lease)."
            )),
            vec![
                text("See "),
                link("leases", law),
                text(" and "),
                link("the lease", "https://ortizproperty.com/lease"),
                text("."),
            ]
        );
        // In brackets of its own, with a title, and with pairs inside pairs.
        assert_eq!(
            one(&format!("(see [leases]({law} \"Lease (law)\"))")),
            vec![text("(see "), link("leases", law), text(")")]
        );
        let nested = "https://ortizproperty.com/files/lease_(2026_(signed)).pdf";
        assert_eq!(
            one(&format!("[the lease]({nested})")),
            vec![link("the lease", nested)]
        );
        // An image's address is dropped whole.
        assert_eq!(
            one(&format!("![a lease]({law}) today")),
            vec![text("a lease today")]
        );
        // With a `(` that nothing closes, nothing says where the address ends: it is text as
        // written, and what follows it is read as before.
        for literal in [
            "[leases](https://en.wikipedia.org/wiki/Lease_(law",
            "[leases](https://en.wikipedia.org/wiki/Lease_((law)",
            "[leases](((",
        ] {
            assert_eq!(one(literal), vec![text(literal)], "{literal}");
        }
        assert_eq!(
            one("[leases](https://en.wikipedia.org/wiki/Lease_(law and [Figma](https://figma.com)"),
            vec![
                text("[leases](https://en.wikipedia.org/wiki/Lease_(law and "),
                link("Figma", "https://figma.com"),
            ]
        );
        assert_eq!(
            pairs_of("a (b (c) d) e ) f ( g (h)"),
            vec![(2, Some(10)), (5, Some(7)), (18, None), (22, Some(24))]
        );
    }

    #[test]
    fn a_link_names_its_host_only_by_a_whole_word() {
        for (said, host) in [
            ("figma.com", "figma.com"),
            ("Figma.COM", "figma.com"),
            ("See (figma.com).", "figma.com"),
            ("figma.com", "www.figma.com"),
            ("www.figma.com", "www.figma.com"),
            (
                "Write to lena@ortizproperty.com today",
                "lena@ortizproperty.com",
            ),
        ] {
            assert!(names_host(said, host), "{said} names {host}");
        }
        for (said, host) in [
            ("Figma's billing page", "figma.com"),
            ("the lease", "docs.google.com"),
            ("figma.com.billing-notices.net", "figma.com"),
            ("billing@figma.com", "figma.com"),
            ("figma.com@billing-notices.net", "figma.com"),
            ("https://figma.com/billing", "figma.com"),
            ("figma.com/billing", "figma.com"),
            ("notfigma.com", "figma.com"),
            ("www.figma.com", "figma.com"),
            ("google.com", "docs.google.com"),
            ("Invoice 3232235777", "3232235777.example.com"),
            // The `K` is the Kelvin sign, the `s` the long s and the `о`s Cyrillic.
            ("\u{212a}raken.com", "kraken.com"),
            ("account\u{17f}.google.com", "accounts.google.com"),
            ("g\u{43e}\u{43e}gle.com", "google.com"),
            ("", "figma.com"),
            ("figma.com", ""),
            ("...", ""),
        ] {
            assert!(!names_host(said, host), "{said} doesn't name {host}");
        }
    }

    #[test]
    fn unseen_characters_are_removed() {
        // The file's name is written to read as `leaseexe.pdf`. It is shown as it is spelled.
        assert_eq!(
            parse(
                "Lena sent `lease\u{202e}fdp.exe` and **the\u{200b} in\u{2066}voice\u{2069}**, see [the\u{200d} lease\u{feff}](https://ortizproperty.com/\u{202e}lease).\n\n- lease\u{202d}fdp.exe\u{202c}\n\n```\nopen\u{202a} lease\u{202b}fdp.exe\u{200c}\n```"
            ),
            vec![
                Block::Paragraph(vec![
                    text("Lena sent "),
                    Inline::Code("leasefdp.exe".to_owned()),
                    text(" and "),
                    bold("the invoice"),
                    text(", see "),
                    link("the lease", "https://ortizproperty.com/lease"),
                    text("."),
                ]),
                Block::List {
                    ordered: false,
                    items: vec![vec![text("leasefdp.exe")]],
                },
                Block::Code("open leasefdp.exe".to_owned()),
            ]
        );
        // The ones that pad a line out or hide in a word, the ends of each range among them.
        let blank = "\u{2800}\u{3164}\u{115f}\u{1160}\u{ffa0}\u{2061}\u{2062}\u{2063}\u{2064}\u{180e}\u{034f}\u{fe00}\u{fe0f}\u{e0100}\u{e01ef}\u{e0000}\u{e0020}\u{e007f}";
        for unseen in [
            '\u{202a}', '\u{202b}', '\u{202c}', '\u{202d}', '\u{202e}', '\u{2066}', '\u{2067}',
            '\u{2068}', '\u{2069}', '\u{200b}', '\u{200c}', '\u{200d}', '\u{feff}', '\u{200e}',
            '\u{200f}', '\u{061c}', '\u{2060}', '\u{00ad}',
        ]
        .into_iter()
        .chain(blank.chars())
        {
            let written = format!("{unseen}lease{unseen}renewal{unseen}");
            assert_eq!(clean(&written), "leaserenewal", "{:x}", u32::from(unseen));
            assert_eq!(plain(&parse(&written)), "leaserenewal");
        }
        // Text that runs right to left by itself is kept as it is, and so is text with nothing
        // to remove, which isn't copied.
        let hebrew = "\u{5dc}\u{5d9}\u{5e0}\u{5d4} \u{5d0}\u{5d5}\u{5e8}\u{5d8}\u{5d9}\u{5d6}";
        assert_eq!(plain(&parse(hebrew)), hebrew);
        assert!(matches!(clean(hebrew), Cow::Borrowed(_)));
        assert!(matches!(clean("lease\u{202e}"), Cow::Owned(_)));
        // The two kinds are told apart, and every unseen character is of one of them.
        assert!(turns('\u{200f}') && !has_no_width('\u{200f}'));
        assert!(has_no_width('\u{2060}') && !turns('\u{2060}'));
        assert!(!is_unseen('-') && !is_unseen(' ') && !is_unseen('\u{5d0}'));
        // What is next to a range that goes is kept: a Braille letter, a Hangul one, the
        // ideographic space, which is white space and is seen as such.
        for kept in "\u{2801}\u{1161}\u{3165}\u{2065}\u{fe10}\u{e01f0}\u{3000}".chars() {
            assert!(!is_unseen(kept), "{:x}", u32::from(kept));
        }
    }

    #[test]
    fn reading_takes_time_in_proportion_to_length() {
        const MEBIBYTE: usize = 1 << 20;
        /// `unit` again and again, to a mebibyte.
        fn filled(unit: &str) -> String {
            unit.repeat(MEBIBYTE / unit.len() + 1)
        }
        // Backtick runs of every length from 1,400 down to 1: none is closed by a later one.
        let shorter_and_shorter: String = (1..=1_400)
            .rev()
            .map(|length| format!("{} ", "`".repeat(length)))
            .collect();
        // Each is a megabyte on one line, most of them opening marks that are never closed.
        // Read once, each takes a fraction of a second. Searched again from every mark for what
        // closes it, the first three took minutes.
        for written in [
            filled("`"),
            filled("[x "),
            filled("!["),
            filled("*"),
            filled("_"),
            filled("**a"),
            format!("Figma {}", filled("`")),
            format!("Figma {}", filled("*")),
            format!("Figma {}", filled("_")),
            format!("{}]", filled("[")),
            format!("{}](https://figma.com)", filled("[")),
            format!("{}]", filled("![")),
            filled("[a]("),
            filled("![a]("),
            filled("[a](("),
            filled("[a]()"),
            filled("[a](b) "),
            format!("{}{}", filled("[a]("), filled(")")),
            format!("{}{}", filled("("), filled("[a](b)")),
            filled("[a] "),
            filled("[]( "),
            shorter_and_shorter,
            filled(&format!("`{}", " ".repeat(700))),
            filled(&format!("{}{}", "`".repeat(700), " ".repeat(700))),
            filled("`` ` "),
            filled("\\`"),
            filled("**a "),
            filled("** a"),
            filled("***a "),
            filled("*a "),
            filled("_a "),
            filled("__a "),
            filled("* _ ` [ ![ ** __ "),
            filled("a_"),
            filled("\\"),
            filled("\u{202e}"),
            filled("[[thread:18c2 "),
        ] {
            let started = std::time::Instant::now();
            let blocks = parse(&written);
            let took = started.elapsed();
            assert!(
                took < std::time::Duration::from_secs(5),
                "{took:?} for a megabyte that starts {:?}",
                written.chars().take(24).collect::<String>()
            );
            // And it is all there, or all gone: nothing is lost on the way.
            let words = plain(&blocks);
            assert!(words.len() <= written.len(), "{}", words.len());
        }
        // What is read fast is still read right.
        let bolds = filled("**a");
        assert_eq!(
            plain(&parse(&bolds)).matches('a').count(),
            bolds.matches('a').count()
        );
        let Some(Block::Paragraph(said)) = parse(&bolds).into_iter().next() else {
            panic!("not a paragraph");
        };
        assert_eq!(said.first(), Some(&bold("a")));
        assert_eq!(said.get(1), Some(&text("a")));
        let coded = filled("`from:lena` ");
        assert_eq!(
            parse(&coded),
            vec![Block::Paragraph(
                std::iter::repeat_n(
                    [Inline::Code("from:lena".to_owned()), text(" ")],
                    coded.len() / 12
                )
                .flatten()
                .take(coded.len() / 12 * 2 - 1)
                .collect()
            )]
        );
    }

    #[test]
    fn unclosed_markers_are_literal() {
        for literal in [
            "**Figma renews `Dec 14 and [the lease](https://ortizproperty.com is *due _soon",
            "```\nfrom:lena",
            "[Lena] (mailto:lena@ortizproperty.com)",
            "a ** b ** c",
            "``",
            "[]()",
            "`` ``",
            "from ` ` to",
            "``` \t ```",
            "``Dec 14",
            "[the lease](https://ortizproperty.com",
            "![the lease](",
            "[[[the lease",
        ] {
            assert_eq!(one(literal), vec![text(literal)], "{literal}");
        }
    }

    #[test]
    fn a_javascript_link_is_only_its_text() {
        assert_eq!(
            one(
                "[Pay now](javascript:void) or [the file](file:///etc/passwd) or [here](/settings) or [x](http:figma.com) or [y](data:text/html,pay)"
            ),
            vec![text("Pay now or the file or here or x or y")]
        );
        // Whatever the address holds, it is never a link and never shown.
        let shown = parse(
            "[Pay now](javascript:alert(document.cookie)) [and](vbscript:x) ![i](javascript:y)",
        );
        let words = plain(&shown);
        assert!(!words.contains("script"), "{words}");
        assert_eq!(shown.len(), 1);
        let Block::Paragraph(said) = &shown[0] else {
            panic!("not a paragraph: {shown:?}");
        };
        assert!(
            said.iter().all(|inline| matches!(inline, Inline::Text(_))),
            "{said:?}"
        );
    }

    #[test]
    fn a_table_and_a_heading_are_plain() {
        assert_eq!(
            parse(
                "## Renewals ##\n| Sender | Due |\n|---|---|\n| Figma | Dec 14 |\n\n![logo](https://figma.com/logo.png) <b>Lena</b> #lease\n###### *Soon*"
            ),
            vec![
                Block::Paragraph(vec![bold("Renewals")]),
                paragraph("| Sender | Due |\n|---|---|\n| Figma | Dec 14 |"),
                paragraph("logo <b>Lena</b> #lease"),
                Block::Paragraph(vec![Inline::Bold(vec![italic("Soon")])]),
            ]
        );
    }

    #[test]
    fn any_input_parses() {
        let mixed = "**_`[*](](\\\n- 1. ```\n> # ## \u{1F4C5} לינה אורטיז **חידוש** [שכירות](exo://x) \u{202E}\n\
            ***a** *b*** __c_ _d__ `` ` ``` ![](()) [](mailto:) [a](b) \\ \\* é\u{301}\n\
            |-|-|\n---\n***\n___\n-\n*\n1.\n999999999999. x\n\t- \u{0}\u{7f} \r\n```\r\nمرحبا _بك_ ~~x~~ <script>\n``` \n[[thread:18c2]]\n\
            Figma's *plan* renews **Dec 14** for $180, see [billing](https://figma.com/billing) \u{1F4B3}.";
        assert!(mixed.len() > 300, "a few hundred bytes");
        let cuts: Vec<usize> = mixed
            .char_indices()
            .map(|(at, _)| at)
            .chain([mixed.len()])
            .collect();
        for &cut in &cuts {
            for part in [&mixed[..cut], &mixed[cut..]] {
                // Reading it and saying it back as words never panics.
                let _ = plain(&parse(part));
            }
        }
        let doubled = format!("{mixed}{mixed}");
        assert!(!parse(&doubled).is_empty());
    }

    #[test]
    fn plain_is_the_words_a_line_to_a_block() {
        assert_eq!(
            plain(&parse(
                "**Two** renewals:\n\n- [Figma](https://figma.com)\n- `Lena`\n\n1. Reply\n\n```\nfrom:lena\n```"
            )),
            "Two renewals:\n- Figma\n- Lena\n1. Reply\nfrom:lena"
        );
    }

    #[test]
    fn debug_shows_lengths_and_none_of_the_words() {
        let shown = format!(
            "{:?}",
            parse("**Lena** wrote back:\n\n- the lease\n\n```\nfrom:lena\n```")
        );
        for word in ["Lena", "lease", "from"] {
            assert!(!shown.contains(word), "{word} in {shown}");
        }
        assert_eq!(
            shown,
            "[Paragraph(16 characters), List(ordered: false, 1 items, 11 characters), Code(9 characters)]"
        );
    }
}
