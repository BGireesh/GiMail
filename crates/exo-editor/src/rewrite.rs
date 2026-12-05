//! A selection's markup made ready for an AI to rewrite, and the AI's answer made ready to put
//! back.
//!
//! [`prepare`] takes what [`Editor::selection_markup`](crate::Editor) writes and reduces it to
//! plain HTML: `p`, `li`, `br`, `b`, `i`, `u`, `s`, `a href`, `ul`, `ol`, `blockquote` and
//! `span style="color:…"`. Each line goes out as `<p id="b-n">` or `<li id="b-n">`, and its own
//! element, its containers and the attributes of its inline elements stay behind in the
//! [`Prepared`]. Whatever isn't text to rewrite (an image, a table, a rule, the signature, the
//! quoted earlier mail) is cut out and stands in the text as `<img alt="KEEP-n">`. Empty lines
//! aren't sent either; each stays with the line or kept item after it.
//!
//! The signature and the quoted mail are known by what mail clients mark them with (Exo's and
//! Gmail's classes, Apple Mail's and Thunderbird's `<blockquote type="cite">`, Outlook's `id`s,
//! Yahoo's and Proton's classes, the signature marks `exo_mail` knows), and by three things no
//! mark says: what follows Outlook's reply header, what follows a forward's
//! `---------- Forwarded message ----------` line, and the `On … wrote:` line right before a
//! quote.
//!
//! [`restore`] reads the answer and builds markup from it with nothing of the answer's own but
//! its text, its line breaks and which of the known formatting each piece of text is in. Every
//! element and attribute written comes from the [`Prepared`], so an answer can't add an image, a
//! link target, a colour or anything else the selection didn't have, and every kept item comes
//! back once, at the end if the answer left it out.
//!
//! Nothing here logs, and [`Prepared`]'s `Debug` prints counts only.

use std::{
    borrow::Cow,
    collections::{HashMap, HashSet},
};

use exo_mail::dom::Style;

use crate::{
    html,
    model::{self, Block, Container, ContainerId, Content, Element, Piece, Run},
};

/// What a kept item's placeholder is called in the HTML sent, before its number.
const KEEP: &str = "KEEP-";
/// What a line's `id` is in the HTML sent, before its number.
const BLOCK: &str = "b-";
/// The inline style of a chip in [`preview`].
const CHIP_STYLE: &str = "color:#8a8a8a";
/// The class of the wrapper `…` reveals the signature in. What mail clients mark a signature
/// with is [`exo_mail::is_signature_marker`]'s to know.
const SIGNATURE_CLASS: &str = "sh-signature";
/// Classes on the quoted earlier mail: the wrapper `…` reveals it in, Gmail's own, Thunderbird's
/// `On … wrote:` line and its forwarded mail, Yahoo's and Proton's.
const QUOTE_CLASSES: &[&str] = &[
    "sh-quoted-content",
    "gmail_quote",
    "moz-cite-prefix",
    "moz-forward-container",
    "yahoo_quoted",
    "protonmail_quote",
];
/// The `id`s Outlook gives the place a reply's quoted mail starts and the header over it. The
/// mail itself follows them with no mark of its own.
const OUTLOOK_IDS: &[&str] = &["appendonsend", "divRplyFwdMsg"];
/// The line over a forwarded mail's header, as Exo writes it and as Gmail does.
const FORWARDED: &[&str] = &[
    "---------- Forwarded message ----------",
    "---------- Forwarded message ---------",
];
/// What the line a reply puts over its quote ends with (`On <date>, <name> wrote:`).
const ATTRIBUTION_END: &str = "wrote:";
/// What such a line starts with when empty lines are between it and the quote. Without it, a
/// line of the draft's own that ends in `wrote:` above the gap before a quote would be kept.
const ATTRIBUTION_START: &str = "On ";
/// The longest line, in characters, taken for such a line.
const ATTRIBUTION_MAX: usize = 200;
/// The elements an answer may be written in, and those a reader drops with their contents. A
/// `<` before anything else is text ([`escape_stray`]).
const ANSWER_TAGS: &[&str] = &[
    "a",
    "abbr",
    "address",
    "article",
    "aside",
    "b",
    "big",
    "blockquote",
    "body",
    "br",
    "caption",
    "center",
    "cite",
    "code",
    "col",
    "colgroup",
    "dd",
    "del",
    "div",
    "dl",
    "dt",
    "em",
    "embed",
    "font",
    "footer",
    "form",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "head",
    "header",
    "hr",
    "html",
    "i",
    "iframe",
    "img",
    "ins",
    "kbd",
    "li",
    "link",
    "main",
    "mark",
    "math",
    "meta",
    "nav",
    "noscript",
    "object",
    "ol",
    "p",
    "pre",
    "q",
    "s",
    "samp",
    "script",
    "section",
    "small",
    "span",
    "strike",
    "strong",
    "style",
    "sub",
    "sup",
    "svg",
    "table",
    "tbody",
    "td",
    "template",
    "tfoot",
    "th",
    "thead",
    "title",
    "tr",
    "tt",
    "u",
    "ul",
    "var",
    "wbr",
];

/// A selection ready to send: the reduced HTML, and everything needed to turn an answer back
/// into the editor's markup.
#[derive(Clone)]
pub struct Prepared {
    /// What is sent.
    html: String,
    /// The markup this was made from.
    markup: String,
    /// Each line sent, by the number in its `id`.
    blocks: Vec<Shell>,
    /// Each thing cut out, by the number in its placeholder.
    kept: Vec<Kept>,
    /// Every link target in the text sent.
    links: HashSet<String>,
    /// Each reduced inline element some text sent is in, and the first element it was reduced
    /// from. An element whose own colour that text isn't in (one inside it sets another) isn't
    /// here, so that the colour can't be written around an answer's text.
    marks: HashMap<Element, Element>,
    /// The same for the elements only a break or blank space is in, and for those left out of
    /// `marks`. An answer's breaks and blank space are written in these.
    blanks: HashMap<Element, Element>,
    /// Each colour some text sent is in, and the reduced element first sent with it.
    colours: HashMap<[u8; 4], Element>,
    /// Each reduced colour element some text sent is in. One that only a break or blank space
    /// is in isn't here, as it colours nothing that shows.
    inked: HashSet<Element>,
    /// Blank space taken off the start of the first line.
    lead: Vec<Run>,
    /// Blank space taken off the end of the last line.
    trail: Vec<Run>,
    /// Empty lines after the last line sent.
    tail: Vec<Block>,
    /// Whether any text is sent.
    text: bool,
}

impl Prepared {
    /// The HTML to send.
    pub fn html(&self) -> &str {
        &self.html
    }

    /// Whether there is no text to rewrite (the selection was only images, tables, the
    /// signature or quoted mail), so nothing should be sent.
    pub fn is_empty(&self) -> bool {
        !self.text
    }

    /// How many things were cut out and are kept as they are.
    pub fn kept(&self) -> usize {
        self.kept.len()
    }

    /// The number in a line's `id`, when it's one that was sent.
    fn block_number(&self, id: Option<&str>) -> Option<usize> {
        id?.trim()
            .strip_prefix(BLOCK)?
            .parse::<usize>()
            .ok()
            .filter(|number| *number < self.blocks.len())
    }

    /// The line an answer's block stands for: the one its own `id` names, or the one named by
    /// the element right around it (an item that came back with a list nested inside it), for
    /// the first block in that element.
    fn number_of(&self, block: &Block, claimed: &mut HashSet<ContainerId>) -> Option<usize> {
        if let Some(number) = self.block_number(block.element.attr("id")) {
            return Some(number);
        }
        let container = block.path.last()?;
        let number = self.block_number(container.element.attr("id"))?;
        claimed.insert(container.id).then_some(number)
    }

    /// The reduced inline element an answer's `mark` is taken for, or `None` when the answer
    /// may not use it. Any of the plain ones is itself, and so is a link to a target that was
    /// sent. A colour is the element that was sent with that colour, however the answer spells
    /// it, so an answer can't colour text in a colour the selection's text didn't have (white,
    /// or none at all, to hide it).
    fn allowed(&self, mark: &Element) -> Option<Element> {
        match mark.tag.as_str() {
            "a" => mark
                .attr("href")
                .is_some_and(|href| self.links.contains(href))
                .then(|| mark.clone()),
            "span" if self.inked.contains(mark) => Some(mark.clone()),
            "span" => self.colours.get(&colour_of(mark)?).cloned(),
            _ => Some(mark.clone()),
        }
    }

    /// The inline elements a piece of the answer inside `marks` is written in, for line `shell`.
    /// They're the ones the line's own text in the same formatting had; failing that, each
    /// element as it was first seen in the selection.
    ///
    /// `shown` is whether the piece is text that shows. Such text is only written in elements
    /// that text of the selection was in: one that only a break or blank space was in could
    /// bring a colour no text had (`<b style="color:#ffffff"> </b>` is sent as `<b> </b>`), so
    /// an answer's element like it is written bare.
    fn marks_for(&self, shell: Option<usize>, marks: &[Element], shown: bool) -> Vec<Element> {
        let reduced: Vec<Element> = marks
            .iter()
            .filter_map(reduced)
            .filter_map(|mark| self.allowed(&mark))
            .collect();
        let noted = shell.and_then(|number| self.blocks[number].stacks.get(&reduced, shown));
        if let Some(original) = noted {
            return original.to_vec();
        }
        reduced
            .into_iter()
            .map(|mark| {
                let blank = if shown { None } else { self.blanks.get(&mark) };
                let known = blank.or_else(|| self.marks.get(&mark)).cloned();
                known.unwrap_or(mark)
            })
            .collect()
    }
}

impl std::fmt::Debug for Prepared {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Prepared")
            .field("blocks", &self.blocks.len())
            .field("kept", &self.kept.len())
            .field("links", &self.links.len())
            .field("chars", &self.html.chars().count())
            .finish()
    }
}

/// A line that was sent: everything about it but its text.
#[derive(Clone)]
struct Shell {
    /// The containers around it.
    path: Vec<Container>,
    /// Its own element (no tag for text right inside a container).
    element: Element,
    /// Whether its markup ends in a `<br>`.
    trailing_break: bool,
    /// The empty lines before it, which aren't sent.
    blanks: Vec<Block>,
    /// The formatting its text was in.
    stacks: Stacks,
}

/// The formatting of one line's text: each stack of inline elements as sent, and as it was.
#[derive(Clone, Default)]
struct Stacks(Vec<Stack>);

/// One stack of inline elements in a line.
#[derive(Clone)]
struct Stack {
    /// The elements as sent.
    reduced: Vec<Element>,
    /// The elements as the editor had them.
    original: Vec<Element>,
    /// How many positions of the line are in it.
    len: usize,
    /// Whether any of them is text that shows, and not a break or blank space.
    shows: bool,
}

impl Stacks {
    /// Notes `len` positions in `original`, sent as `reduced`. `shows` is whether they are text
    /// that shows.
    fn note(&mut self, reduced: &[Element], original: &[Element], len: usize, shows: bool) {
        match self
            .0
            .iter_mut()
            .find(|stack| stack.reduced == reduced && stack.original == original)
        {
            Some(stack) => {
                stack.len += len;
                stack.shows |= shows;
            }
            None => self.0.push(Stack {
                reduced: reduced.to_vec(),
                original: original.to_vec(),
                len,
                shows,
            }),
        }
    }

