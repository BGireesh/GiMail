//! Autolinking, HTML and plain-text pasting, fragment insertion, and signature/quote splicing.

use std::{borrow::Cow, ops::Range};

use super::{Editor, plain};
use crate::{
    html,
    model::{Block, Content, Document, Element, Piece, Pos, Run, Selection},
    rewrite,
};

/// The links autolinking makes in one text node, by running [`exo_mail::match_link`] and then
/// again on what follows each link.
fn autolinks(text: &str) -> Vec<(Range<usize>, String)> {
    let mut found = Vec::new();
    let mut start = 0;
    while let Some((range, href)) = exo_mail::match_link(&text[start..]) {
        if range.is_empty() {
            break;
        }
        found.push((start + range.start..start + range.end, href));
        start += range.end;
    }
    found
}

/// Whether autolinking leaves `text` alone outside a plain-text paste, which it does for a text
/// node that is only an email address.
fn is_address(text: &str) -> bool {
    matches!(exo_mail::match_link(text), Some((range, href)) if range.len() == text.len() && href.starts_with("mailto:"))
}

/// `run`, with the links that `finder` finds in its text wrapped in `link(href)` as the innermost
/// mark. `finder` gives `(byte range, href)` pairs in order. This autolinks one text node, and a
/// run already in a link stays as it is.
pub(crate) fn link_run(
    run: Run,
    finder: impl Fn(&str) -> Vec<(Range<usize>, String)>,
    link: impl Fn(&str) -> Element,
) -> Vec<Run> {
    let Piece::Text(text) = &run.piece else {
        return vec![run];
    };
    if run.marks.iter().any(|mark| mark.is("a")) {
        return vec![run];
    }
    let mut out = Vec::new();
    let mut last = 0;
    for (range, href) in finder(text) {
        if range.start > last {
            out.push(Run::text(&text[last..range.start], run.marks.clone()));
        }
        let mut marks = run.marks.clone();
        marks.push(link(&href));
        out.push(Run::text(&text[range.clone()], marks));
        last = range.end;
    }
    if last < text.len() {
        out.push(Run::text(&text[last..], run.marks.clone()));
    }
    out
}

/// The link autolinking makes, with `target="_blank"`.
fn autolink_element(href: &str) -> Element {
    Element::with("a", &[("href", href), ("target", "_blank")])
}

pub(crate) fn starts_with_ignore_ascii_case(text: &str, prefix: &str) -> bool {
    text.get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
}

/// After loading, a block element without a `<br>` gets one at its end.
pub(crate) fn fix_cursors(doc: &mut Document) {
    for block in &mut doc.blocks {
        if !block.element.tag.is_empty()
            && block.is_inline()
            && !block.runs().iter().any(|run| run.piece == Piece::Break)
        {
            block.trailing_break = true;
        }
    }
}

/// Plain text as a paste makes it, with a block per line, less one trailing newline.
pub(crate) fn plain_fragment(text: &str) -> Document {
    let text = text.replace("\r\n", "\n");
    let text = text.strip_suffix('\n').unwrap_or(&text);
    let blocks = text
        .split('\n')
        .map(|line| {
            let line = plain(line);
            Block::div(
                Vec::new(),
                if line.is_empty() {
                    Vec::new()
                } else {
                    vec![Run::text(line, Vec::new())]
                },
            )
        })
        .collect();
    Document::new(blocks)
}

/// Gives `fragment` back what the sanitizer took off things the draft already held in `replaced`,
/// the blocks it goes in place of, so that markup which says what was there puts back exactly
/// that. A link gets back the `target` the editor's own links and a quoted mail's carry, and a
/// kept table gets back its markup. Nothing the draft didn't hold comes in this way.
fn keep_known(fragment: &mut Document, replaced: &[Block]) {
    let links: Vec<&Element> = replaced
        .iter()
        .flat_map(Block::runs)
        .flat_map(|run| &run.marks)
        .filter(|mark| mark.is("a") && mark.attr("target").is_some())
        .collect();
    let tables: Vec<(String, &Content)> = replaced
        .iter()
        .filter_map(|block| match &block.content {
            Content::Raw { html, .. } => Some((sanitized_table(html)?, &block.content)),
            _ => None,
        })
        .collect();
    for block in &mut fragment.blocks {
        let table = match &block.content {
            Content::Raw { html, .. } => tables
                .iter()
                .find(|(sanitized, _)| sanitized == html)
                .map(|(_, known)| (*known).clone()),
            _ => None,
        };
        if let Some(table) = table {
            block.content = table;
        }
        let Content::Inline(runs) = &mut block.content else {
            continue;
        };
        for mark in runs.iter_mut().flat_map(|run| &mut run.marks) {
            if mark.is("a")
                && mark.attr("target").is_none()
                && let Some(known) = links.iter().find(|known| is_without_target(known, mark))
            {
                *mark = (*known).clone();
            }
        }
    }
}

/// A kept table's markup as it reads once sanitized, or `None` when it's no longer one table.
fn sanitized_table(html: &str) -> Option<String> {
    let mut blocks = html::parse(&exo_mail::sanitize_fragment(html)).blocks;
    match (blocks.pop(), blocks.is_empty()) {
        (
            Some(Block {
                content: Content::Raw { html, .. },
                ..
            }),
            true,
        ) => Some(html),
        _ => None,
    }
}

/// Whether `sanitized` is `known` less its `target`.
fn is_without_target(known: &Element, sanitized: &Element) -> bool {
    known.tag == sanitized.tag
        && known
            .attrs
            .iter()
            .filter(|(name, _)| name != "target")
            .eq(sanitized.attrs.iter())
}

/// What is left to replace of `start..end` and of the `markup` that goes in its place, once the
/// signature and quoted mail the two have alike at either end are left where they are.
///
/// A rewrite's markup says such blocks as the range has them. They were read into the draft
/// without the sanitizer a replacement goes through (`…` reveals a quote as a message is shown,
/// which keeps things the sanitizer for typed and pasted text takes out, such as a tiny image or
/// a form's `target`), so putting them in again would change them. Leaving them out of the
/// replacement keeps them exact, and brings in nothing: they are the draft's own blocks.
///
/// Only whole blocks that [`rewrite::outside_text`] says are signature or quoted mail are left
/// out, with the empty lines beside them, and only when the containers around the text that is
/// replaced come out as the whole markup has them. Otherwise everything is replaced, as before.
fn without_held_ends<'a>(
    doc: &Document,
    start: Pos,
    end: Pos,
    markup: &'a str,
) -> (Pos, Pos, Cow<'a, str>) {
    let real = doc.fragment(start, end);
    let held = as_written(real.clone());
    let new = html::parse(markup).blocks;
    let (lead, trail) = held_ends(&held, &new);
    let left_out = lead + trail;
    if left_out == 0
        || left_out >= held.len()
        || left_out >= new.len()
        || !ends_stay(&real, &new, lead, trail)
    {
        return (start, end, Cow::Borrowed(markup));
    }
    let mut rest = String::new();
    html::write_blocks(&new[lead..new.len() - trail], &mut rest);
    let start = if lead > 0 {
        Pos::new(start.block + lead, 0)
    } else {
        start
    };
    let end = if trail > 0 {
        let block = end.block - trail;
        Pos::new(block, doc.blocks[block].len())
    } else {
        end
    };
    (start, end, Cow::Owned(rest))
}

