//! The small part of Markdown an answer is shown with.
//!
//! [`parse`] reads an answer's text (what [`cite::split`](super::cite::split) left between the
//! citations) into [`Block`]s of [`Inline`]s: paragraphs, one level of lists, fenced code, bold,
//! italics, inline code and links to `http`, `https`, `mailto` and `exo` addresses. A heading is
//! a bold paragraph. Everything else (tables, images, HTML, a link anywhere else) is shown as
//! its plain text, and a marker that is never closed is shown as written.
//!
//! Nothing here interprets what it reads beyond those marks, and no input makes it panic: the
//! text is the model's, written after reading the user's mail.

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
        /// What the link says.
        text: String,
        /// Where it goes: an `http`, `https`, `mailto` or `exo` address.
        url: String,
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
    let mut out = Vec::new();
    let mut plain = String::new();
    let mut rest = text;
    // The character before `rest`, which says whether a `_` is inside a word.
    let mut before = None;
    while let Some(next) = rest.chars().next() {
        let Some((inline, taken)) = marked(rest, before) else {
            plain.push(next);
            before = Some(next);
            rest = &rest[next.len_utf8()..];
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
        before = rest[..taken].chars().next_back();
        rest = &rest[taken..];
    }
    if !plain.is_empty() {
        out.push(Inline::Text(plain));
    }
    out
}

/// What `rest` starts with, if it starts with something marked, and how many bytes of `rest` it
/// takes. `before` is the character before `rest`.
fn marked(rest: &str, before: Option<char>) -> Option<(Inline, usize)> {
    match rest.chars().next()? {
        // An escaped mark is the mark, as text.
        '\\' => {
            let escaped = rest[1..]
                .chars()
                .next()
                .filter(char::is_ascii_punctuation)?;
            Some((Inline::Text(escaped.to_string()), 1 + escaped.len_utf8()))
        }
        '`' => code(rest),
        '*' => starred(rest),
        '_' => underlined(rest, before),
        '[' => {
            let (text, url, taken) = bracketed(rest)?;
            let inline = if may_open(url) {
                Inline::Link {
                    text,
                    url: url.to_owned(),
                }
            } else {
                Inline::Text(text)
            };
            Some((inline, taken))
        }
        // An image is what it is called.
        '!' => {
            let (text, _, taken) = bracketed(&rest[1..])?;
            Some((Inline::Text(text), 1 + taken))
        }
        _ => None,
    }
}

/// Inline code at the start of `rest`: a run of backticks, the code, and the same run again.
fn code(rest: &str) -> Option<(Inline, usize)> {
    let body = rest.trim_start_matches('`');
    let ticks = rest.len() - body.len();
    let end = body.find(&rest[..ticks])?;
    let inside = &body[..end];
    if inside.trim().is_empty() {
        return None;
    }
    // Between longer runs the code is padded, so that it may start or end with a backtick.
    let inside = if ticks > 1 { inside.trim() } else { inside };
    Some((Inline::Code(inside.to_owned()), ticks + end + ticks))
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

/// `[text](address)` at the start of `rest`: what it says without its marks (its address, if it
/// says nothing), its address without a title, and how many bytes of `rest` it takes.
fn bracketed(rest: &str) -> Option<(String, &str, usize)> {
    let body = rest.strip_prefix('[')?;
    let label_end = body.find(']')?;
    let target = body[label_end + 1..].strip_prefix('(')?;
    let target_end = target.find(')')?;
    let url = target[..target_end].split_whitespace().next().unwrap_or("");
    let said = text_of(&inlines(&body[..label_end]));
    let text = if said.trim().is_empty() {
        url.to_owned()
    } else {
        said
    };
    if text.is_empty() {
        return None;
    }
    // The two brackets, the label, the two parentheses and what is between them.
    Some((text, url, label_end + target_end + 4))
}

/// Whether a link to `url` may be opened: an `http`, `https` or `exo` address with a host, or a
/// `mailto` one. Anything else (`javascript:`, `file:`, a path) is shown as the link's text.
fn may_open(url: &str) -> bool {
    let Some((scheme, rest)) = url.split_once(':') else {
        return false;
    };
    if url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return false;
    }
    match scheme.to_ascii_lowercase().as_str() {
        "http" | "https" | "exo" => rest.len() > 2 && rest.starts_with("//"),
        "mailto" => !rest.is_empty(),
        _ => false,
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

    fn link(said: &str, url: &str) -> Inline {
        Inline::Link {
            text: said.to_owned(),
            url: url.to_owned(),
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
    }

    #[test]
    fn links_keep_their_text_and_address() {
        assert_eq!(
            one(
                "See [the lease](https://ortizproperty.com/lease?id=7), mail [Lena](mailto:lena@ortizproperty.com) or open [the thread](exo://maya@brightmoor.co/thread/18c2a91f0b3d77e4)."
            ),
            vec![
                text("See "),
                link("the lease", "https://ortizproperty.com/lease?id=7"),
                text(", mail "),
                link("Lena", "mailto:lena@ortizproperty.com"),
                text(" or open "),
                link(
                    "the thread",
                    "exo://maya@brightmoor.co/thread/18c2a91f0b3d77e4"
                ),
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
