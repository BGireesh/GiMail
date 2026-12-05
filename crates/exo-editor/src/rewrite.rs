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
//! [`restore`] reads the answer and builds markup from it with nothing of the answer's own but
//! its text, its line breaks and which of the known formatting each piece of text is in. Every
//! element and attribute written comes from the [`Prepared`], so an answer can't add an image, a
//! link target or anything else the selection didn't have, and every kept item comes back once,
//! at the end if the answer left it out.
//!
//! Nothing here logs, and [`Prepared`]'s `Debug` prints counts only.

use std::collections::{HashMap, HashSet};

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
/// Classes on the signature block: the wrapper `…` reveals it in, and Gmail's own.
const SIGNATURE_CLASSES: [&str; 2] = ["sh-signature", "gmail_signature"];
/// Classes on the quoted earlier mail: the wrapper `…` reveals it in, and Gmail's own.
const QUOTE_CLASSES: [&str; 2] = ["sh-quoted-content", "gmail_quote"];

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
    /// Each reduced inline element sent, and the first element it was reduced from.
    marks: HashMap<Element, Element>,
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

    /// Whether an answer may use the reduced inline element `mark`: any of the plain ones, a
    /// link only to a target that was sent, a colour only if it was sent or is a colour.
    fn allows(&self, mark: &Element) -> bool {
        match mark.tag.as_str() {
            "a" => mark
                .attr("href")
                .is_some_and(|href| self.links.contains(href)),
            "span" => {
                self.marks.contains_key(mark)
                    || mark
                        .attr("style")
                        .and_then(|style| style.strip_prefix("color:"))
                        .is_some_and(|value| exo_mail::css_color(value).is_some())
            }
            _ => true,
        }
    }

    /// The inline elements a piece of the answer inside `marks` is written in, for line `shell`.
    /// They're the ones the line's own text in the same formatting had; failing that, each
    /// element as it was first seen in the selection.
    fn marks_for(&self, shell: Option<usize>, marks: &[Element]) -> Vec<Element> {
        let reduced: Vec<Element> = marks
            .iter()
            .filter_map(reduced)
            .filter(|mark| self.allows(mark))
            .collect();
        if let Some(original) = shell.and_then(|number| self.blocks[number].stacks.get(&reduced)) {
            return original.to_vec();
        }
        reduced
            .into_iter()
            .map(|mark| self.marks.get(&mark).cloned().unwrap_or(mark))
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
}

impl Stacks {
    /// Notes `len` positions in `original`, sent as `reduced`.
    fn note(&mut self, reduced: &[Element], original: &[Element], len: usize) {
        match self
            .0
            .iter_mut()
            .find(|stack| stack.reduced == reduced && stack.original == original)
        {
            Some(stack) => stack.len += len,
            None => self.0.push(Stack {
                reduced: reduced.to_vec(),
                original: original.to_vec(),
                len,
            }),
        }
    }

    /// What `reduced` was in the editor. When several stacks were sent alike, it's the one most
    /// of the line was in.
    fn get(&self, reduced: &[Element]) -> Option<&[Element]> {
        let mut best: Option<&Stack> = None;
        for stack in &self.0 {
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
    let is_text = |block: &Block| kind_of(block).is_none() && !block.runs().is_empty();
    let lead = blocks
        .iter()
        .position(&is_text)
        .map(|index| take_space(&mut blocks[index], true))
        .unwrap_or_default();
    let trail = blocks
        .iter()
        .rposition(&is_text)
        .map(|index| take_space(&mut blocks[index], false))
        .unwrap_or_default();

    let mut sent: Vec<Block> = Vec::new();
    let mut shells: Vec<Shell> = Vec::new();
    let mut kept: Vec<Kept> = Vec::new();
    let mut links = HashSet::new();
    let mut marks: HashMap<Element, Element> = HashMap::new();
    let mut text = false;
    // Empty lines waiting for the line or kept item after them.
    let mut pending: Vec<Block> = Vec::new();
    // The kept blocks no line has followed yet.
    let mut last_kept: Option<usize> = None;
    for block in blocks {
        match kind_of(&block) {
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
                    let mut short = Vec::with_capacity(run.marks.len());
                    for mark in &run.marks {
                        let Some(reduced) = reduced(mark) else {
                            continue;
                        };
                        if let Some(href) = reduced.attr("href") {
                            links.insert(href.to_owned());
                        }
                        marks.entry(reduced.clone()).or_insert_with(|| mark.clone());
                        short.push(reduced);
                    }
                    stacks.note(&short, &run.marks, run.piece.len());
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
                    self.text |= words.chars().any(|ch| !ch.is_whitespace());
                    line.push(Run::text(
                        words.clone(),
                        prepared.marks_for(shell, &run.marks),
                    ));
                }
                Piece::Break => line.push(Run {
                    piece: Piece::Break,
                    marks: prepared.marks_for(shell, &run.marks),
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

/// What kind of kept item `block` is, or `None` when it's text to rewrite. The signature is
/// known by `data-signature-draft-id` or a signature class, and quoted mail by a quote class, on
/// the block or on anything around it. The outermost one decides.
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

/// Whether `element` is the signature block or the quoted mail.
fn marked(element: &Element) -> Option<Kind> {
    if element.attr("data-signature-draft-id").is_some() {
        return Some(Kind::Signature);
    }
    element.attr("class")?.split_whitespace().find_map(|class| {
        if SIGNATURE_CLASSES.contains(&class) {
            Some(Kind::Signature)
        } else if QUOTE_CLASSES.contains(&class) {
            Some(Kind::QuotedMail)
        } else {
            None
        }
    })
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
            let style = Style::parse(mark.attr("style").unwrap_or_default());
            let colour = match style.get("color") {
                "" if mark.is("font") => mark.attr("color").unwrap_or_default(),
                colour => colour,
            };
            if colour.is_empty() {
                return None;
            }
            let style = format!("color:{colour}");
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

/// The answer's blocks. An answer without a single tag is plain text, each line a paragraph and
/// each empty line an empty one.
fn answer_blocks(answer: &str) -> Vec<Block> {
    if has_tags(answer) {
        return html::parse(answer).blocks;
    }
    answer
        .lines()
        .filter_map(|line| html::parse(line).blocks.into_iter().next())
        .collect()
}

/// Whether `text` has an HTML tag in it (a `<` right before a letter or a `/`).
fn has_tags(text: &str) -> bool {
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '<'
            && chars
                .peek()
                .is_some_and(|next| next.is_ascii_alphabetic() || *next == '/')
        {
            return true;
        }
    }
    false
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