/// `blocks` with every copy of a container's element as the first block in it has it, which is
/// the one that is written, and so the one markup made from the blocks reads back on every block.
/// The copies do differ: a revealed quote's elements get their empty `class` on the first block's
/// copy alone ([`crate::outgoing::add_empty_classes`]).
fn as_written(mut blocks: Vec<Block>) -> Vec<Block> {
    let mut written: std::collections::HashMap<_, Element> = std::collections::HashMap::new();
    for block in &mut blocks {
        for container in &mut block.path {
            let first = written
                .entry(container.id)
                .or_insert_with(|| container.element.clone());
            if container.element != *first {
                container.element.clone_from(first);
            }
        }
    }
    blocks
}

/// How many blocks at the start of `new`, and how many at its end, are signature or quoted mail
/// (or empty lines beside it) that `held` has in the same place, as they are.
fn held_ends(held: &[Block], new: &[Block]) -> (usize, usize) {
    let outside = rewrite::outside_text(new);
    let stays =
        |held: &Block, at: usize| (outside[at] || new[at].is_empty()) && is_same(held, &new[at]);
    let most = held.len().min(new.len());
    let mut trail = (0..most)
        .take_while(|&back| stays(&held[held.len() - 1 - back], new.len() - 1 - back))
        .count();
    // Empty lines alone are text's to replace.
    if !outside[new.len() - trail..].contains(&true) {
        trail = 0;
    }
    let mut lead = (0..most - trail)
        .take_while(|&at| stays(&held[at], at))
        .count();
    if !outside[..lead].contains(&true) {
        lead = 0;
    }
    (lead, trail)
}

/// Whether two blocks read the same: the same elements around them, and the same content.
fn is_same(a: &Block, b: &Block) -> bool {
    a.element == b.element
        && a.content == b.content
        && a.trailing_break == b.trailing_break
        && a.path.len() == b.path.len()
        && alike(a, b) == a.path.len()
}

/// How many containers, outermost first, `a` and `b` are both in.
fn shared(a: &Block, b: &Block) -> usize {
    let both = a.path.iter().zip(&b.path);
    both.take_while(|(a, b)| a.id == b.id).count()
}

/// How many containers of `a`, outermost first, are like the one `b` is in at the same depth,
/// which is how deep [`Document::merge_edge`] joins the two.
fn alike(a: &Block, b: &Block) -> usize {
    let both = a.path.iter().zip(&b.path);
    both.take_while(|(a, b)| a.element == b.element).count()
}

/// Whether replacing only the middle of `real` (all but its first `lead` and last `trail`
/// blocks) with the middle of `new` leaves the blocks left out in the containers they share
/// with the text in `new`.
///
/// `real` is the range as the document holds it, each block with its own copy of a container's
/// element, because those copies are what [`replace_range`] compares when it joins containers.
/// They can differ from what is written ([`as_written`]), and a container the markup has once
/// would then come out as two. This says no to that, and everything is replaced instead.
fn ends_stay(real: &[Block], new: &[Block], lead: usize, trail: usize) -> bool {
    let old = &real[lead..real.len() - trail];
    let rest = &new[lead..new.len() - trail];
    let (Some(old_first), Some(old_last)) = (old.first(), old.last()) else {
        return false;
    };
    let (Some(first), Some(last)) = (rest.first(), rest.last()) else {
        return false;
    };
    // A lone line with no containers becomes text of the range's first line, in its containers.
    if rest.len() == 1 && first.path.is_empty() && first.is_inline() {
        return old_first.path.is_empty();
    }
    // How deep the text's first line joins the containers the range's first line was in, and
    // its last line those of the range's last line. A container joined at one end is joined for
    // every line of the text in it, so the other end is in it too where both ends shared it.
    let head = alike(first, old_first);
    let tail = alike(last, old_last);
    let across = shared(first, last).min(shared(old_first, old_last));
    // The first line shares with the block before it what the range's first line shared.
    if lead > 0 {
        let joined = head.max(tail.min(across));
        if joined.min(shared(&real[lead - 1], old_first)) != shared(&new[lead - 1], first) {
            return false;
        }
    }
    // And the last line, with the block after it.
    if trail > 0 {
        let (was_next, next) = (&real[real.len() - trail], &new[new.len() - trail]);
        let joined = tail.max(head.min(across));
        if joined.min(shared(old_last, was_next)) != shared(last, next) {
            return false;
        }
    }
    true
}

/// Whether the body ends in a plain line to type on, which [`Document::ensure_bottom_line`]
/// leaves as it is.
fn ends_in_line(doc: &Document) -> bool {
    doc.blocks.last().is_some_and(|last| {
        last.path.is_empty() && !last.element.tag.is_empty() && last.is_inline()
    })
}

/// Whether line `next` can go on the end of line `previous`: both hold text, in the same
/// containers.
fn joins(previous: &Block, next: &Block) -> bool {
    previous.is_inline() && next.is_inline() && previous.path == next.path
}

/// Puts line `index` on the end of the line before it, which takes its closing `<br>`, and
/// returns where in that line the two meet. Unlike [`Document::merge_with_previous`], it joins no
/// containers.
fn join_lines(blocks: &mut Vec<Block>, index: usize) -> usize {
    let next = blocks.remove(index);
    let previous = &mut blocks[index - 1];
    let offset = previous.len();
    previous.insert(offset, next.runs().to_vec());
    previous.trailing_break = next.trailing_break;
    offset
}

/// Makes the no-break space at `offset` of `block` a plain one, where a plain one is written as
/// one. Markup cut out of a line has a no-break space where it starts or ends with a space (a
/// plain one would collapse there), and back in the line that space is between words again.
fn soften_space(block: &mut Block, offset: usize) {
    if block.in_code() {
        return;
    }
    let Content::Inline(runs) = &mut block.content else {
        return;
    };
    // The run `offset` is in, and where in it.
    let mut before = 0;
    let found = runs.iter().enumerate().find_map(|(index, run)| {
        let inner = offset.checked_sub(before)?;
        before += run.piece.len();
        (offset < before).then_some((index, inner))
    });
    let Some((index, inner)) = found else {
        return;
    };
    let Piece::Text(text) = &runs[index].piece else {
        return;
    };
    let Some((at, '\u{A0}')) = text.char_indices().nth(inner) else {
        return;
    };
    let mut softened = text.clone();
    softened.replace_range(at..at + '\u{A0}'.len_utf8(), " ");
    let hard = std::mem::replace(&mut runs[index].piece, Piece::Text(softened));
    if html::space_kinds(runs)[offset] {
        runs[index].piece = hard;
    }
}