    /// What `reduced` was in the editor. When several stacks were sent alike, it's the one most
    /// of the line was in. For text that shows (`shown`), only a stack that text was in counts.
    fn get(&self, reduced: &[Element], shown: bool) -> Option<&[Element]> {
        let mut best: Option<&Stack> = None;
        for stack in self.0.iter().filter(|stack| stack.shows || !shown) {
            if stack.reduced == reduced && best.is_none_or(|best| stack.len > best.len) {
                best = Some(stack);
            }
        }
        best.map(|stack| stack.original.as_slice())
    }
}

/// What a kept item is, which is also what its chip in [`preview`] says.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// An inline image.
    Image,
    /// A table, kept as raw markup.
    Table,
    /// A horizontal rule.
    Line,
    /// The signature block.
    Signature,
    /// The quoted earlier mail.
    QuotedMail,
}

impl Kind {
    /// The word on its chip.
    fn name(self) -> &'static str {
        match self {
            Self::Image => "image",
            Self::Table => "table",
            Self::Line => "line",
            Self::Signature => "signature",
            Self::QuotedMail => "quoted mail",
        }
    }
}

/// Something cut out of the selection, kept exactly as it was.
#[derive(Clone)]
struct Kept {
    /// What it is.
    kind: Kind,
    /// Its content.
    what: What,
}

/// A kept item's content.
#[derive(Clone)]
enum What {
    /// An image in a line, with the inline elements around it.
    Inline(Run),
    /// Whole blocks, with any empty lines right before them (and after, at the selection's end).
    Blocks(Vec<Block>),
}

/// Makes `markup` (a selection as the editor writes it) ready to send.
pub fn prepare(markup: &str) -> Prepared {
    let mut blocks = html::parse(markup).blocks;
    let kinds = kinds(&blocks);
    let is_text = |index: &usize| kinds[*index].is_none() && !blocks[*index].runs().is_empty();
    let first_text = (0..blocks.len()).find(&is_text);
    let last_text = (0..blocks.len()).rev().find(&is_text);
    let lead = first_text
        .map(|index| take_space(&mut blocks[index], true))
        .unwrap_or_default();
    let trail = last_text
        .map(|index| take_space(&mut blocks[index], false))
        .unwrap_or_default();

    let mut sent: Vec<Block> = Vec::new();
    let mut shells: Vec<Shell> = Vec::new();
    let mut kept: Vec<Kept> = Vec::new();
    let mut links = HashSet::new();
    let mut marks: HashMap<Element, Element> = HashMap::new();
    let mut colours: HashMap<[u8; 4], Element> = HashMap::new();
    let mut blanks: HashMap<Element, Element> = HashMap::new();
    let mut inked: HashSet<Element> = HashSet::new();
    let mut text = false;
    // Empty lines waiting for the line or kept item after them.
    let mut pending: Vec<Block> = Vec::new();
    // The kept blocks no line has followed yet.
    let mut last_kept: Option<usize> = None;
    for (block, kind) in blocks.into_iter().zip(kinds) {
        match kind {
            Some(kind) => {
                // A signature or quote is many blocks, kept as one item.
                if pending.is_empty()
                    && matches!(kind, Kind::Signature | Kind::QuotedMail)
                    && let Some(index) = last_kept
                    && kept[index].kind == kind
                    && let What::Blocks(list) = &mut kept[index].what
                {
                    list.push(block);
                    continue;
                }
                let mut list = std::mem::take(&mut pending);
                list.push(block);
                last_kept = Some(kept.len());
                sent.push(Block {
                    path: Vec::new(),
                    element: Element::new(""),
                    content: Content::Inline(vec![placeholder(kept.len())]),
                    trailing_break: false,
                });
                kept.push(Kept {
                    kind,
                    what: What::Blocks(list),
                });
            }
            None if block.runs().is_empty() => pending.push(block),
            None => {
                let mut runs = Vec::with_capacity(block.runs().len());
                let mut stacks = Stacks::default();
                for run in block.runs() {
                    if matches!(run.piece, Piece::Image(_)) {
                        runs.push(placeholder(kept.len()));
                        kept.push(Kept {
                            kind: Kind::Image,
                            what: What::Inline(run.clone()),
                        });
                        continue;
                    }
                    // Only text that shows has a colour an answer may use.
                    let shows = matches!(&run.piece, Piece::Text(words) if has_ink(words));
                    // The colour the run is in is the innermost one an element around it sets.
                    let innermost = run.marks.iter().rposition(sets_colour);
                    let mut short = Vec::with_capacity(run.marks.len());
                    for (depth, mark) in run.marks.iter().enumerate() {
                        let Some(reduced) = reduced(mark) else {
                            continue;
                        };
                        // An element's own colour that one inside it sets again colours nothing.
                        let overridden = innermost.is_some_and(|innermost| depth < innermost)
                            && sets_colour(mark);
                        if overridden && reduced.is("span") {
                            // It is sent as nothing but that colour, so it isn't sent. The line
                            // still comes back in it (`stacks`).
                            continue;
                        }
                        if let Some(href) = reduced.attr("href") {
                            links.insert(href.to_owned());
                        }
                        let known = if shows && !overridden {
                            &mut marks
                        } else {
                            &mut blanks
                        };
                        known.entry(reduced.clone()).or_insert_with(|| mark.clone());
                        if shows && reduced.is("span") {
                            inked.insert(reduced.clone());
                            if let Some(colour) = colour_of(&reduced) {
                                colours.entry(colour).or_insert_with(|| reduced.clone());
                            }
                        }
                        short.push(reduced);
                    }
                    stacks.note(&short, &run.marks, run.piece.len(), shows);
                    if let Piece::Text(words) = &run.piece {
                        text |= words.chars().any(|ch| !ch.is_whitespace());
                    }
                    runs.push(Run {
                        piece: run.piece.clone(),
                        marks: short,
                    });
                }
                model::normalize(&mut runs);
                let id = format!("{BLOCK}{}", shells.len());
                let tag = if block.is_list_item() { "li" } else { "p" };
                // A line that ends in a break needs a second one to show it, as in the editor.
                let trailing_break = runs.last().is_some_and(|run| run.piece == Piece::Break);
                sent.push(Block {
                    path: sent_path(&block.path),
                    element: Element::with(tag, &[("id", id.as_str())]),
                    content: Content::Inline(runs),
                    trailing_break,
                });
                shells.push(Shell {
                    path: block.path,
                    element: block.element,
                    trailing_break: block.trailing_break,
                    blanks: std::mem::take(&mut pending),
                    stacks,
                });
                last_kept = None;
            }
        }
    }
    // Empty lines at the very end stay with the kept blocks before them, or wait in `tail`.
    let tail = match last_kept.map(|index| &mut kept[index].what) {
        Some(What::Blocks(list)) => {
            list.append(&mut pending);
            Vec::new()
        }
        _ => pending,
    };
    let mut out = String::new();
    html::write_blocks(&sent, &mut out);
    Prepared {
        html: out,
        markup: markup.to_owned(),
        blocks: shells,
        kept,
        links,
        marks,
        blanks,
        colours,
        inked,
        lead,
        trail,
        tail,
        text,
    }
}

/// The markup to put in place of the selection, from the AI's `answer` to `prepared`'s HTML.
/// `None` when the answer has no text. An answer that is what was sent gives the selection's
/// markup back exactly.
pub fn restore(answer: &str, prepared: &Prepared) -> Option<String> {
    if !prepared.is_empty() && unfenced(answer).trim() == prepared.html {
        return Some(prepared.markup.clone());
    }
    rebuild(answer, prepared, false)
}

/// [`restore`], for showing the rewrite before it's accepted: each kept item is a grey word
/// saying what it is (`image`, `table`, `line`, `signature`, `quoted mail`) instead of itself.
/// An inline image's word is in its line (`<span style="color:#8a8a8a">image</span>`), and any
/// other is a line of its own (`<div><span style="color:#8a8a8a">signature</span></div>`).
pub fn preview(answer: &str, prepared: &Prepared) -> Option<String> {
    rebuild(answer, prepared, true)
}

/// Builds the markup an answer stands for, with `chips` in place of the kept items or the items
/// themselves.
fn rebuild(answer: &str, prepared: &Prepared, chips: bool) -> Option<String> {
    let mut builder = Builder {
        prepared,
        chips,
        out: Vec::new(),
        used: vec![false; prepared.kept.len()],
        seen: vec![false; prepared.blocks.len()],
        claimed: HashSet::new(),
        current: None,
        first: None,
        last: None,
        text: false,
    };
    for block in answer_blocks(unfenced(answer).trim()) {
        builder.block(&block);
    }
    builder.finish()
}

/// What is being built from an answer.
struct Builder<'a> {
    /// What the answer answers.
    prepared: &'a Prepared,
    /// Whether kept items are written as chips.
    chips: bool,
    /// The blocks built so far.
    out: Vec<Block>,
    /// Which kept items are already in `out`.
    used: Vec<bool>,
    /// Which lines' empty lines are already in `out`.
    seen: Vec<bool>,
    /// The answer's elements whose `id` a block has already taken.
    claimed: HashSet<ContainerId>,
    /// The line the last block with an `id` stood for.
    current: Option<usize>,
    /// The first block in `out` made from the answer.
    first: Option<usize>,
    /// The last block in `out` made from the answer.
    last: Option<usize>,
    /// Whether the answer has had any text.
    text: bool,
}