/// Puts `blocks` in `doc` where `start..end` is, and returns where they end.
///
/// Each block stays in the containers it comes in, and in no others. At either end, a container
/// alike the one the range started or ended in at the same depth is that container, so a list
/// item goes back into the list it was cut from and not into a list of its own, nor a list inside
/// that list. What's left of the range's first line then takes the first block's text where the
/// two are in the same containers, and the last block takes what's left of the range's last
/// line. A lone line of inline content with no containers is text for the range's first line.
fn replace_range(doc: &mut Document, start: Pos, end: Pos, mut blocks: Vec<Block>) -> Pos {
    let inline = match blocks.as_slice() {
        [only] if only.path.is_empty() && only.is_inline() => Some(only.runs().to_vec()),
        _ => None,
    };
    if let Some(runs) = inline {
        // The range's first line, holding the text instead of what it held. Where that is a
        // table or a rule, a line of its own beside it.
        let first = &doc.blocks[start.block];
        let mut line = if first.is_inline() {
            first.clone()
        } else {
            Block::div(first.path.clone(), Vec::new())
        };
        line.content = Content::Inline(runs);
        blocks = vec![line];
    } else {
        // The markup's containers are new elements, whatever ids its reader gave them.
        let mut ids = std::collections::HashMap::new();
        for container in blocks.iter_mut().flat_map(|block| &mut block.path) {
            container.id = *ids.entry(container.id).or_insert_with(|| doc.fresh_id());
        }
    }
    let starts_with_text = blocks
        .first()
        .is_some_and(|block| block.is_inline() && !block.is_empty());
    let ends_with_text = blocks
        .last()
        .is_some_and(|block| block.is_inline() && !block.is_empty());
    let count = blocks.len();
    // What the range leaves of its first and last blocks. Each goes in even when nothing is
    // left of it, for the fragment to find the containers it was in, and is taken out after.
    let mut head = doc.blocks[start.block].clone();
    let keeps_head = start.offset > 0;
    if head.is_inline() {
        let len = head.len();
        head.remove(start.offset..len);
    }
    let mut tail = doc.blocks[end.block].clone();
    let keeps_tail = end.offset < tail.len();
    if tail.is_inline() {
        tail.remove(0..end.offset);
    }
    doc.blocks.splice(
        start.block..=end.block,
        std::iter::once(head)
            .chain(blocks)
            .chain(std::iter::once(tail)),
    );
    let head_at = start.block;
    let first = head_at + 1;
    let last = head_at + count;
    let tail_at = last + 1;
    doc.merge_edge(tail_at);
    doc.merge_edge(first);
    let mut after = Pos::new(last, doc.blocks[last].len());
    if !keeps_tail {
        doc.blocks.remove(tail_at);
    } else if joins(&doc.blocks[last], &doc.blocks[tail_at]) {
        join_lines(&mut doc.blocks, tail_at);
    }
    let mut joined = None;
    if !keeps_head {
        doc.blocks.remove(head_at);
        after.block -= 1;
    } else if joins(&doc.blocks[head_at], &doc.blocks[first]) {
        let offset = join_lines(&mut doc.blocks, first);
        if after.block == first {
            after.offset += offset;
        }
        after.block -= 1;
        joined = Some(offset);
    }
    if starts_with_text && let Some(offset) = joined {
        soften_space(&mut doc.blocks[head_at], offset);
    }
    if ends_with_text && after.offset > 0 {
        soften_space(&mut doc.blocks[after.block], after.offset - 1);
    }
    // A list or quote the fragment went into the middle of without joining it is two now.
    doc.split_broken_containers();
    after
}

impl Editor {
    /// Links URLs in the run before the caret, on Space and Enter (a text that is only an email
    /// address is left alone).
    pub(super) fn autolink(&mut self) {
        let caret = self.caret();
        let block = &mut self.doc.blocks[caret.block];
        // The text node the caret is in, which is the run that ends at (or holds) the caret.
        let mut end = 0;
        let Some(index) = block.runs().iter().position(|run| {
            let start = end;
            end += run.piece.len();
            caret.offset > start && caret.offset <= end
        }) else {
            return;
        };
        if matches!(&block.runs()[index].piece, Piece::Text(text) if is_address(text)) {
            return;
        }
        let runs = block.runs_mut();
        let linked = link_run(runs.remove(index), autolinks, autolink_element);
        runs.splice(index..index, linked);
        crate::model::normalize(runs);
    }

    // Paste and insertion

    /// Pastes HTML at the selection, through the paste cleanup. Its `data:` images become the
    /// draft's inline attachments ([`Self::take_uploads`]).
    pub fn paste_html(&mut self, markup: &str) {
        let fragment = self.pasted_html(markup);
        self.insert_fragment(fragment, false);
    }

    /// `markup` cleaned as a paste is, with its `data:` images taken as the draft's.
    pub(crate) fn pasted_html(&mut self, markup: &str) -> Document {
        let mut fragment = html::parse_paste(&exo_mail::sanitize_fragment(
            &exo_mail::prepare_paste(markup),
        ));
        self.take_pasted_images(&mut fragment);
        fragment
    }

    /// Pastes plain text as a block per line, less one trailing newline. A single URL pasted over
    /// a selection links it instead, rewriting a link's text that showed its old URL
    /// ([`Self::relink`]).
    pub fn paste_text(&mut self, text: &str) {
        let trimmed = text.trim();
        if !self.selection.is_collapsed()
            && !trimmed.is_empty()
            && !trimmed.contains(char::is_whitespace)
            && (starts_with_ignore_ascii_case(trimmed, "http://")
                || starts_with_ignore_ascii_case(trimmed, "https://")
                || starts_with_ignore_ascii_case(trimmed, "www."))
        {
            if !self.relink(trimmed) {
                self.set_link(trimmed);
            }
            return;
        }
        self.insert_fragment(plain_fragment(text), true);
    }

    /// Inserts a document fragment at the selection. Its URLs are linked (a text that is only an
    /// email address too if `emails`, as for plain text), and its blocks get their trailing
    /// `<br>`. Its first block's content joins the caret's line, and the rest of that line joins
    /// the end of its last block.
    pub(crate) fn insert_fragment(&mut self, mut fragment: Document, emails: bool) {
        for block in &mut fragment.blocks {
            if let Content::Inline(runs) = &mut block.content {
                *runs = std::mem::take(runs)
                    .into_iter()
                    .flat_map(|run| {
                        let address =
                            !emails && matches!(&run.piece, Piece::Text(text) if is_address(text));
                        if address {
                            vec![run]
                        } else {
                            link_run(run, autolinks, autolink_element)
                        }
                    })
                    .collect();
            }
        }
        fix_cursors(&mut fragment);
        self.undo.save(&self.doc, self.selection);
        self.delete_selection();
        self.place_fragment(fragment);
    }

    /// Puts `fragment`'s blocks in at the caret, leaving the caret after them. Returns how many
    /// blocks were added before the blocks following the caret (excluding any bottom line appended
    /// at the document's end), and whether the remainder of the caret's original block stayed
    /// merged into the caret's ending block.
    pub(super) fn place_fragment(&mut self, fragment: Document) -> (usize, bool) {
        let before = self.doc.blocks.len();
        let was_inline = self.doc.blocks[self.caret().block].is_inline();
        let caret = self.caret_for_text();
        let mut blocks = fragment.blocks;
        let marks = self.typing_marks();
        let inline_only = blocks.len() == 1 && blocks[0].path.is_empty() && blocks[0].is_inline();
        if inline_only {
            let mut runs = blocks.remove(0).runs().to_vec();
            for run in &mut runs {
                // A pasted link inside a link replaces it, because HTML can't nest links.
                let linked = run.marks.iter().any(|mark| mark.is("a"));
                run.marks.splice(
                    0..0,
                    marks
                        .iter()
                        .filter(|mark| !(linked && mark.is("a")))
                        .cloned(),
                );
            }
            let len: usize = runs.iter().map(|run| run.piece.len()).sum();
            self.doc.blocks[caret.block].insert(caret.offset, runs);
            self.collapse_to(Pos::new(caret.block, caret.offset + len));
            self.changed();
            return (self.doc.blocks.len() - before, was_inline);
        }
        // Split the line and put the fragment's blocks between the halves, in its containers.
        let after = self.doc.split(caret);
        let base_path = self.doc.blocks[caret.block].path.clone();
        let mut ids = std::collections::HashMap::new();
        let inserted: Vec<Block> = blocks
            .into_iter()
            .map(|mut block| {
                for container in &mut block.path {
                    container.id = *ids
                        .entry(container.id)
                        .or_insert_with(|| self.doc.fresh_id());
                }
                block.path.splice(0..0, base_path.iter().cloned());
                block
            })
            .collect();
        let count = inserted.len();
        self.doc.blocks.splice(after.block..after.block, inserted);
        let last = after.block + count - 1;
        // The first and last fragment blocks join the line's halves when they're plain lines.
        let end = Pos::new(last, self.doc.blocks[last].len());
        let mut caret_at = end;
        let mut tail_merged = false;
        if self.doc.blocks[last + 1].path == self.doc.blocks[last].path
            && self.doc.blocks[last].is_inline()
        {
            caret_at = self.doc.merge_with_previous(last + 1);
            tail_merged = true;
        }
        if self.doc.blocks[after.block].path == self.doc.blocks[caret.block].path
            && self.doc.blocks[after.block].is_inline()
        {
            let joined = self.doc.merge_with_previous(after.block);
            if caret_at.block == after.block {
                caret_at = Pos::new(joined.block, joined.offset + caret_at.offset);
            } else {
                caret_at.block -= 1;
            }
        }
        if self.doc.blocks[caret.block].is_empty()
            && caret.block + 1 < self.doc.blocks.len()
            && self.doc.blocks[caret.block].path == base_path
            && caret_at.block > caret.block
        {
            self.doc.blocks.remove(caret.block);
            caret_at.block -= 1;
        }
        let added = self.doc.blocks.len() - before;
        self.doc.ensure_bottom_line();
        self.collapse_to(self.doc.clamp(caret_at));
        self.changed();
        (added, was_inline && tail_merged)
    }

    /// Inserts an already-built HTML fragment at the caret (a snippet's body) in one undo step.
    pub fn insert_html(&mut self, markup: &str) {
        let fragment = html::parse(&exo_mail::sanitize_fragment(markup));
        self.insert_fragment(fragment, false);
    }

    /// Puts `markup` in place of `range`, in one undo step that brings back the text, its
    /// formatting and the selection (an AI rewrite of that text, accepted). The caret is left
    /// after what went in.
    ///
    /// The markup is sanitized as [`Self::insert_html`] sanitizes it, and is otherwise put in as
    /// it is, which a paste isn't: it takes no formatting from the text before it, its bare
    /// addresses stay text, and each of its blocks is in the lists and quotes the markup puts it
    /// in, joined to those the range was in and never nested in them. So `range` replaced with
    /// its own [`Self::selection_markup`] leaves the body's HTML as it was.
    ///
    /// The signature and quoted mail at either end of the markup that `range` holds there
    /// already, block for block, aren't replaced at all, so they stay exactly as they are (a
    /// revealed quote holds things the sanitizer would take out). The caret is then left after
    /// the text that went in, before them.
    pub fn replace_with_html(&mut self, range: Selection, markup: &str) {
        let (start, end) = (self.snap(range.start()), self.snap(range.end()));
        let (start, end) = self.doc.trim_atoms(start, end);
        let (start, end, markup) = without_held_ends(&self.doc, start, end, markup);
        let mut fragment = html::parse(&exo_mail::sanitize_fragment(&markup));
        keep_known(&mut fragment, &self.doc.fragment(start, end));
        // A body that ended in a line to type on still does. One that didn't (a draft opened
        // with its quote at the end) isn't given one, or its HTML would change.
        let bottom_line = ends_in_line(&self.doc);
        self.undo.save(&self.doc, self.selection);
        let after = replace_range(&mut self.doc, start, end, fragment.blocks);
        if bottom_line {
            self.doc.ensure_bottom_line();
        }
        self.image_focus = None;
        self.pending = None;
        self.replacement = None;
        self.auto_list = None;
        self.trigger = None;
        self.collapse_to(self.doc.clamp(after));
        self.changed();
    }

    /// Opens the quote and signature into the body ("…"). The body is rebuilt around them
    /// ([`outgoing::inlined`](crate::outgoing::inlined)) and undo starts over. `signature` is the
    /// signature block ([`crate::outgoing::signature`]), and `quote` is the reply or forward
    /// quote, or `None` for new mail.
    ///
    /// This doesn't sanitize, so `target="_blank"` stays on the quote's links. Both parts must
    /// already be sanitized, as for [`outgoing::html`](crate::outgoing::html).
    pub fn reveal_quoted(&mut self, signature: Option<&str>, quote: Option<&str>) {
        let mut doc = html::parse(&crate::outgoing::inlined(&self.html(), signature, quote));
        fix_cursors(&mut doc);
        // The empty classes outgoing HTML has on what shows text.
        crate::outgoing::add_empty_classes(&mut doc.blocks);
        self.replace_document(doc);
    }