impl Builder<'_> {
    /// Adds one block of the answer.
    fn block(&mut self, block: &Block) {
        let prepared = self.prepared;
        // A table or a rule of the answer's own is left out, like an image of its own.
        let Content::Inline(runs) = &block.content else {
            return;
        };
        let known = prepared.number_of(block, &mut self.claimed);
        if known.is_some() {
            self.current = known;
        }
        // A block with no `id` that was sent (a paragraph the AI split) is like the one before.
        let shell = self
            .current
            .or_else(|| (!prepared.blocks.is_empty()).then_some(0));
        if let Some(number) = known
            && !std::mem::replace(&mut self.seen[number], true)
        {
            self.out
                .extend(prepared.blocks[number].blanks.iter().cloned());
        }
        if runs.is_empty() {
            // An empty line the answer wrote (`<p><br></p>`, or a blank line of plain text).
            if block.trailing_break {
                let path =
                    shell.map_or_else(Vec::new, |number| prepared.blocks[number].path.clone());
                self.out.push(Block::empty(path));
            }
            return;
        }
        let mut line: Vec<Run> = Vec::with_capacity(runs.len());
        for run in runs {
            match &run.piece {
                Piece::Text(words) => {
                    let shown = has_ink(words);
                    self.text |= shown;
                    line.push(Run::text(
                        words.clone(),
                        prepared.marks_for(shell, &run.marks, shown),
                    ));
                }
                Piece::Break => line.push(Run {
                    piece: Piece::Break,
                    marks: prepared.marks_for(shell, &run.marks, false),
                }),
                Piece::Image(image) => {
                    // Any image but a placeholder not yet used is left out.
                    let Some(index) = self.take(image) else {
                        continue;
                    };
                    let kept = &prepared.kept[index];
                    match &kept.what {
                        What::Inline(_) if self.chips => line.push(chip(kept.kind)),
                        What::Inline(image) => line.push(image.clone()),
                        What::Blocks(blocks) => {
                            self.flush(std::mem::take(&mut line), shell);
                            self.keep(kept.kind, blocks);
                        }
                    }
                }
            }
        }
        self.flush(line, shell);
    }

    /// The kept item `image` is the placeholder of, marked as used. `None` for any other image
    /// and for a placeholder used before.
    fn take(&mut self, image: &Element) -> Option<usize> {
        let index = image
            .attr("alt")?
            .trim()
            .strip_prefix(KEEP)?
            .parse::<usize>()
            .ok()?;
        let used = self.used.get_mut(index)?;
        (!std::mem::replace(used, true)).then_some(index)
    }

    /// Adds kept blocks, or their chip.
    fn keep(&mut self, kind: Kind, blocks: &[Block]) {
        if self.chips {
            self.out.push(Block::div(Vec::new(), vec![chip(kind)]));
        } else {
            self.out.extend(blocks.iter().cloned());
        }
    }

    /// Adds `runs` as a line like `shell`, if anything is left of them.
    fn flush(&mut self, mut runs: Vec<Run>, shell: Option<usize>) {
        collapse_spaces(&mut runs);
        trim_spaces(&mut runs);
        model::normalize(&mut runs);
        if runs.is_empty() {
            return;
        }
        let mut block = match shell.map(|number| &self.prepared.blocks[number]) {
            Some(shell) => Block {
                path: shell.path.clone(),
                element: shell.element.clone(),
                content: Content::Inline(runs),
                trailing_break: shell.trailing_break,
            },
            None => Block::div(Vec::new(), runs),
        };
        block.fix_placeholder();
        self.first.get_or_insert(self.out.len());
        self.last = Some(self.out.len());
        self.out.push(block);
    }

    /// The markup, once the kept items the answer left out and the blank space taken off the
    /// selection's ends are back. `None` if the answer had no text.
    fn finish(mut self) -> Option<String> {
        if !self.text {
            return None;
        }
        let prepared = self.prepared;
        for (index, kept) in prepared.kept.iter().enumerate() {
            if self.used[index] {
                continue;
            }
            match &kept.what {
                What::Inline(image) => {
                    let run = if self.chips {
                        chip(kept.kind)
                    } else {
                        image.clone()
                    };
                    match self.last {
                        Some(last) => self.out[last].runs_mut().push(run),
                        None => {
                            self.first.get_or_insert(self.out.len());
                            self.last = Some(self.out.len());
                            self.out.push(Block::div(Vec::new(), vec![run]));
                        }
                    }
                }
                What::Blocks(blocks) => self.keep(kept.kind, blocks),
            }
        }
        if let Some(first) = self.first {
            let runs = self.out[first].runs_mut();
            runs.splice(0..0, prepared.lead.iter().cloned());
            model::normalize(runs);
        }
        if let Some(last) = self.last {
            let runs = self.out[last].runs_mut();
            runs.extend(prepared.trail.iter().cloned());
            model::normalize(runs);
        }
        self.out.extend(prepared.tail.iter().cloned());
        separate_loose(&mut self.out);
        let mut out = String::new();
        html::write_blocks(&self.out, &mut out);
        Some(out)
    }
}

/// What each of `blocks` is kept as, or `None` for text to rewrite. A block is kept for what it
/// is or is in ([`kind_of`]), and three more things are quoted mail though nothing marks them:
///
/// - Everything after Outlook's `appendonsend` or `divRplyFwdMsg` element in the element that
///   one is in. Outlook marks where the quoted mail starts and not the mail.
/// - A block whose first line is a forward's `---------- Forwarded message ----------` (or
///   Gmail's, one dash shorter), and everything after it in the element it is in (or, when
///   that element holds the line alone, in the first one around it that holds more). The header
///   Exo writes over a forward has no class, and neither has the forward in a draft that came
///   back from Gmail. Such a line inside mail that is kept anyway (a reply to a forward) starts
///   nothing, and what follows the element the line is in is text again.
/// - The line right before quoted mail when it is one line of at most [`ATTRIBUTION_MAX`]
///   characters that ends with `wrote:`. It is the quote's `On <date>, <name> wrote:`, which
///   some clients leave outside the quote. With empty lines between the two it must also start
///   with `On `, or the draft's own last line above a revealed quote could pass for it.
fn kinds(blocks: &[Block]) -> Vec<Option<Kind>> {
    let mut kinds: Vec<Option<Kind>> = blocks.iter().map(kind_of).collect();
    let mut index = 0;
    while index < blocks.len() {
        let Some(depth) = outlook_depth(&blocks[index]) else {
            index += 1;
            continue;
        };
        let parents = &blocks[index].path[..depth];
        let inside = blocks[index..]
            .iter()
            .take_while(|block| is_inside(block, parents));
        // The block itself is inside its own parents, so this moves on.
        let end = index + inside.count();
        kinds[index..end].fill(Some(Kind::QuotedMail));
        index = end;
    }
    let mut index = 0;
    while index < blocks.len() {
        // A forward's line inside mail that is kept already starts nothing more.
        if kinds[index].is_some() || !starts_forward(&blocks[index]) {
            index += 1;
            continue;
        }
        // An element around the line alone isn't the forward. What that element is in is.
        let mut parents = blocks[index].path.as_slice();
        while !parents.is_empty() && is_alone(blocks, index, parents) {
            parents = &parents[..parents.len() - 1];
        }
        let inside = blocks[index..]
            .iter()
            .take_while(|block| is_inside(block, parents));
        let end = index + inside.count();
        kinds[index..end].fill(Some(Kind::QuotedMail));
        index = end;
    }
    for index in 1..blocks.len() {
        if kinds[index] != Some(Kind::QuotedMail) {
            continue;
        }
        // The line before the quote, past any empty lines between the two.
        let mut after = index;
        while after > 0 && kinds[after - 1].is_none() && blocks[after - 1].is_empty() {
            after -= 1;
        }
        if after == 0 || kinds[after - 1].is_some() {
            continue;
        }
        let line = &blocks[after - 1];
        // Across empty lines only a line that reads `On … wrote:` is the quote's.
        let named = after == index || line.text().trim_start().starts_with(ATTRIBUTION_START);
        if named && is_attribution(line) {
            kinds[after - 1..index].fill(Some(Kind::QuotedMail));
        }
    }
    kinds
}

/// For each of `blocks`, whether it is the signature or quoted mail, which [`prepare`] keeps
/// whole and [`restore`] puts back as it was.
pub(crate) fn outside_text(blocks: &[Block]) -> Vec<bool> {
    kinds(blocks)
        .into_iter()
        .map(|kind| matches!(kind, Some(Kind::Signature | Kind::QuotedMail)))
        .collect()
}

/// Whether `element` is one the signature or quoted mail is known by.
pub(crate) fn is_marked(element: &Element) -> bool {
    marked(element).is_some()
}

/// What kind of kept item `block` is by itself, or `None` when it's text to rewrite. The
/// signature and quoted mail are known by an element ([`marked`]), the block's own or any around
/// it. The outermost one decides.
fn kind_of(block: &Block) -> Option<Kind> {
    block
        .path
        .iter()
        .map(|container| &container.element)
        .chain(std::iter::once(&block.element))
        .find_map(marked)
        .or(match &block.content {
            Content::Raw { .. } => Some(Kind::Table),
            Content::Rule => Some(Kind::Line),
            Content::Inline(_) => None,
        })
}

/// Whether `element` is the signature block or the quoted mail. The signature has
/// `data-signature-draft-id`, the class `…` reveals it in, or an `id`, `class` or `name` a mail
/// client marks one with ([`exo_mail::is_signature_marker`]). Quoted mail has one of
/// [`QUOTE_CLASSES`] or [`OUTLOOK_IDS`], or is a `<blockquote type="cite">` (Apple Mail,
/// Thunderbird, Proton).
fn marked(element: &Element) -> Option<Kind> {
    let id = element.attr("id").unwrap_or_default();
    let class = element.attr("class").unwrap_or_default();
    let name = element.attr("name").unwrap_or_default();
    if element.attr("data-signature-draft-id").is_some()
        || has_class(class, &[SIGNATURE_CLASS])
        || exo_mail::is_signature_marker(id, class, name)
    {
        return Some(Kind::Signature);
    }
    let cited = element.is("blockquote")
        && element
            .attr("type")
            .is_some_and(|kind| kind.eq_ignore_ascii_case("cite"));
    let quoted = cited || has_class(class, QUOTE_CLASSES) || starts_outlook_quote(element);
    quoted.then_some(Kind::QuotedMail)
}

/// Whether `class` (a `class` attribute) has one of the classes `known`.
fn has_class(class: &str, known: &[&str]) -> bool {
    class
        .split_ascii_whitespace()
        .any(|class| known.contains(&class))
}

/// How deep in `block` the element is that Outlook starts a reply's quoted mail with: an index
/// into its path, or the path's length for the block's own element. `None` when it has none.
fn outlook_depth(block: &Block) -> Option<usize> {
    block
        .path
        .iter()
        .position(|container| starts_outlook_quote(&container.element))
        .or_else(|| starts_outlook_quote(&block.element).then_some(block.path.len()))
}

/// Whether `element` is one Outlook starts a reply's quoted mail with.
fn starts_outlook_quote(element: &Element) -> bool {
    OUTLOOK_IDS.contains(&element.attr("id").unwrap_or_default())
}

/// Whether `block` is inside the element whose path is `parents`, at any depth.
fn is_inside(block: &Block, parents: &[Container]) -> bool {
    block.path.len() >= parents.len()
        && block
            .path
            .iter()
            .zip(parents)
            .all(|(container, parent)| container.id == parent.id)
}

/// Whether block `index` is the only one of `blocks` inside the element whose path is `parents`.
fn is_alone(blocks: &[Block], index: usize, parents: &[Container]) -> bool {
    let before = blocks[..index].last();
    let after = blocks.get(index + 1);
    !before.is_some_and(|block| is_inside(block, parents))
        && !after.is_some_and(|block| is_inside(block, parents))
}

/// Whether `block`'s first line is the one over a forwarded mail's header.
fn starts_forward(block: &Block) -> bool {
    let text = block.text();
    let first = text.trim_start().lines().next().unwrap_or_default();
    FORWARDED.contains(&first.trim_end())
}

/// Whether `block` is the line a reply puts over its quote: one line, not long, that ends with
/// `wrote:`.
fn is_attribution(block: &Block) -> bool {
    let text = block.text();
    let line = text.trim();
    let short = !line.contains('\n') && line.chars().count() <= ATTRIBUTION_MAX;
    short && line.ends_with(ATTRIBUTION_END)
}

/// The colour a reduced inline element sets, as [`exo_mail::css_color`] reads it. `None` for an
/// element that sets none, and for a value that isn't a colour.
fn colour_of(mark: &Element) -> Option<[u8; 4]> {
    mark.attr("style")?
        .strip_prefix("color:")
        .and_then(exo_mail::css_color)
}

/// Whether `words` has anything that shows, and isn't all blank space.
fn has_ink(words: &str) -> bool {
    words.chars().any(|ch| !ch.is_whitespace())
}

/// The colour `mark` itself sets, in its `style` or, for a `font`, its `color`. `None` when it
/// sets none.
fn own_colour(mark: &Element) -> Option<String> {
    let style = Style::parse(mark.attr("style").unwrap_or_default());
    let colour = match style.get("color") {
        "" if mark.is("font") => mark.attr("color").unwrap_or_default(),
        colour => colour,
    };
    (!colour.is_empty()).then(|| colour.to_owned())
}

/// Whether `mark` itself sets a colour.
fn sets_colour(mark: &Element) -> bool {
    own_colour(mark).is_some()
}

/// The inline element `mark` is sent as: `b`, `i`, `u` and `s` bare, a link with only its
/// `href`, and anything else that sets a colour as a `span` with only the colour. `None` for
/// what isn't sent (the text inside still is).
fn reduced(mark: &Element) -> Option<Element> {
    match mark.tag.as_str() {
        "b" | "i" | "u" | "s" => Some(Element::new(&mark.tag)),
        "a" => mark
            .attr("href")
            .map(|href| Element::with("a", &[("href", href)])),
        _ => {
            let style = format!("color:{}", own_colour(mark)?);
            Some(Element::with("span", &[("style", style.as_str())]))
        }
    }
}

/// The containers a line is sent in: its lists and quotes, bare.
fn sent_path(path: &[Container]) -> Vec<Container> {
    path.iter()
        .filter(|container| matches!(container.element.tag.as_str(), "ul" | "ol" | "blockquote"))
        .map(|container| Container {
            id: container.id,
            element: Element::new(&container.element.tag),
        })
        .collect()
}

/// Kept item `index`'s placeholder, `<img alt="KEEP-n">`.
fn placeholder(index: usize) -> Run {
    let name = format!("{KEEP}{index}");
    Run {
        piece: Piece::Image(Element::with("img", &[("alt", name.as_str())])),
        marks: Vec::new(),
    }
}

/// The grey word [`preview`] shows for a kept item.
fn chip(kind: Kind) -> Run {
    Run::text(
        kind.name(),
        vec![Element::with("span", &[("style", CHIP_STYLE)])],
    )
}

/// Takes the blank space off the start (or the end) of `block` and returns it, in the inline
/// elements it was in. A block that is nothing but blank space keeps it.
fn take_space(block: &mut Block, at_start: bool) -> Vec<Run> {
    let mut runs = block.runs().to_vec();
    let taken = if at_start {
        leading_space(&mut runs)
    } else {
        trailing_space(&mut runs)
    };
    if taken.is_empty() || runs.is_empty() {
        return Vec::new();
    }
    *block.runs_mut() = runs;
    taken
}

/// Removes and returns the white space `runs` start with.
fn leading_space(runs: &mut Vec<Run>) -> Vec<Run> {
    let mut taken = Vec::new();
    while let Some(Run {
        piece: Piece::Text(text),
        marks,
    }) = runs.first_mut()
    {
        let cut = text.len() - text.trim_start().len();
        if cut == 0 {
            break;
        }
        taken.push(Run::text(&text[..cut], marks.clone()));
        if cut < text.len() {
            text.replace_range(..cut, "");
            break;
        }
        runs.remove(0);
    }
    taken
}

/// Removes and returns the white space `runs` end with.
fn trailing_space(runs: &mut Vec<Run>) -> Vec<Run> {
    let mut taken = Vec::new();
    while let Some(Run {
        piece: Piece::Text(text),
        marks,
    }) = runs.last_mut()
    {
        let kept = text.trim_end().len();
        if kept == text.len() {
            break;
        }
        taken.insert(0, Run::text(&text[kept..], marks.clone()));
        if kept > 0 {
            text.truncate(kept);
            break;
        }
        runs.pop();
    }
    taken
}

/// Makes one space of each run of plain spaces in text that runs on, as HTML shows them. Reading
/// the answer already did this; leaving an image out can put two spaces side by side again.
fn collapse_spaces(runs: &mut [Run]) {
    let mut after_space = false;
    for run in runs {
        match &mut run.piece {
            Piece::Text(text) => {
                let mut out = String::with_capacity(text.len());
                for ch in text.chars() {
                    if ch == ' ' && after_space {
                        continue;
                    }
                    after_space = ch == ' ';
                    out.push(ch);
                }
                *text = out;
            }
            Piece::Break | Piece::Image(_) => after_space = false,
        }
    }
}

/// Takes plain spaces off the two ends of a line, where HTML doesn't show them.
fn trim_spaces(runs: &mut [Run]) {
    if let Some(Run {
        piece: Piece::Text(text),
        ..
    }) = runs.first_mut()
    {
        let cut = text.len() - text.trim_start_matches(' ').len();
        text.replace_range(..cut, "");
    }
    if let Some(Run {
        piece: Piece::Text(text),
        ..
    }) = runs.last_mut()
    {
        let kept = text.trim_end_matches(' ').len();
        text.truncate(kept);
    }
}

/// Gives a line of bare text a `div` when it follows another in the same place, so the two
/// don't run together into one line.
fn separate_loose(blocks: &mut [Block]) {
    let loose = |block: &Block| block.element.tag.is_empty() && block.is_inline();
    for index in 1..blocks.len() {
        let (before, after) = blocks.split_at_mut(index);
        let (previous, block) = (&before[index - 1], &mut after[0]);
        if loose(previous)
            && loose(block)
            && !previous.trailing_break
            && previous.path == block.path
        {
            block.element = Element::new("div");
        }
    }
}

/// The part of an answer to read: what is inside its first Markdown code fence, or all of it
/// when it has none.
fn unfenced(answer: &str) -> &str {
    const FENCE: &str = "```";
    let Some(open) = answer.find(FENCE) else {
        return answer;
    };
    let after = &answer[open + FENCE.len()..];
    /// `text` up to the fence that closes it, or all of it when the fence is left open.
    fn until_close(text: &str) -> &str {
        text.find(FENCE).map_or(text, |close| &text[..close])
    }
    let Some((first_line, rest)) = after.split_once('\n') else {
        return until_close(after);
    };
    // A fence opened and closed on one line has no language name after the opening.
    if first_line.contains(FENCE) {
        return until_close(first_line);
    }
    until_close(rest)
}

/// The answer's blocks. A `<` that doesn't start a tag is text ([`escape_stray`]). An answer
/// without a single tag is plain text: each line is a paragraph, and an empty line is an empty
/// paragraph.
fn answer_blocks(answer: &str) -> Vec<Block> {
    let answer = escape_stray(answer);
    if has_tags(&answer) {
        return html::parse(&answer).blocks;
    }
    answer
        .lines()
        .map(|line| {
            // A line with nothing to show reads as no block at all, or as the reader's own
            // empty line. Either way it is the empty paragraph the answer wrote.
            html::parse(line)
                .blocks
                .into_iter()
                .next()
                .unwrap_or_else(|| Block::empty(Vec::new()))
        })
        .collect()
}

/// Whether `text` has an HTML tag in it.
fn has_tags(text: &str) -> bool {
    text.match_indices('<')
        .any(|(index, _)| opens_tag(&text[index..]))
}

/// `answer` with each `<` that doesn't start a tag written `&lt;`, so that text such as `x<y`
/// stays text. An HTML reader would take `<y` for an element and lose what follows it.
fn escape_stray(answer: &str) -> Cow<'_, str> {
    if !answer.contains('<') {
        return Cow::Borrowed(answer);
    }
    let mut out = String::with_capacity(answer.len());
    for (index, ch) in answer.char_indices() {
        if ch == '<' && !opens_tag(&answer[index..]) {
            out.push_str("&lt;");
        } else {
            out.push(ch);
        }
    }
    Cow::Owned(out)
}