    /// Swaps the signature, for a From changed after "…" was opened. The signature block that
    /// draft `draft_id` put in the body becomes `new`, unless its text no longer reads as `old` (it
    /// was edited), in which case it's left alone. Both are [`crate::outgoing::signature`] blocks.
    /// Undo starts over. Returns whether it was swapped.
    pub fn switch_signature(&mut self, draft_id: &str, old: &str, new: &str) -> bool {
        let has_id = |block: &Block| {
            block.element.attr("data-signature-draft-id") == Some(draft_id)
                || block
                    .path
                    .iter()
                    .any(|c| c.element.attr("data-signature-draft-id") == Some(draft_id))
        };
        let Some(start) = self.doc.blocks.iter().position(&has_id) else {
            return false;
        };
        let end = start
            + self.doc.blocks[start..]
                .iter()
                .take_while(|block| has_id(block))
                .count();
        // Their text without whitespace, which is what's compared.
        let squashed = |blocks: &[Block]| -> String {
            blocks
                .iter()
                .flat_map(|block| match &block.content {
                    Content::Raw { text, .. } => {
                        format!("\u{FFFC}{text}").chars().collect::<Vec<_>>()
                    }
                    _ => block.text().chars().collect::<Vec<_>>(),
                })
                .filter(|ch| !ch.is_whitespace())
                .collect()
        };
        let old_blocks = if old.trim().is_empty() {
            Vec::new()
        } else {
            html::parse(old).blocks
        };
        if squashed(&self.doc.blocks[start..end]) != squashed(&old_blocks) {
            return false;
        }
        let first = &self.doc.blocks[start];
        let outer_path: Vec<crate::model::Container> = match first
            .path
            .iter()
            .position(|c| c.element.attr("data-signature-draft-id") == Some(draft_id))
        {
            Some(depth) => first.path[..depth].to_vec(),
            None => first.path.clone(),
        };
        let mut replacement = if new.trim().is_empty() {
            Vec::new()
        } else {
            let mut parsed = html::parse(new);
            fix_cursors(&mut parsed);
            crate::outgoing::add_empty_classes(&mut parsed.blocks);
            parsed.blocks
        };
        let mut ids = std::collections::HashMap::new();
        for block in &mut replacement {
            for container in &mut block.path {
                container.id = *ids
                    .entry(container.id)
                    .or_insert_with(|| self.doc.fresh_id());
            }
            block.path.splice(0..0, outer_path.iter().cloned());
        }
        let removed = end - start;
        let added = replacement.len();
        self.doc.blocks.splice(start..end, replacement);
        if self.doc.blocks.is_empty() {
            self.doc.blocks.push(Block::empty(Vec::new()));
        }
        let map_pos = |pos: Pos| -> Pos {
            if pos.block < start {
                pos
            } else if pos.block >= end {
                Pos::new((pos.block - removed) + added, pos.offset)
            } else {
                Pos::new(start, 0)
            }
        };
        self.selection = Selection::new(
            self.snap(map_pos(self.selection.anchor)),
            self.snap(map_pos(self.selection.focus)),
        );
        self.image_focus = None;
        self.pending = None;
        self.replacement = None;
        self.trigger = None;
        self.ghost = None;
        self.undo.reset(&self.doc, self.selection);
        self.touch();
        true
    }
}

#[cfg(test)]
mod tests {
    use crate::{Editor, Pos, Selection, blocks::QUOTE_STYLE, outgoing, rewrite};

    /// An editor on `body` with `start..end` replaced by `markup`, and the body before.
    fn replaced(body: &str, start: Pos, end: Pos, markup: &str) -> (Editor, String) {
        let mut editor = Editor::from_html(body);
        let before = editor.html();
        let range = Selection::new(start, end);
        editor.set_selection(range);
        editor.replace_with_html(range, markup);
        (editor, before)
    }

    /// Replaces `start..end` of `editor` with its own markup, which must leave the body as it was.
    fn round_trip(mut editor: Editor, start: Pos, end: Pos) -> Editor {
        let before = editor.html();
        let range = Selection::new(start, end);
        editor.set_selection(range);
        let markup = editor.selection_markup();
        editor.replace_with_html(range, &markup);
        assert_eq!(editor.html(), before, "replaced with {markup}");
        editor
    }

    /// Two list items, two quoted lines and a plain line.
    fn list_and_quote() -> String {
        format!(
            r#"<ul><li>one</li><li>two</li></ul><blockquote style="{QUOTE_STYLE}"><div>three</div><div>four</div></blockquote><div>five</div>"#
        )
    }

    #[test]
    fn replacing_part_of_a_list_item_leaves_one_list() {
        let (editor, _) = replaced(
            "<ul><li>one two three</li><li>four</li></ul>",
            Pos::new(0, 4),
            Pos::new(0, 7),
            "<ul><li>2</li></ul>",
        );
        assert_eq!(
            editor.html(),
            "<ul><li>one 2 three<br></li><li>four<br></li></ul>"
        );
        assert_eq!(editor.selection(), Selection::caret(Pos::new(0, 5)));
    }