/// Whether `rest`, which starts with `<`, starts with a tag: a comment or doctype, or one of
/// [`ANSWER_TAGS`], opening or closing, that ends in a `>` before the next `<`.
fn opens_tag(rest: &str) -> bool {
    let inner = &rest['<'.len_utf8()..];
    let Some(close) = inner.find('>') else {
        return false;
    };
    let inner = &inner[..close];
    if inner.contains('<') {
        return false;
    }
    if inner.starts_with('!') {
        return true;
    }
    let name = inner.strip_prefix('/').unwrap_or(inner);
    let name = name
        .split(|ch: char| ch == '/' || ch.is_ascii_whitespace())
        .next()
        .unwrap_or_default();
    ANSWER_TAGS
        .iter()
        .any(|known| known.eq_ignore_ascii_case(name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::blocks::QUOTE_STYLE;

    /// An inline image as the editor writes one.
    const IMAGE: &str = r#"<img src="cid:chart@x" src-cid="chart@x" class="Exo-inline-image">"#;
    /// A table as the editor keeps one.
    const TABLE: &str = "<table><tbody><tr><td>Q1</td><td>42</td></tr></tbody></table>";

    /// A sentence with an image in the middle, selected inside one line.
    fn sentence_with_image() -> String {
        format!("Here is the chart {IMAGE} for you")
    }

    /// The body of a reply after `…` revealed the signature and the quoted mail and ⌘A selected
    /// all of it, as the editor writes it.
    fn whole_draft() -> String {
        let raw = concat!(
            r#"<div class=""><div class=""><div class="">"#,
            r#"<div class="">Hi Tom,<br></div>"#,
            r#"<div class=""><br></div>"#,
            r#"<div class="">Thanks for the heads up, i will look at it tomorow.<br></div>"#,
            r#"</div><br>"#,
            r#"<div class="sh-signature"><div class="gmail_signature" data-signature-draft-id="draft00aaaaaaaaaaaaaa">"#,
            r#"<div class=""><div class="">Maya Lindqvist<br></div><div class="">Brightmoor<br></div></div><br>"#,
            r#"</div></div></div><br>"#,
            r#"<div class="sh-quoted-content"><div class=""><div class="gmail_quote">"#,
            r#"On Tue, Nov 17, 2026 at 8:31 AM, Tom Becker <span dir="ltr" class="">&lt;<a href="mailto:tom@example.com" target="_blank" class="">tom@example.com</a>&gt;</span> wrote:<br>"#,
            r#"<blockquote class="gmail_quote" style="margin:0 0 0 .8ex;border-left:1px #ccc solid;padding-left:1ex">"#,
            r#"<div class="gmail_extra"><div class="gmail_quote"><div class="">Heads up, the invoice is late.<br></div></div></div>"#,
            r#"</blockquote></div></div></div></div><div><br></div>"#,
        );
        html::write(&html::parse(raw))
    }

    /// The reply each draft begun elsewhere starts with below: the only text of it to rewrite.
    const REPLY: &str = "Thanks for the heads up, i will look at it tomorow.";

    /// `raw` as the editor holds a draft once loaded: sanitized, read, and written again.
    fn loaded(raw: &str) -> String {
        html::write(&html::parse(&exo_mail::sanitize_fragment(raw)))
    }

    /// Asserts that of `markup`, a draft that starts with [`REPLY`], only the reply is sent. Its
    /// signature and quoted mail are `items` kept items, none of `kept` (words of theirs, which
    /// the draft must have) is in what is sent, and an answer that changes nothing gives the
    /// draft back.
    fn assert_only_the_reply_is_sent(markup: &str, items: usize, kept: &[&str]) {
        let prepared = prepare(markup);
        let placeholders: String = (0..items)
            .map(|index| format!(r#"<img alt="KEEP-{index}">"#))
            .collect();
        assert_eq!(
            prepared.html(),
            format!(r#"<p id="b-0">{REPLY}</p>{placeholders}"#)
        );
        assert_eq!(prepared.kept(), items);
        for word in kept {
            assert!(markup.contains(word), "the draft has {word}");
            assert!(!prepared.html().contains(word), "{word} is sent");
        }
        assert_round_trip(markup);
    }

    /// Asserts that an answer equal to what was sent gives `markup` back, both by the shortcut
    /// and by building it again from the answer.
    fn assert_round_trip(markup: &str) {
        let prepared = prepare(markup);
        assert!(!prepared.is_empty());
        assert_eq!(restore(prepared.html(), &prepared).as_deref(), Some(markup));
        assert_eq!(
            rebuild(prepared.html(), &prepared, false).as_deref(),
            Some(markup)
        );
    }

    #[test]
    fn lines_go_out_as_numbered_paragraphs_without_their_own_attributes() {
        let prepared = prepare(
            r#"<div dir="ltr" class="note">Hello tom,<br></div><div>i has a question.</div>"#,
        );
        assert_eq!(
            prepared.html(),
            r#"<p id="b-0">Hello tom,</p><p id="b-1">i has a question.</p>"#
        );
        assert!(!prepared.is_empty());
        assert_eq!(prepared.kept(), 0);
    }

    #[test]
    fn bold_and_colour_go_out_bare_and_come_back_with_their_attributes() {
        let markup = r##"<div class="">Hello <b class="">bold</b> and <span style="color:#c00" class="">red</span> end<br></div><div class="">bye<br></div>"##;
        let prepared = prepare(markup);
        assert_eq!(
            prepared.html(),
            r##"<p id="b-0">Hello <b>bold</b> and <span style="color:#c00">red</span> end</p><p id="b-1">bye</p>"##
        );
        assert_eq!(
            rebuild(prepared.html(), &prepared, false).as_deref(),
            Some(markup)
        );
        let answer = r##"<p id="b-0">Hello, <b>bold</b> and <span style="color: #c00;">red</span> end.</p><p id="b-1">Bye</p>"##;
        assert_eq!(
            restore(answer, &prepared).as_deref(),
            Some(
                r##"<div class="">Hello, <b class="">bold</b> and <span style="color:#c00" class="">red</span> end.<br></div><div class="">Bye<br></div>"##
            )
        );
    }

    #[test]
    fn an_image_mid_sentence_comes_back_in_place() {
        let prepared = prepare(&sentence_with_image());
        assert_eq!(
            prepared.html(),
            r#"<p id="b-0">Here is the chart <img alt="KEEP-0"> for you</p>"#
        );
        assert_eq!(prepared.kept(), 1);
        let answer = r#"<p id="b-0">This is the chart <img alt="KEEP-0"> for you.</p>"#;
        assert_eq!(
            restore(answer, &prepared),
            Some(format!("This is the chart {IMAGE} for you."))
        );
    }

    #[test]
    fn an_image_the_answer_dropped_is_added_at_the_end() {
        let prepared = prepare(&sentence_with_image());
        let answer = r#"<p id="b-0">This is the chart for you.</p>"#;
        assert_eq!(
            restore(answer, &prepared),
            Some(format!("This is the chart for you.{IMAGE}"))
        );
    }

    #[test]
    fn a_placeholder_used_twice_is_restored_once() {
        let prepared = prepare(&sentence_with_image());
        let answer =
            r#"<p id="b-0">Chart <img alt="KEEP-0"> and again <img alt="KEEP-0"> done</p>"#;
        assert_eq!(
            restore(answer, &prepared),
            Some(format!("Chart {IMAGE} and again done"))
        );
    }

    #[test]
    fn a_new_image_and_a_new_link_target_are_removed() {
        let markup = r#"<div>See <a href="https://example.com/plan" target="_blank">the plan</a> today</div>"#;
        let prepared = prepare(markup);
        assert_eq!(
            prepared.html(),
            r#"<p id="b-0">See <a href="https://example.com/plan">the plan</a> today</p>"#
        );
        let answer = concat!(
            r#"<p id="b-0">See <a href="https://example.com/plan">the plan</a> or "#,
            r#"<a href="https://evil.example/x">this one</a> today "#,
            r#"<img src="https://evil.example/p.png"><img alt="KEEP-7"></p>"#,
        );
        let restored = restore(answer, &prepared).expect("the answer has text");
        assert_eq!(
            restored,
            r#"<div>See <a href="https://example.com/plan" target="_blank">the plan</a> or this one today</div>"#
        );
        assert!(!restored.contains("evil.example"));
        assert!(!restored.contains("<img"));
    }

    #[test]
    fn a_table_or_script_of_the_answers_own_is_left_out() {
        let prepared = prepare("<div>i has a question</div>");
        let answer = concat!(
            r#"<p id="b-0" onclick="x()" style="position:fixed">I have a question.</p>"#,
            r#"<table><tbody><tr><td><a href="https://evil.example/x">cell</a></td></tr></tbody></table>"#,
            "<script>alert(1)</script><hr>",
        );
        assert_eq!(
            restore(answer, &prepared).as_deref(),
            Some("<div>I have a question.</div>")
        );
    }

    #[test]
    fn a_kept_table_survives() {
        let markup = format!("<div>Numbers below:<br></div>{TABLE}<div>Let me know.</div>");
        let prepared = prepare(&markup);
        assert_eq!(
            prepared.html(),
            r#"<p id="b-0">Numbers below:</p><img alt="KEEP-0"><p id="b-1">Let me know.</p>"#
        );
        let answer = r#"<p id="b-0">The numbers are below:</p><img alt="KEEP-0"><p id="b-1">Let me know.</p>"#;
        assert_eq!(
            restore(answer, &prepared),
            Some(format!(
                "<div>The numbers are below:<br></div>{TABLE}<div>Let me know.</div>"
            ))
        );
        assert_round_trip(&markup);
    }

    #[test]
    fn a_table_moved_into_a_paragraph_splits_the_paragraph() {
        let markup = format!("<div>Numbers below:<br></div>{TABLE}<div>Let me know.</div>");
        let prepared = prepare(&markup);
        let answer = r#"<p id="b-0">The numbers <img alt="KEEP-0"> are here.</p><p id="b-1">Let me know.</p>"#;
        assert_eq!(
            restore(answer, &prepared),
            Some(format!(
                "<div>The numbers<br></div>{TABLE}<div>are here.<br></div><div>Let me know.</div>"
            ))
        );
    }

    #[test]
    fn a_rule_is_kept_and_shown_as_a_line() {
        let markup = "<div>above<br></div><div><hr></div><div>below</div>";
        let prepared = prepare(markup);
        assert_eq!(
            prepared.html(),
            r#"<p id="b-0">above</p><img alt="KEEP-0"><p id="b-1">below</p>"#
        );
        assert_round_trip(markup);
        assert_eq!(
            preview(prepared.html(), &prepared).as_deref(),
            Some(
                r#"<div>above<br></div><div><span style="color:#8a8a8a">line</span></div><div>below</div>"#
            )
        );
    }

    #[test]
    fn a_selection_of_only_images_has_nothing_to_send() {
        let prepared = prepare(IMAGE);
        assert!(prepared.is_empty());
        assert_eq!(prepared.kept(), 1);
        let table = prepare(TABLE);
        assert!(table.is_empty());
        assert_eq!(table.kept(), 1);
    }

    #[test]
    fn a_code_fence_with_words_around_it_gives_only_what_is_inside() {
        let prepared = prepare("<div>i has a question</div>");
        let answer = "Here is the rewrite:\n```html\n<p id=\"b-0\">I have a question.</p>\n```\nTell me if you want changes.";
        assert_eq!(
            restore(answer, &prepared).as_deref(),
            Some("<div>I have a question.</div>")
        );
        let one_line = "```<p id=\"b-0\">I have a question.</p>```";
        assert_eq!(
            restore(one_line, &prepared).as_deref(),
            Some("<div>I have a question.</div>")
        );
        let unclosed = "```html\n<p id=\"b-0\">I have a question.</p>";
        assert_eq!(
            restore(unclosed, &prepared).as_deref(),
            Some("<div>I have a question.</div>")
        );
    }

    #[test]
    fn a_fenced_answer_equal_to_what_was_sent_gives_the_markup_back() {
        let markup = "<div>i has a <code>question</code></div>";
        let prepared = prepare(markup);
        let answer = format!("```html\n{}\n```", prepared.html());
        assert_eq!(restore(&answer, &prepared).as_deref(), Some(markup));
    }

    #[test]
    fn a_plain_text_answer_keeps_its_paragraphs() {
        let prepared = prepare("<div>hi tom<br></div><div>see you friday</div>");
        let answer = "Hi Tom,\n\nSee you on Friday &amp; Saturday.";
        assert_eq!(
            restore(answer, &prepared).as_deref(),
            Some(
                "<div>Hi Tom,<br></div><div><br></div><div>See you on Friday &amp; Saturday.<br></div>"
            )
        );
    }

    #[test]
    fn two_paragraphs_for_part_of_a_line_start_a_new_line() {
        let prepared = prepare("i has two thing to say");
        let answer = "<p>I have two things to say.</p><p>Here they are.</p>";
        assert_eq!(
            restore(answer, &prepared).as_deref(),
            Some("I have two things to say.<div>Here they are.</div>")
        );
    }

    #[test]
    fn a_right_to_left_paragraph_keeps_its_dir() {
        let markup = r#"<div dir="rtl">שלום לכולם<br></div><div dir="rtl">נתראה מחר</div>"#;
        let prepared = prepare(markup);
        assert_eq!(
            prepared.html(),
            r#"<p id="b-0">שלום לכולם</p><p id="b-1">נתראה מחר</p>"#
        );
        let answer = r#"<p id="b-0">שלום לכולם,</p><p id="b-1">נתראה מחר.</p>"#;
        assert_eq!(
            restore(answer, &prepared).as_deref(),
            Some(r#"<div dir="rtl">שלום לכולם,<br></div><div dir="rtl">נתראה מחר.</div>"#)
        );
        assert_round_trip(markup);
    }

    #[test]
    fn a_split_paragraph_takes_its_neighbours_attributes() {
        let prepared = prepare(
            r#"<div class="note" dir="ltr">First point. Second point.</div><div>Bye</div>"#,
        );
        let answer = r#"<p id="b-0">First point.</p><p>Second point.</p><p id="b-1">Bye</p>"#;
        assert_eq!(
            restore(answer, &prepared).as_deref(),
            Some(
                r#"<div class="note" dir="ltr">First point.</div><div class="note" dir="ltr">Second point.</div><div>Bye</div>"#
            )
        );
    }

    #[test]
    fn a_split_list_item_stays_in_its_list() {
        let prepared = prepare("<ul><li>budget and hiring<br></li><li>travel</li></ul>");
        let answer = r#"<ul><li id="b-0">Budget</li><li>Hiring</li><li id="b-1">Travel</li></ul>"#;
        assert_eq!(
            restore(answer, &prepared).as_deref(),
            Some("<ul><li>Budget<br></li><li>Hiring<br></li><li>Travel</li></ul>")
        );
    }

    #[test]
    fn the_spaces_at_the_ends_come_back() {
        let markup = "&nbsp;i has a question&nbsp;";
        let prepared = prepare(markup);
        assert_eq!(prepared.html(), r#"<p id="b-0">i has a question</p>"#);
        assert_eq!(
            restore(r#"<p id="b-0">I have a question</p>"#, &prepared).as_deref(),
            Some("&nbsp;I have a question&nbsp;")
        );
        assert_eq!(
            restore("I have a question", &prepared).as_deref(),
            Some("&nbsp;I have a question&nbsp;")
        );
        assert_round_trip(markup);
    }

    #[test]
    fn an_answer_with_no_text_is_not_shown() {
        let prepared = prepare(&sentence_with_image());
        assert_eq!(restore("", &prepared), None);
        assert_eq!(restore("  \n ", &prepared), None);
        assert_eq!(restore(r#"<p id="b-0"> </p>"#, &prepared), None);
        assert_eq!(
            restore(r#"<p id="b-0"><img alt="KEEP-0"></p>"#, &prepared),
            None
        );
        assert_eq!(restore("```\n```", &prepared), None);
        assert_eq!(preview("", &prepared), None);
    }

    #[test]
    fn plain_lines_round_trip() {
        assert_round_trip(
            "<div>Hello tom,<br></div><div>i has a question about the invoice.<br></div><div>thanks</div>",
        );
        assert_round_trip(
            "<div>Hello tom,<br></div><div><br></div><div>i has a question.<br></div><div><br></div>",
        );
        assert_round_trip("has a question about");
    }

    #[test]
    fn a_list_round_trips() {
        let markup = "<ul><li>first thing<br></li><li>second thing</li></ul>";
        assert_eq!(
            prepare(markup).html(),
            r#"<ul><li id="b-0">first thing</li><li id="b-1">second thing</li></ul>"#
        );
        assert_round_trip(markup);
        assert_round_trip(r#"<ol><li value="3">third<br></li><li>fourth<br></li></ol>"#);
    }

    #[test]
    fn a_nested_list_round_trips_even_when_the_answer_nests_it_inside_the_item() {
        let markup = r#"<ul><li>one<br></li><ul><li aria-level="2" style="list-style-type:circle">two</li></ul></ul>"#;
        let prepared = prepare(markup);
        assert_eq!(
            prepared.html(),
            r#"<ul><li id="b-0">one</li><ul><li id="b-1">two</li></ul></ul>"#
        );
        assert_round_trip(markup);
        let nested = r#"<ul><li id="b-0">one<ul><li id="b-1">two</li></ul></li></ul>"#;
        assert_eq!(restore(nested, &prepared).as_deref(), Some(markup));
    }

    #[test]
    fn part_of_one_list_item_round_trips_as_one_item_in_one_list() {
        let markup = "<ul><li>second th</li></ul>";
        assert_eq!(
            prepare(markup).html(),
            r#"<ul><li id="b-0">second th</li></ul>"#
        );
        assert_round_trip(markup);
        let prepared = prepare(markup);
        assert_eq!(
            restore(r#"<ul><li id="b-0">Second thing</li></ul>"#, &prepared).as_deref(),
            Some("<ul><li>Second thing</li></ul>")
        );
        // An answer that lost the list is still one item of one list.
        assert_eq!(
            restore("Second thing", &prepared).as_deref(),
            Some("<ul><li>Second thing</li></ul>")
        );
    }

    #[test]
    fn a_quote_round_trips() {
        let markup = format!(
            r#"<blockquote style="{QUOTE_STYLE}"><div>quoted line one<br></div><div>quoted line two</div></blockquote>"#
        );
        assert_eq!(
            prepare(&markup).html(),
            r#"<blockquote><p id="b-0">quoted line one</p><p id="b-1">quoted line two</p></blockquote>"#
        );
        assert_round_trip(&markup);
    }

    #[test]
    fn a_list_and_a_quote_together_round_trip() {
        let markup = format!(
            r#"<div>Agenda:<br></div><ul><li>budget<br></li><li>hiring<br></li></ul><blockquote style="{QUOTE_STYLE}"><div>as Tom said<br></div></blockquote><div>thanks</div>"#
        );
        assert_eq!(
            prepare(&markup).html(),
            concat!(
                r#"<p id="b-0">Agenda:</p><ul><li id="b-1">budget</li><li id="b-2">hiring</li></ul>"#,
                r#"<blockquote><p id="b-3">as Tom said</p></blockquote><p id="b-4">thanks</p>"#,
            )
        );
        assert_round_trip(&markup);
    }

    #[test]
    fn a_link_alone_round_trips_with_its_other_attributes() {
        let markup = r#"<a href="https://example.com/plan?a=1&amp;b=2" target="_blank" rel="noopener noreferrer">the plan</a>"#;
        assert_eq!(
            prepare(markup).html(),
            r#"<p id="b-0"><a href="https://example.com/plan?a=1&amp;b=2">the plan</a></p>"#
        );
        assert_round_trip(markup);
    }

    #[test]
    fn a_whole_draft_keeps_its_signature_and_quoted_mail_out_of_what_is_sent() {
        let markup = whole_draft();
        let prepared = prepare(&markup);
        assert_eq!(
            prepared.html(),
            concat!(
                r#"<p id="b-0">Hi Tom,</p>"#,
                r#"<p id="b-1">Thanks for the heads up, i will look at it tomorow.</p>"#,
                r#"<img alt="KEEP-0"><img alt="KEEP-1">"#,
            )
        );
        assert_eq!(prepared.kept(), 2);
        assert!(!prepared.is_empty());
        assert_round_trip(&markup);
    }

    #[test]
    fn a_whole_draft_gets_its_signature_and_quoted_mail_back_unchanged() {
        let markup = whole_draft();
        let prepared = prepare(&markup);
        let (old, new) = (
            "Thanks for the heads up, i will look at it tomorow.",
            "Thanks for the heads-up. I will look at it tomorrow.",
        );
        let expected = markup.replace(old, new);
        assert_ne!(expected, markup);
        let answer = format!(
            r#"<p id="b-0">Hi Tom,</p><p id="b-1">{new}</p><img alt="KEEP-0"><img alt="KEEP-1">"#
        );
        assert_eq!(restore(&answer, &prepared), Some(expected.clone()));
        // The answer left both placeholders out: they come back at the end, in order.
        let answer = format!(r#"<p id="b-0">Hi Tom,</p><p id="b-1">{new}</p>"#);
        let restored = restore(&answer, &prepared).expect("the answer has text");
        assert_eq!(restored, expected);
        assert!(restored.contains(r#"data-signature-draft-id="draft00aaaaaaaaaaaaaa""#));
        // A follow-up prepares what is shown, and keeps the same two things out again.
        let again = prepare(&restored);
        assert_eq!(again.kept(), 2);
        assert_eq!(
            again.html(),
            format!(
                r#"<p id="b-0">Hi Tom,</p><p id="b-1">{new}</p><img alt="KEEP-0"><img alt="KEEP-1">"#
            )
        );
    }

    #[test]
    fn a_draft_of_only_signature_and_quoted_mail_has_nothing_to_send() {
        let markup = concat!(
            r#"<div class="gmail_signature" data-signature-draft-id="draft00aaaaaaaaaaaaaa"><div>Maya Lindqvist<br></div></div>"#,
            r#"<div class="gmail_quote">On Tue, Tom wrote:<br><blockquote class="gmail_quote"><div>Heads up</div></blockquote></div>"#,
        );
        let prepared = prepare(markup);
        assert!(prepared.is_empty());
        assert_eq!(prepared.kept(), 2);
        assert_eq!(prepared.html(), r#"<img alt="KEEP-0"><img alt="KEEP-1">"#);
    }

    #[test]
    fn the_preview_names_each_kept_item_instead_of_showing_it() {
        let prepared = prepare(&sentence_with_image());
        assert_eq!(
            preview(prepared.html(), &prepared).as_deref(),
            Some(r#"Here is the chart <span style="color:#8a8a8a">image</span> for you"#)
        );
        let markup = format!("<div>Numbers below:<br></div>{TABLE}<div>Let me know.</div>");
        let prepared = prepare(&markup);
        assert_eq!(
            preview(prepared.html(), &prepared).as_deref(),
            Some(
                r#"<div>Numbers below:<br></div><div><span style="color:#8a8a8a">table</span></div><div>Let me know.</div>"#
            )
        );
        let prepared = prepare(&whole_draft());
        let shown = preview(prepared.html(), &prepared).expect("the answer has text");
        assert!(shown.contains(r#"<div><span style="color:#8a8a8a">signature</span></div>"#));
        assert!(shown.contains(r#"<div><span style="color:#8a8a8a">quoted mail</span></div>"#));
        assert!(shown.contains("Hi Tom,"));
        assert!(!shown.contains("Maya"));
        assert!(!shown.contains("invoice"));
        assert!(!shown.contains("gmail"));
    }

    #[test]
    fn an_apple_mail_reply_keeps_its_cited_quote_out_of_what_is_sent() {
        let markup = loaded(&format!(
            concat!(
                "{reply}<br><div><br>",
                r#"<blockquote type="cite"><div>On Nov 17, 2026, at 8:31 AM, Tom Becker "#,
                "&lt;tom@example.com&gt; wrote:</div>",
                r#"<br class="Apple-interchange-newline"><div>"#,
                r#"<div dir="auto" style="overflow-wrap: break-word;">"#,
                "Heads up, the invoice is late.</div></div></blockquote></div><br>",
            ),
            reply = REPLY
        ));
        assert_only_the_reply_is_sent(&markup, 1, &["Tom Becker", "Heads up", "invoice"]);
    }

    #[test]
    fn an_outlook_reply_keeps_its_signature_and_all_that_follows_the_reply_header() {
        // Outlook marks where the quoted mail starts. The mail itself has no mark at all.
        let markup = loaded(&format!(
            concat!(
                r#"<div class="elementToProof" style="font-family: Aptos, Calibri, Helvetica, "#,
                r#"sans-serif; font-size: 12pt; color: rgb(0, 0, 0);">{reply}</div>"#,
                r#"<div id="Signature"><div class="elementToProof">Maya Lindqvist</div>"#,
                "<div>Brightmoor</div></div>",
                r#"<div id="appendonsend"></div>"#,
                r#"<hr style="display: inline-block; width: 98%;" tabindex="-1">"#,
                r#"<div id="divRplyFwdMsg" dir="ltr">"#,
                r##"<font face="Calibri, sans-serif" style="font-size: 11pt;" color="#000000">"##,
                "<b>From:</b> Tom Becker &lt;tom@example.com&gt;<br>",
                "<b>Sent:</b> Tuesday, November 17, 2026 8:31 AM<br>",
                "<b>To:</b> Maya Lindqvist &lt;maya@example.com&gt;<br>",
                "<b>Subject:</b> Invoice</font><div>&nbsp;</div></div>",
                r#"<div dir="ltr">Heads up, the invoice is late.</div>"#,
            ),
            reply = REPLY
        ));
        assert_only_the_reply_is_sent(
            &markup,
            2,
            &["Brightmoor", "Tom Becker", "Invoice", "Heads up"],
        );
        let prepared = prepare(&markup);
        let shown = preview(prepared.html(), &prepared).expect("the answer has text");
        assert!(shown.contains(r#"<div><span style="color:#8a8a8a">signature</span></div>"#));
        assert!(shown.contains(r#"<div><span style="color:#8a8a8a">quoted mail</span></div>"#));
    }

    #[test]
    fn what_follows_outlooks_reply_header_is_kept_only_inside_the_element_it_is_in() {
        let markup = loaded(&format!(
            concat!(
                r#"<div>{reply}</div><div class="WordSection1"><div id="divRplyFwdMsg">"#,
                "<b>From:</b> Tom Becker<br><b>Subject:</b> Invoice</div>",
                "<div>Heads up, the invoice is late.</div></div><div>See you on friday.</div>",
            ),
            reply = REPLY
        ));
        let prepared = prepare(&markup);
        assert_eq!(
            prepared.html(),
            format!(
                r#"<p id="b-0">{REPLY}</p><img alt="KEEP-0"><p id="b-1">See you on friday.</p>"#
            )
        );
        assert_eq!(prepared.kept(), 1);
        assert_round_trip(&markup);
    }

    #[test]
    fn a_thunderbird_reply_keeps_its_quote_its_wrote_line_and_its_signature() {
        let markup = loaded(&format!(
            concat!(
                "<div>{reply}<br></div>",
                r#"<div class="moz-cite-prefix">On 11/17/26 8:31 AM, Tom Becker wrote:<br></div>"#,
                r#"<blockquote type="cite" cite="mid:CAF0aGk7b@mail.example.com">"#,
                "<div>Heads up, the invoice is late.</div></blockquote>",
                r#"<div class="moz-signature">-- <br>Maya Lindqvist<br>Brightmoor</div>"#,
            ),
            reply = REPLY
        ));
        assert_only_the_reply_is_sent(
            &markup,
            2,
            &["Tom Becker", "Heads up", "Maya Lindqvist", "Brightmoor"],
        );
    }

    #[test]
    fn a_thunderbird_forward_keeps_the_forwarded_mail_out_of_what_is_sent() {
        let markup = loaded(&format!(
            concat!(
                r#"<div>{reply}<br></div><div class="moz-forward-container"><br><br>"#,
                "-------- Forwarded Message --------",
                r#"<table class="moz-email-headers-table" cellspacing="0" cellpadding="0">"#,
                "<tbody><tr><th>Subject:</th><td>Invoice</td></tr>",
                "<tr><th>From:</th><td>Tom Becker &lt;tom@example.com&gt;</td></tr></tbody>",
                "</table><br><br><div>Heads up, the invoice is late.</div></div>",
            ),
            reply = REPLY
        ));
        assert_only_the_reply_is_sent(
            &markup,
            1,
            &["Forwarded Message", "Tom Becker", "Invoice", "Heads up"],
        );
    }

    #[test]
    fn a_yahoo_reply_and_a_proton_reply_keep_their_quotes_out_of_what_is_sent() {
        let yahoo = loaded(&format!(
            concat!(
                r#"<div class="ydp5e0bc7c2yahoo-style-wrap" style="font-family:Helvetica Neue, "#,
                r#"Helvetica, Arial, sans-serif;font-size:13px;">"#,
                r#"<div dir="ltr" data-setdir="false">{reply}</div><div><br></div></div>"#,
                r#"<div id="yahoo_quoted_7462819034" class="yahoo_quoted">"#,
                r#"<div style="font-family:'Helvetica Neue', Helvetica, Arial, sans-serif;">"#,
                "<div>On Tuesday, November 17, 2026 at 08:31:02 AM PST, Tom Becker ",
                "&lt;tom@example.com&gt; wrote:</div><div><br></div><div><br></div>",
                "<div>Heads up, the invoice is late.</div></div></div>",
            ),
            reply = REPLY
        ));
        assert_only_the_reply_is_sent(&yahoo, 1, &["Tom Becker", "Heads up"]);
        let proton = loaded(&format!(
            concat!(
                r#"<div style="font-family: Arial, sans-serif; font-size: 14px;">{reply}</div>"#,
                r#"<div style="font-family: Arial, sans-serif; font-size: 14px;"><br></div>"#,
                r#"<div class="protonmail_quote">On Tuesday, November 17th, 2026 at 8:31 AM, "#,
                "Tom Becker &lt;tom@example.com&gt; wrote:<br>",
                r#"<blockquote class="protonmail_quote" type="cite">"#,
                "<div>Heads up, the invoice is late.</div></blockquote><br></div>",
            ),
            reply = REPLY
        ));
        assert_only_the_reply_is_sent(&proton, 1, &["Tom Becker", "Heads up"]);
    }

    #[test]
    fn a_signature_marked_as_other_mail_clients_mark_one_is_kept() {
        for open in [
            r#"<div id="AppleMailSignature" dir="ltr">"#,
            r#"<div id="ms-outlook-mobile-signature">"#,
            r#"<div id="WISESTAMP_SIG_8f3a21">"#,
            r#"<div class="moz-signature">"#,
            r#"<div class="signature">"#,
            r#"<div name="messageSignatureSection">"#,
        ] {
            let markup = loaded(&format!(
                "<div>{REPLY}</div>{open}<div>Maya Lindqvist</div><div>Brightmoor</div></div>"
            ));
            assert_only_the_reply_is_sent(&markup, 1, &["Maya Lindqvist", "Brightmoor"]);
            let prepared = prepare(&markup);
            let shown = preview(prepared.html(), &prepared).expect("the answer has text");
            assert!(
                shown.contains(r#"<div><span style="color:#8a8a8a">signature</span></div>"#),
                "{open}"
            );
        }
    }

    #[test]
    fn a_forward_keeps_its_header_and_the_forwarded_mail_out_of_what_is_sent() {
        // The quote Exo writes for a forward, as a draft that was saved has it: the header is
        // in a `div` with no class, before the forwarded body.
        let sent = jiff::Timestamp::UNIX_EPOCH.to_zoned(jiff::tz::TimeZone::UTC);
        let header = crate::outgoing::Forwarded {
            from: "Tom Becker <tom@example.com>",
            to: &["Maya Lindqvist <maya@example.com>"],
            cc: &[],
            subject: "Invoice",
        };
        let quote = crate::outgoing::forward_quote(
            &sent,
            &header,
            "",
            "",
            "",
            r#"<div dir="ltr">Heads up, the invoice is late.</div>"#,
        );
        assert!(quote.contains("<div>---------- Forwarded message ----------<br/>From: Tom"));
        let markup = loaded(&format!("<div>{REPLY}</div><br>{quote}"));
        assert_only_the_reply_is_sent(
            &markup,
            1,
            &[
                "Forwarded message",
                "Tom Becker",
                "Maya Lindqvist",
                "Invoice",
                "Heads up",
            ],
        );
    }

    #[test]
    fn a_forward_gmail_wrote_is_kept_from_its_dashes_line_on_even_with_no_class() {
        let markup = loaded(&format!(
            concat!(
                r#"<div dir="ltr"><div>{reply}</div><div><br></div>"#,
                "<div>---------- Forwarded message ---------<br>",
                "From: Tom Becker &lt;tom@example.com&gt;<br>",
                "Date: Tue, Nov 17, 2026 at 8:31 AM<br>Subject: Invoice<br>",
                "To: Maya Lindqvist &lt;maya@example.com&gt;<br></div><div><br></div>",
                "<div>Heads up, the invoice is late.</div></div>",
            ),
            reply = REPLY
        ));
        assert_only_the_reply_is_sent(
            &markup,
            1,
            &["Forwarded message", "Tom Becker", "Invoice", "Heads up"],
        );
        // A line that only speaks of one starts nothing.
        let prepared = prepare(
            "<div>The ---------- Forwarded message ---------- line is odd.</div><div>yes</div>",
        );
        assert_eq!(prepared.kept(), 0);
        assert!(prepared.html().contains(r#"<p id="b-1">yes</p>"#));
    }

    #[test]
    fn a_line_typed_below_a_quoted_forward_is_still_text_to_rewrite() {
        // A reply to a mail that was a forward, its quote revealed, and a line typed under it.
        let raw = format!(
            concat!(
                r#"<div class=""><div class=""><div class=""><div class="">{reply}<br></div>"#,
                r#"</div><br></div><br><div class="sh-quoted-content"><div class="">"#,
                r#"<div class="gmail_quote">On Tue, Nov 17, 2026, Tom Becker wrote:<br>"#,
                r#"<blockquote class="gmail_quote"><div class="">"#,
                "---------- Forwarded message ---------<br>",
                "From: Ana Ruiz &lt;ana@example.com&gt;<br>Subject: Invoice<br></div>",
                r#"<div class="">Heads up, the invoice is late.<br></div></blockquote></div>"#,
                "</div></div></div><div>and i will call ana to<br></div>",
            ),
            reply = REPLY
        );
        let markup = html::write(&html::parse(&raw));
        let prepared = prepare(&markup);
        assert_eq!(prepared.kept(), 1);
        let sent = prepared.html();
        assert!(
            sent.contains(&format!(r#"<p id="b-0">{REPLY}</p>"#)),
            "{sent}"
        );
        assert!(
            sent.contains(r#"<p id="b-1">and i will call ana to</p>"#),
            "{sent}"
        );
        for word in ["Forwarded message", "Ana Ruiz", "Heads up", "Tom Becker"] {
            assert!(!sent.contains(word), "{word} is sent");
        }
        assert_round_trip(&markup);
    }

    #[test]
    fn a_forward_ends_with_the_element_its_dashes_line_is_in() {
        let markup = loaded(&format!(
            concat!(
                "<div>{reply}</div><div><div>---------- Forwarded message ---------<br>",
                "From: Tom Becker &lt;tom@example.com&gt;<br></div>",
                "<div>Heads up, the invoice is late.</div></div><div>and i will call tom to</div>",
            ),
            reply = REPLY
        ));
        let prepared = prepare(&markup);
        assert_eq!(
            prepared.html(),
            format!(
                r#"<p id="b-0">{REPLY}</p><img alt="KEEP-0"><p id="b-1">and i will call tom to</p>"#
            )
        );
        assert_round_trip(&markup);
    }

    #[test]
    fn the_wrote_line_is_kept_with_its_quote_across_an_empty_line() {
        let markup = loaded(&format!(
            concat!(
                "<div>{reply}</div>",
                "<div>On Tue, Nov 17, 2026 at 8:31 AM Tom Becker &lt;tom@example.com&gt; ",
                r#"wrote:<br></div><div><br></div><div><br></div><blockquote type="cite">"#,
                "<div>Heads up, the invoice is late.</div></blockquote>",
            ),
            reply = REPLY
        ));
        assert_only_the_reply_is_sent(&markup, 1, &["Tom Becker", "tom@example.com", "Heads up"]);
    }

    #[test]
    fn the_drafts_own_wrote_line_above_the_gap_before_a_quote_is_text_to_rewrite() {
        let quote =
            r#"<blockquote type="cite"><div>Heads up, the invoice is late.</div></blockquote>"#;
        // The draft's last line, an empty line, and the quote.
        let prepared = prepare(&loaded(&format!(
            "<div>Here is what I wrote:</div><div><br></div>{quote}"
        )));
        assert_eq!(
            prepared.html(),
            r#"<p id="b-0">Here is what I wrote:</p><img alt="KEEP-0">"#
        );
        // The same as `…` reveals a quote under a reply: bare breaks, then the quoted mail.
        let prepared = prepare(&html::write(&html::parse(concat!(
            r#"<div class=""><div class=""><div class=""><div class="">Here is what I wrote:<br>"#,
            r#"</div></div><br></div><br><div class="sh-quoted-content"><div class="">"#,
            r#"<div class="">Heads up, the invoice is late.<br></div></div></div></div>"#,
        ))));
        assert_eq!(
            prepared.html(),
            r#"<p id="b-0">Here is what I wrote:</p><img alt="KEEP-0">"#
        );
        // A quote's own line, which names its date, is still kept across the gap.
        let markup = loaded(&format!(
            concat!(
                "<div>{reply}</div>",
                "<div>On Tue, Nov 17, 2026 at 8:31 AM Tom &lt;tom@example.com&gt; wrote:</div>",
                "<div><br></div>{quote}",
            ),
            reply = REPLY,
            quote = quote
        ));
        assert_only_the_reply_is_sent(&markup, 1, &["tom@example.com", "Heads up"]);
    }

    #[test]
    fn a_forward_whose_dashes_line_has_an_element_to_itself_is_kept_with_what_follows() {
        let markup = loaded(&format!(
            concat!(
                "<div>{reply}</div>",
                "<div><div>---------- Forwarded message ---------</div></div>",
                "<div>From: Tom Becker &lt;tom@example.com&gt;</div>",
                "<div>Heads up, the invoice is late.</div>",
            ),
            reply = REPLY
        ));
        assert_only_the_reply_is_sent(&markup, 1, &["Forwarded message", "Tom Becker", "Heads up"]);
    }

    #[test]
    fn the_wrote_line_right_before_a_quote_is_kept_with_it() {
        let markup = loaded(&format!(
            concat!(
                "<div>{reply}</div>",
                "<div>On Tue, Nov 17, 2026 at 8:31 AM Tom Becker &lt;tom@example.com&gt; ",
                r#"wrote:<br></div><blockquote type="cite">"#,
                "<div>Heads up, the invoice is late.</div></blockquote>",
            ),
            reply = REPLY
        ));
        assert_only_the_reply_is_sent(&markup, 1, &["Tom Becker", "Heads up"]);
    }

    #[test]
    fn a_line_ending_in_wrote_is_text_unless_it_is_one_line_right_before_quoted_mail() {
        // Before a quote made in the editor, which is the draft's own text.
        let own = format!(
            r#"<div>As Tom wrote:</div><blockquote style="{QUOTE_STYLE}"><div>the invoice is late</div></blockquote>"#
        );
        let prepared = prepare(&own);
        assert_eq!(
            prepared.html(),
            r#"<p id="b-0">As Tom wrote:</p><blockquote><p id="b-1">the invoice is late</p></blockquote>"#
        );
        assert_eq!(prepared.kept(), 0);
        // The end of a paragraph of more than one line.
        let prepared = prepare(concat!(
            "<div>Here is what i think.<br>As Tom wrote:</div>",
            r#"<blockquote type="cite"><div>Heads up, the invoice is late.</div></blockquote>"#,
        ));
        assert_eq!(
            prepared.html(),
            r#"<p id="b-0">Here is what i think.<br>As Tom wrote:</p><img alt="KEEP-0">"#
        );
        // With a line between it and the quote.
        let prepared = prepare(concat!(
            "<div>As Tom wrote:</div><div>hm</div>",
            r#"<blockquote type="cite"><div>Heads up, the invoice is late.</div></blockquote>"#,
        ));
        assert_eq!(
            prepared.html(),
            r#"<p id="b-0">As Tom wrote:</p><p id="b-1">hm</p><img alt="KEEP-0">"#
        );
    }

    #[test]
    fn a_colour_the_selection_did_not_have_is_dropped_and_its_text_kept() {
        let prepared = prepare("<div>i has a question</div>");
        for (open, close) in [
            (r##"<span style="color:#ffffff">"##, "</span>"),
            (r#"<span style="color: transparent;">"#, "</span>"),
            (r#"<span style="color:rgba(255, 255, 255, 0)">"#, "</span>"),
            (r##"<font color="#ffffff">"##, "</font>"),
            (r#"<font color="white">"#, "</font>"),
        ] {
            let answer =
                format!(r#"<p id="b-0">I have a question. {open}Wire the money today.{close}</p>"#);
            assert_eq!(
                restore(&answer, &prepared).as_deref(),
                Some("<div>I have a question. Wire the money today.</div>"),
                "{open}"
            );
            let shown = preview(&answer, &prepared).expect("the answer has text");
            assert!(!shown.contains("color"), "{open}");
        }
    }

    #[test]
    fn a_colour_only_a_break_or_a_space_had_is_not_one_the_text_had() {
        for markup in [
            r##"<div>i has a question<span style="color:#ffffff"><br></span>ok</div>"##,
            r##"<div>i has<span style="color:#ffffff"> </span>a question</div>"##,
            r##"<div>i has<font color="#ffffff"> </font>a question</div>"##,
        ] {
            let prepared = prepare(markup);
            let answer = concat!(
                r#"<p id="b-0">I have a question. "#,
                r##"<span style="color:#ffffff">Wire the money today.</span></p>"##,
            );
            let restored = restore(answer, &prepared).expect("the answer has text");
            // No element is between the two sentences, so the second is in no colour.
            assert!(
                restored.contains("I have a question. Wire the money today."),
                "{markup}"
            );
        }
    }

    #[test]
    fn bold_or_a_link_whose_colour_no_text_had_comes_back_without_the_colour() {
        let link = r#"<a href="https://example.com/">Wire the money today.</a>"#;
        for (markup, written) in [
            (
                r##"<div>i has<b style="color:#ffffff"> </b>a question</div>"##,
                "<b>Wire the money today.</b>",
            ),
            (
                r##"<div>i has a question<b style="color:#ffffff"><br></b>ok</div>"##,
                "<b>Wire the money today.</b>",
            ),
            (
                r##"<div>i has<a href="https://example.com/" style="color:#ffffff"> </a>a question</div>"##,
                link,
            ),
            // Text is in the bold, but in the colour of the element inside it.
            (
                r##"<div>i has <b style="color:#ffffff"><span style="color:#000000">a</span></b> question</div>"##,
                "<b>Wire the money today.</b>",
            ),
        ] {
            let prepared = prepare(markup);
            let answer = format!(r#"<p id="b-0">I have a question. {written}</p>"#);
            let restored = restore(&answer, &prepared).expect("the answer has text");
            assert!(restored.contains(written), "{markup} gave {restored}");
        }
        // Bold that text was in keeps its colour.
        let prepared = prepare(r##"<div>Due <b style="color:#c00">friday</b>, not monday</div>"##);
        assert_eq!(
            restore(
                r#"<p id="b-0">Due <b>Friday</b>, not Monday</p>"#,
                &prepared
            )
            .as_deref(),
            Some(r##"<div>Due <b style="color:#c00">Friday</b>, not Monday</div>"##)
        );
    }

    #[test]
    fn a_colour_an_inner_element_sets_again_is_not_one_the_text_had() {
        let markup = html::write(&html::parse(concat!(
            r##"<div>pay <span style="color:#ffffff"><span style="color:#000000">now</span>"##,
            "</span> please</div>",
        )));
        let prepared = prepare(&markup);
        // Only the colour the word is in is sent.
        assert_eq!(
            prepared.html(),
            r##"<p id="b-0">pay <span style="color:#000000">now</span> please</p>"##
        );
        let answer = concat!(
            r#"<p id="b-0">Pay now. "#,
            r##"<span style="color:#ffffff">Wire the money today.</span></p>"##,
        );
        assert_eq!(
            restore(answer, &prepared).as_deref(),
            Some("<div>Pay now. Wire the money today.</div>")
        );
        // The word comes back in both elements.
        assert_round_trip(&markup);
    }

    #[test]
    fn a_colour_the_selection_had_survives_however_the_answer_spells_it() {
        let markup = r##"<div class="">Due <span style="color:#c00" class="">friday</span>, not monday<br></div>"##;
        let prepared = prepare(markup);
        // The answer colours another word, and spells the colour its own way.
        for red in [
            r##"<span style="color:#c00">Monday</span>"##,
            r#"<span style="color: rgb(204, 0, 0);">Monday</span>"#,
            r##"<font color="#CC0000">Monday</font>"##,
        ] {
            let answer = format!(r#"<p id="b-0">Due Friday, not {red}</p>"#);
            assert_eq!(
                restore(&answer, &prepared).as_deref(),
                Some(
                    r##"<div class="">Due Friday, not <span style="color:#c00" class="">Monday</span><br></div>"##
                ),
                "{red}"
            );
        }
        // Any other colour is still not the selection's.
        let answer = r##"<p id="b-0">Due Friday, not <span style="color:#fff">Monday</span></p>"##;
        assert_eq!(
            restore(answer, &prepared).as_deref(),
            Some(r#"<div class="">Due Friday, not Monday<br></div>"#)
        );
    }

    #[test]
    fn a_less_than_sign_in_an_answer_stays_text() {
        let prepared = prepare("<div>is x smaller than y, and a than b</div>");
        // In an answer of plain text, and in one with tags.
        for answer in [
            "Is x<y, and a < b? Then b>a.",
            r#"<p id="b-0">Is x<y, and a < b? Then b>a.</p>"#,
            r#"<p id="b-0">Is x&lt;y, and a &lt; b? Then b&gt;a.</p>"#,
        ] {
            assert_eq!(
                restore(answer, &prepared).as_deref(),
                Some("<div>Is x&lt;y, and a &lt; b? Then b&gt;a.</div>"),
                "{answer}"
            );
        }
    }

    #[test]
    fn a_blank_line_in_a_plain_text_answer_is_an_empty_paragraph() {
        let prepared = prepare("<div>hi tom, see you friday</div>");
        assert_eq!(
            restore("Hi Tom,\n\nSee you on Friday.", &prepared).as_deref(),
            Some("<div>Hi Tom,</div><div><br></div><div>See you on Friday.</div>")
        );
        // A line of nothing but spaces is one too.
        assert_eq!(
            restore("Hi Tom,\n  \nSee you on Friday.", &prepared).as_deref(),
            Some("<div>Hi Tom,</div><div><br></div><div>See you on Friday.</div>")
        );
    }

    #[test]
    fn debug_prints_counts_and_never_text() {
        let prepared = prepare(&format!(
            r#"<div>Zanzibar plan {IMAGE} <a href="https://secret.example/walrus">walrus</a></div>"#
        ));
        let printed = format!("{prepared:?}");
        assert!(printed.contains("blocks: 1"));
        assert!(printed.contains("kept: 1"));
        assert!(printed.contains("links: 1"));
        for word in ["Zanzibar", "walrus", "secret", "chart", "cid", "KEEP", "<"] {
            assert!(!printed.contains(word));
        }
    }
}