    #[test]
    fn replacing_part_of_a_quoted_line_leaves_one_quote() {
        let body = format!(
            r#"<blockquote style="{QUOTE_STYLE}"><div>one two three</div><div>four</div></blockquote><div><br></div>"#
        );
        let markup = format!(r#"<blockquote style="{QUOTE_STYLE}"><div>2</div></blockquote>"#);
        let (editor, _) = replaced(&body, Pos::new(0, 4), Pos::new(0, 7), &markup);
        assert_eq!(
            editor.html(),
            format!(
                r#"<blockquote style="{QUOTE_STYLE}"><div>one 2 three<br></div><div>four<br></div></blockquote><div><br></div>"#
            )
        );
    }

    #[test]
    fn replacing_across_plain_lines_joins_the_ends_of_both() {
        let (editor, _) = replaced(
            "<div>first line</div><div>second line</div><div>third</div>",
            Pos::new(0, 6),
            Pos::new(1, 6),
            "<div>row<br></div><div>next<br></div>",
        );
        assert_eq!(
            editor.html(),
            "<div>first row<br></div><div>next line<br></div><div>third<br></div>"
        );
        assert_eq!(editor.selection(), Selection::caret(Pos::new(1, 4)));
    }

    #[test]
    fn replacing_whole_lines_with_more_lines_leaves_no_empty_line() {
        let (editor, _) = replaced(
            "<div>one</div><div>two</div><div>three</div>",
            Pos::new(0, 0),
            Pos::new(1, 3),
            "<div>a<br></div><div>b<br></div><div>c<br></div>",
        );
        assert_eq!(
            editor.html(),
            "<div>a<br></div><div>b<br></div><div>c<br></div><div>three<br></div>"
        );
    }

    #[test]
    fn a_list_put_in_a_plain_line_is_not_nested_and_splits_the_line() {
        let (editor, _) = replaced(
            "<div>before middle after</div>",
            Pos::new(0, 7),
            Pos::new(0, 13),
            "<ul><li>a</li><li>b</li></ul>",
        );
        assert_eq!(
            editor.html(),
            "<div>before&nbsp;<br></div><ul><li>a</li><li>b</li></ul><div>&nbsp;after<br></div>"
        );
    }

    #[test]
    fn plain_lines_put_in_place_of_a_list_item_split_the_list_in_two() {
        let (editor, _) = replaced(
            "<ul><li>one</li><li>two</li><li>three</li></ul>",
            Pos::new(1, 0),
            Pos::new(1, 3),
            "<div>plain</div><div>more</div>",
        );
        assert_eq!(
            editor.html(),
            "<ul><li>one<br></li></ul><div>plain</div><div>more</div><ul><li>three<br></li></ul>"
        );
        let lists: Vec<_> = editor
            .document()
            .blocks
            .iter()
            .map(|block| block.path.first().map(|list| list.id))
            .collect();
        assert_ne!(lists[0], lists[3], "the two lists are two elements");
    }

    #[test]
    fn one_line_of_markup_with_no_list_or_quote_is_text_for_the_line_it_replaces() {
        let (editor, _) = replaced(
            "<ul><li>one</li><li>two</li><li>three</li></ul>",
            Pos::new(1, 0),
            Pos::new(1, 3),
            "<div>plain</div>",
        );
        assert_eq!(
            editor.html(),
            "<ul><li>one<br></li><li>plain<br></li><li>three<br></li></ul>"
        );
    }

    #[test]
    fn one_undo_brings_back_the_text_its_formatting_and_the_selection() {
        let mut editor = Editor::from_html("<div>say <b>hello</b> <i>there</i> now</div>");
        editor.set_selection(Selection::caret(Pos::new(0, 19)));
        editor.type_text("!");
        let before = editor.html();
        let range = Selection::new(Pos::new(0, 4), Pos::new(0, 15));
        editor.set_selection(range);
        editor.replace_with_html(range, "hi all");
        assert_eq!(editor.html(), "<div>say hi all now!<br></div>");
        editor.undo();
        assert_eq!(editor.html(), before);
        assert_eq!(editor.selection(), range);
        editor.redo();
        assert_eq!(editor.html(), "<div>say hi all now!<br></div>");
        editor.undo();
        editor.undo();
        assert_eq!(
            editor.html(),
            "<div>say <b>hello</b> <i>there</i> now<br></div>",
            "the step before it is the typing"
        );
    }

    #[test]
    fn a_bare_address_in_the_markup_is_not_linked() {
        let (editor, _) = replaced(
            "<div>see the site</div>",
            Pos::new(0, 4),
            Pos::new(0, 12),
            "https://example.com or www.example.org or sam@example.com",
        );
        assert_eq!(
            editor.html(),
            "<div>see https://example.com or www.example.org or sam@example.com<br></div>"
        );
        let (editor, _) = replaced(
            "<div>one</div><div>two</div>",
            Pos::new(0, 0),
            Pos::new(1, 3),
            "<div>https://example.com</div><div>sam@example.com</div>",
        );
        assert!(!editor.html().contains("<a"), "{}", editor.html());
    }

    #[test]
    fn formatting_before_the_range_is_not_added_to_the_markup() {
        let (editor, _) = replaced(
            "<div><b>bold</b>plain</div>",
            Pos::new(0, 4),
            Pos::new(0, 9),
            "text",
        );
        assert_eq!(editor.html(), "<div><b>bold</b>text<br></div>");
        // Nor formatting chosen for the next typed text (⌘B on a caret).
        let mut editor = Editor::from_html("<div>one two</div>");
        editor.set_selection(Selection::caret(Pos::new(0, 3)));
        editor.toggle_format(crate::Format::Bold);
        editor.replace_with_html(Selection::new(Pos::new(0, 4), Pos::new(0, 7)), "2");
        assert_eq!(editor.html(), "<div>one 2<br></div>");
    }

    #[test]
    fn the_markup_is_sanitized() {
        let (editor, _) = replaced(
            "<div>one two</div>",
            Pos::new(0, 4),
            Pos::new(0, 7),
            r#"<a href="javascript:alert(1)" onclick="x()">2</a><script>x()</script>"#,
        );
        let html = editor.html();
        assert!(
            !html.contains("javascript") && !html.contains("onclick") && !html.contains("script"),
            "{html}"
        );
    }

    #[test]
    fn empty_markup_only_removes_the_range() {
        let (editor, _) = replaced("<div>one two</div>", Pos::new(0, 3), Pos::new(0, 7), "");
        assert_eq!(editor.html(), "<div>one<br></div>");
        let (editor, _) = replaced(
            "<div>one</div><div>two</div><div>three</div>",
            Pos::new(0, 1),
            Pos::new(2, 4),
            "",
        );
        assert_eq!(editor.html(), "<div>oe<br></div>");
    }

    #[test]
    fn plain_lines_come_back_as_they_were() {
        let body = "<div>one two</div><div>three four</div><div>five</div>";
        // Inside one line, across lines, whole lines, and the whole body.
        round_trip(Editor::from_html(body), Pos::new(0, 4), Pos::new(0, 7));
        round_trip(Editor::from_html(body), Pos::new(0, 4), Pos::new(1, 5));
        round_trip(Editor::from_html(body), Pos::new(0, 0), Pos::new(1, 10));
        round_trip(Editor::from_html(body), Pos::new(0, 0), Pos::new(2, 4));
        // From a line's end to the next line's start.
        round_trip(Editor::from_html(body), Pos::new(0, 7), Pos::new(1, 0));
    }

    #[test]
    fn a_range_that_starts_or_ends_with_a_space_comes_back_as_it_was() {
        let body = "<div>one two</div><div>three four</div><div>five</div>";
        round_trip(Editor::from_html(body), Pos::new(0, 3), Pos::new(0, 7));
        round_trip(Editor::from_html(body), Pos::new(0, 0), Pos::new(0, 4));
        round_trip(Editor::from_html(body), Pos::new(0, 3), Pos::new(1, 6));
    }

    #[test]
    fn typed_lines_come_back_as_they_were() {
        // Typed lines have no closing `<br>` on the last of them, and an empty class on the first.
        let mut editor = Editor::new();
        editor.type_text("one two\nthree four");
        let editor = round_trip(editor, Pos::new(0, 4), Pos::new(1, 5));
        let editor = round_trip(editor, Pos::new(0, 0), Pos::new(1, 10));
        round_trip(editor, Pos::new(1, 6), Pos::new(1, 10));
    }

    #[test]
    fn a_list_comes_back_as_it_was() {
        let body = "<ul><li>one</li><li>two</li><li>three</li></ul>";
        round_trip(Editor::from_html(body), Pos::new(0, 0), Pos::new(2, 5));
        round_trip(Editor::from_html(body), Pos::new(0, 0), Pos::new(1, 3));
        round_trip(Editor::from_html(body), Pos::new(0, 1), Pos::new(2, 2));
        // A nested list, and a numbered one made by the editor.
        let nested = "<ul><li>one</li><ul><li>two</li><li>three</li></ul><li>four</li></ul>";
        round_trip(Editor::from_html(nested), Pos::new(0, 1), Pos::new(2, 2));
        round_trip(Editor::from_html(nested), Pos::new(1, 0), Pos::new(3, 4));
        let mut editor = Editor::from_html("<div>one</div><div>two</div><div>three</div>");
        editor.select_all();
        editor.toggle_list(true);
        round_trip(editor, Pos::new(0, 1), Pos::new(1, 2));
    }

    #[test]
    fn part_of_a_list_item_comes_back_as_it_was() {
        let body = "<ul><li>one</li><li>two too</li><li>three</li></ul><div>after</div>";
        round_trip(Editor::from_html(body), Pos::new(1, 1), Pos::new(1, 2));
        round_trip(Editor::from_html(body), Pos::new(1, 0), Pos::new(1, 3));
        round_trip(Editor::from_html(body), Pos::new(1, 3), Pos::new(1, 7));
        let editor = round_trip(Editor::from_html(body), Pos::new(1, 0), Pos::new(1, 7));
        assert_eq!(editor.html().matches("<ul>").count(), 1);
    }

    #[test]
    fn two_lists_side_by_side_stay_two() {
        let body = "<div>one</div><ul><li>two</li></ul><ul><li>three</li></ul>";
        round_trip(Editor::from_html(body), Pos::new(0, 0), Pos::new(1, 3));
        round_trip(Editor::from_html(body), Pos::new(2, 0), Pos::new(2, 5));
    }

    #[test]
    fn a_quote_comes_back_as_it_was() {
        let body = format!(
            r#"<div>before</div><blockquote style="{QUOTE_STYLE}"><div>one two</div><div>three</div></blockquote><div>after</div>"#
        );
        round_trip(Editor::from_html(&body), Pos::new(1, 4), Pos::new(1, 7));
        round_trip(Editor::from_html(&body), Pos::new(1, 2), Pos::new(2, 3));
        round_trip(Editor::from_html(&body), Pos::new(1, 0), Pos::new(2, 5));
        round_trip(Editor::from_html(&body), Pos::new(0, 3), Pos::new(3, 2));
        // One the editor made.
        let mut editor = Editor::from_html("<div>one</div><div>two</div><div>three</div>");
        editor.set_selection(Selection::new(Pos::new(0, 0), Pos::new(1, 3)));
        editor.toggle_quote();
        round_trip(editor, Pos::new(0, 1), Pos::new(1, 2));
    }

    #[test]
    fn a_list_and_a_quote_together_come_back_as_they_were() {
        let body = list_and_quote();
        round_trip(Editor::from_html(&body), Pos::new(0, 1), Pos::new(3, 2));
        round_trip(Editor::from_html(&body), Pos::new(0, 0), Pos::new(3, 4));
        round_trip(Editor::from_html(&body), Pos::new(1, 0), Pos::new(2, 5));
        round_trip(Editor::from_html(&body), Pos::new(1, 2), Pos::new(4, 2));
        round_trip(Editor::from_html(&body), Pos::new(0, 0), Pos::new(4, 4));
    }

    #[test]
    fn a_link_alone_comes_back_as_it_was() {
        // A link the editor made carries `target="_blank"`, which the sanitizer takes off.
        let mut editor = Editor::from_html("<div>go here now</div>");
        editor.set_selection(Selection::new(Pos::new(0, 3), Pos::new(0, 7)));
        editor.set_link("https://example.com/");
        assert!(editor.html().contains(r#"target="_blank""#));
        let editor = round_trip(editor, Pos::new(0, 3), Pos::new(0, 7));
        let editor = round_trip(editor, Pos::new(0, 4), Pos::new(0, 6));
        round_trip(editor, Pos::new(0, 0), Pos::new(0, 11));
        // And one a draft was loaded with has none to give back.
        round_trip(
            Editor::from_html(r#"<div>go <a href="https://example.com/">here</a> now</div>"#),
            Pos::new(0, 3),
            Pos::new(0, 7),
        );
    }

    #[test]
    fn a_link_the_draft_did_not_hold_gets_no_target() {
        let mut editor = Editor::from_html("<div>go here now</div>");
        editor.set_selection(Selection::new(Pos::new(0, 3), Pos::new(0, 7)));
        editor.set_link("https://example.com/");
        editor.replace_with_html(
            Selection::new(Pos::new(0, 3), Pos::new(0, 7)),
            r#"<a href="https://example.org/" target="_blank">there</a>"#,
        );
        assert_eq!(
            editor.html(),
            r#"<div>go <a href="https://example.org/">there</a> now<br></div>"#
        );
    }

    #[test]
    fn a_table_and_a_rule_come_back_as_they_were() {
        let body = concat!(
            "<div>one</div><table><tbody><tr><td>cell</td></tr></tbody></table>",
            "<div><hr></div><div>two</div>"
        );
        round_trip(Editor::from_html(body), Pos::new(0, 1), Pos::new(3, 2));
        round_trip(Editor::from_html(body), Pos::new(0, 0), Pos::new(3, 3));
        round_trip(Editor::from_html(body), Pos::new(1, 0), Pos::new(2, 1));
    }

    /// A quoted mail as a message's pipeline leaves it, which is how `…` reveals it: links
    /// with a `target`, and a sender's tiny image, which the sanitizer for typed and pasted
    /// text takes out.
    fn quote_with_a_pixel() -> String {
        concat!(
            r#"<div class="gmail_quote">On Tue, Nov 17, 2026 at 8:31 AM, Tom Becker "#,
            r#"<span dir="ltr">&lt;<a href="mailto:tom@example.com" target="_blank" "#,
            r#"rel="noopener noreferrer">tom@example.com</a>&gt;</span> wrote:<br/>"#,
            r#"<blockquote class="gmail_quote" style="margin:0 0 0 .8ex;border-left:1px #ccc "#,
            r#"solid;padding-left:1ex"><div>Heads up, see "#,
            r#"<a href="https://example.com/crit" target="_blank" rel="noopener noreferrer">"#,
            r#"the notes</a>.<img src="https://track.example.com/open.gif" width="1" "#,
            r#"height="1"></div><table><tbody><tr><td>"#,
            r#"<a href="https://example.com/room" target="_blank" rel="noopener noreferrer">"#,
            "Room 4</a></td></tr></tbody></table><div>Tom</div></blockquote></div>",
        )
        .to_owned()
    }

    /// Accepts a rewrite of everything in `editor` that turns `old` into `new`, the way the
    /// panel does: the selection's markup is prepared, the answer is restored, and the result
    /// goes in place of the selection. Returns what was sent.
    fn accept_rewrite_of_everything(editor: &mut Editor, old: &str, new: &str) -> String {
        editor.select_all();
        let range = editor.selection();
        let prepared = rewrite::prepare(&editor.selection_markup());
        let sent = prepared.html().to_owned();
        assert!(sent.contains(old), "the text to rewrite is sent");
        let markup =
            rewrite::restore(&sent.replace(old, new), &prepared).expect("the answer has text");
        editor.replace_with_html(range, &markup);
        sent
    }

    #[test]
    fn accepting_a_rewrite_of_a_whole_draft_leaves_its_quoted_mail_exactly_as_it_was() {
        let (old, new) = ("i will look at it tomorow", "I will look at it tomorrow.");
        let mut editor = Editor::from_html(&format!("<div>hi tom</div><div>{old}</div>"));
        editor.reveal_quoted(None, Some(&quote_with_a_pixel()));
        let before = editor.html();
        for held in ["open.gif", "<table>", r#"target="_blank""#, "Room 4"] {
            assert!(before.contains(held), "the revealed quote has {held}");
        }
        let sent = accept_rewrite_of_everything(&mut editor, old, new);
        for kept in ["Heads up", "open.gif", "Room 4", "Tom Becker"] {
            assert!(!sent.contains(kept), "{kept} is sent");
        }
        assert_eq!(editor.html(), before.replace(old, new));
        // One undo brings the draft back.
        editor.undo();
        assert_eq!(editor.html(), before);
    }

    #[test]
    fn accepting_a_second_rewrite_of_a_whole_draft_leaves_its_quoted_mail_exactly_as_it_was() {
        let old = "i will look at it tomorow";
        let (first, second) = ("I will look at it tomorrow.", "Will look tomorrow.");
        let mut editor = Editor::from_html(&format!("<div>hi tom</div><div>{old}</div>"));
        editor.reveal_quoted(None, Some(&quote_with_a_pixel()));
        let before = editor.html();
        editor.select_all();
        let range = editor.selection();
        let prepared = rewrite::prepare(&editor.selection_markup());
        let shown = rewrite::restore(&prepared.html().replace(old, first), &prepared)
            .expect("the answer has text");
        // A follow-up is asked about the markup of the answer before it.
        let again = rewrite::prepare(&shown);
        let sent = again.html().to_owned();
        assert!(sent.contains(first), "the first answer is sent");
        for kept in ["Heads up", "open.gif", "Room 4", "Tom Becker"] {
            assert!(!sent.contains(kept), "{kept} is sent");
        }
        let markup =
            rewrite::restore(&sent.replace(first, second), &again).expect("the answer has text");
        editor.replace_with_html(range, &markup);
        let after = editor.html();
        for held in ["open.gif", "<table>", r#"target="_blank""#, "Room 4"] {
            assert!(after.contains(held), "the quote still has {held}");
        }
        assert_eq!(after, before.replace(old, second));
    }

    #[test]
    fn a_container_whose_copies_differ_is_not_split_between_the_text_and_kept_mail() {
        // The text's first line is outside the `div` that holds the rest of it and the quoted
        // mail, and only that `div`'s first line has the empty class a reveal gives it.
        let body = concat!(
            "<div>hi tom</div><div><div>one thing</div><div>i will look tomorow</div>",
            r#"<div class="gmail_quote">Heads up, the invoice is late.</div></div>"#,
        );
        let mut editor = Editor::from_html(body);
        outgoing::add_empty_classes(&mut editor.doc.blocks);
        let before = editor.html();
        assert_eq!(
            before.matches(r#"<div class=""><div class="">one"#).count(),
            1
        );
        let (old, new) = ("i will look tomorow", "I will look tomorrow.");
        let sent = accept_rewrite_of_everything(&mut editor, old, new);
        assert!(!sent.contains("Heads up"), "the quoted mail is sent");
        assert_eq!(editor.html(), before.replace(old, new));
    }

    #[test]
    fn accepting_a_rewrite_leaves_a_revealed_signature_exactly_as_it_was() {
        let (old, new) = ("see you friday", "See you on Friday.");
        let id = "draft002d77693774c3f1";
        let signature = outgoing::signature(
            Some(
                r#"Maya Okafor <a href="https://example.com/" target="_blank" rel="noopener noreferrer">Design</a><img src="https://track.example.com/sig.gif" width="1" height="1">"#,
            ),
            true,
            Some(id),
        );
        let mut editor = Editor::from_html(&format!("<div>{old}</div>"));
        editor.reveal_quoted(Some(&signature), None);
        let before = editor.html();
        assert!(before.contains("sig.gif"), "the revealed signature has it");
        let sent = accept_rewrite_of_everything(&mut editor, old, new);
        assert!(!sent.contains("Maya"), "the signature is sent");
        assert_eq!(editor.html(), before.replace(old, new));
    }

    #[test]
    fn quoted_mail_the_draft_did_not_hold_is_still_sanitized() {
        let body = r#"<div>hi tom</div><div class="gmail_quote"><div>Heads up</div></div>"#;
        let pixel = r#"<img src="https://track.example.com/open.gif" width="1" height="1">"#;
        let link = r#"<a href="https://example.org/" target="_blank" onclick="x()">click</a>"#;
        // A quote that isn't the draft's, and one whose last line only is.
        for quote in [
            format!("<div>Heads up{pixel}</div><div>{link}</div>"),
            format!("<div>{pixel}{link}</div><div>Heads up<br></div>"),
        ] {
            let mut editor = Editor::from_html(body);
            let range = Selection::new(Pos::new(0, 0), editor.document().end());
            let markup = format!(r#"<div>hello tom</div><div class="gmail_quote">{quote}</div>"#);
            editor.replace_with_html(range, &markup);
            let html = editor.html();
            assert!(
                html.contains("hello tom") && html.contains("click"),
                "{html}"
            );
            assert!(
                !html.contains("open.gif") && !html.contains("target") && !html.contains("onclick"),
                "{html}"
            );
            assert_eq!(html.matches("gmail_quote").count(), 1, "{html}");
        }
    }

    #[test]
    fn text_selected_inside_a_signature_line_says_so_and_comes_back_as_it_was() {
        let body = r#"<div>see you friday</div><div class="gmail_signature">Maya Lindqvist</div>"#;
        let mut editor = Editor::from_html(body);
        editor.set_selection(Selection::new(Pos::new(1, 0), Pos::new(1, 4)));
        let markup = editor.selection_markup();
        assert!(markup.contains(r#"class="gmail_signature""#), "{markup}");
        // So none of it is sent.
        let prepared = rewrite::prepare(&markup);
        assert!(prepared.is_empty());
        assert!(!prepared.html().contains("Maya"), "{}", prepared.html());
        // A copy still writes the text alone.
        assert_eq!(editor.copied_markup(), "Maya");
        round_trip(editor, Pos::new(1, 0), Pos::new(1, 4));
        round_trip(Editor::from_html(body), Pos::new(1, 2), Pos::new(1, 9));
        // Text in a line with no such mark is written bare, as before.
        let mut editor = Editor::from_html(body);
        editor.set_selection(Selection::new(Pos::new(0, 0), Pos::new(0, 3)));
        assert_eq!(editor.selection_markup(), "see");
    }

    #[test]
    fn everything_in_a_draft_with_a_signature_and_quoted_mail_comes_back_as_it_was() {
        let id = "draft002d77693774c3f1";
        let maya = outgoing::signature(
            Some(
                r#"<b>Maya</b> Okafor<table><tbody><tr><td><a href="https://example.com/" target="_blank">Design</a></td></tr></tbody></table>"#,
            ),
            true,
            Some(id),
        );
        let hello = outgoing::signature(Some("Hello from Maya"), true, Some(id));
        let quote = r#"<div class="gmail_quote">On Tue, Nov 17, 2026 at 8:31 AM, Tom Becker <span dir="ltr">&lt;<a href="mailto:tom@example.com" target="_blank">tom@example.com</a>&gt;</span> wrote:<br/><blockquote class="gmail_quote" style="margin:0 0 0 .8ex;border-left:1px #ccc solid;padding-left:1ex"><div class="gmail_extra"><div class="gmail_quote"><div dir="ltr"><div>Heads up, see <a href="https://example.com/crit" target="_blank" rel="noopener noreferrer">the notes</a>.</div><table><tbody><tr><td><a href="https://example.com/room" target="_blank" rel="noopener noreferrer">Room 4</a></td></tr></tbody></table></div></div></div></blockquote></div>"#;
        let mut editor = Editor::from_html("<div>hi <b>there</b></div><div>see you</div>");
        editor.reveal_quoted(Some(&maya), Some(quote));
        assert!(editor.html().contains(r#"target="_blank""#));
        let end = editor.document().end();
        let mut editor = round_trip(editor, Pos::new(0, 0), end);
        assert!(
            editor.switch_signature(id, &maya, &hello),
            "the signature still follows From"
        );
        assert!(editor.html().contains("Hello from Maya"));
    }
}
