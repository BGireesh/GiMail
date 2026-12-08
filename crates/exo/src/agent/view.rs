//! The Agent view's drawing: its header, the chats list, the transcript and the input box.
//!
//! [`show`] draws the chat that shows from its blocks ([`Shown`]) and reports what the user
//! did ([`Did`]). It changes nothing of the page itself: what it keeps between frames is how
//! the view looks ([`State`]), which is how far it is scrolled, which steps are unfolded, what
//! is selected, and the text it has laid out.
//!
//! The transcript is one column, scrolled by hand as the app's other panes are. It stays on
//! its end while an answer grows, until the user scrolls away from it. Its text can be selected
//! and copied. A link in an answer shows where it goes beside what it says, as
//! `the lease (ortizproperty.com)`, unless what it says names that very place. The pointer on
//! a link shows its address at the view's bottom left, as it does over a link in a mail, and a
//! click on one is reported, not acted on: the page asks before it opens anything ([`prompt`]).
//!
//! A window too narrow for the chats list has a `Chats` button in the header instead, which
//! shows the list over the transcript until a chat is picked or something else is pressed.
//!
//! An answer may be a megabyte. Its text is laid out once and kept ([`Texts`]), in pieces of at
//! most a few thousand characters ([`split`]), and only the pieces in view are painted.
//!
//! The card of something the agent did or proposed is drawn by `act_cards`. One that asks for
//! a yes cuts nothing: its title and each of its lines are wrapped here, as its preview is
//! ([`act_heights`]), and can be selected as the rest of the transcript's text can. A line
//! that wraps hangs, each row after its first further right ([`hung`]), so that no row of it
//! reads as a line of its own. The line that says where an act stands is wrapped on every card.
//!
//! Everything that takes a click is recorded by a name, for tests ([`State::buttons`],
//! [`State::cards`], [`State::links`]).

use std::{
    collections::{HashMap, HashSet},
    hash::{BuildHasher as _, RandomState},
    sync::Arc,
};

use egui::{
    Color32, CursorIcon, Event, Galley, Id, Key, Pos2, Rect, Sense, Stroke, StrokeKind, Ui,
    UiBuilder, Vec2, pos2, text::LayoutJob, vec2,
};
use exo_store::{Chat, ChatId};
use exo_ui::{Family, Font, SliderColors, SwitchRow, TextStyle};
use jiff::Zoned;

use super::{
    Action, act_cards,
    acts::ActCard,
    cards,
    chat::{MAX_QUESTION, SUGGESTIONS, Shown},
    chats_list,
    input::{self, Input},
    markdown::{self, Block, Inline},
    steps::Steps,
};

/// The header's height.
const HEADER: f32 = 44.0;
/// The widest the transcript's column is.
const COLUMN: f32 = 720.0;
/// Between the column and the pane's edge, at least.
const MARGIN: f32 = 24.0;
/// The window's width under which the chats list is hidden.
const NARROW: f32 = 900.0;
/// Between two blocks of the transcript.
const GAP: f32 = 12.0;
/// Above a question that isn't the chat's first.
const TURN_GAP: f32 = 24.0;
/// Between two paragraphs of an answer.
const PARAGRAPH_GAP: f32 = 10.0;
/// From a list's left to its items' text.
const LIST_INDENT: f32 = 22.0;
/// Around a block of code, inside its box.
const CODE_PADDING: f32 = 10.0;
/// Around a question, inside its bubble.
const BUBBLE_X: f32 = 14.0;
const BUBBLE_Y: f32 = 9.0;
/// The most characters laid out as one piece of text.
const PIECE: usize = 4_000;
/// A small button's height, its sides, and where its text starts under its top
/// (the week view's small secondary button).
pub(super) const BUTTON_HEIGHT: f32 = 30.0;
pub(super) const BUTTON_PADDING: f32 = 10.0;
pub(super) const BUTTON_TEXT_TOP: f32 = 6.0;
/// A small button's plus: its side, where it starts, and the gap after it.
const PLUS: f32 = 16.0;
const PLUS_LEFT: f32 = 8.0;
const PLUS_TOP: f32 = 7.0;
const PLUS_GAP: f32 = 4.0;
/// A suggested prompt's row.
const PROMPT_HEIGHT: f32 = 40.0;
const PROMPT_GAP: f32 = 8.0;
/// The widest a suggested prompt's row is.
const PROMPT_WIDTH: f32 = 420.0;
/// How far an arrow key scrolls the transcript.
const LINE_SCROLL: f32 = 44.0;

/// The header's title: 16px/20px, as a pane's title is.
const TITLE: TextStyle = TextStyle::new(Font::new(Family::Sans, 600), 16.0, 20.0);
/// An answer's text: 14px/22px.
const BODY: TextStyle = TextStyle::new(Font::new(Family::Sans, 400), 14.0, 22.0);
/// Bold in an answer.
const BOLD: TextStyle = TextStyle::new(Font::new(Family::Sans, 700), 14.0, 22.0);
/// Italics in an answer.
const ITALIC: TextStyle = TextStyle::new(Font::new(Family::Sans, 400).italic(), 14.0, 22.0);
/// Bold italics in an answer.
const BOLD_ITALIC: TextStyle = TextStyle::new(Font::new(Family::Sans, 700).italic(), 14.0, 22.0);
/// Code in an answer: 13px on the text's 22px lines.
const CODE: TextStyle = TextStyle::new(Font::new(Family::Mono, 400), 13.0, 22.0);
/// A question: 14px/20px.
const QUESTION: TextStyle = TextStyle::new(Font::new(Family::Sans, 400), 14.0, 20.0);
/// A note under an answer, a question's chip, and `Open all`: 12px/18px.
const NOTE: TextStyle = TextStyle::new(Font::new(Family::Sans, 400), 12.0, 18.0);
/// A small button's text: 12px/18px.
pub(super) const BUTTON: TextStyle = TextStyle::new(Font::new(Family::Sans, 400), 12.0, 18.0);
/// A suggested prompt: 14px/20px.
const PROMPT: TextStyle = TextStyle::new(Font::new(Family::Sans, 400), 14.0, 20.0);
/// The empty chat's heading.
const WELCOME: TextStyle = TextStyle::new(Font::new(Family::Sans, 600), 20.0, 28.0);

/// The header's title for a chat nothing has been sent in.
const NEW_CHAT: &str = "New chat";
/// A narrow window's button for the list of chats.
const CHATS: &str = "Chats";
/// What the header's switch says: it is on while the agent can only look.
const READ_ONLY: &str = "Read only";
/// Between the switch's words and its pill.
const SWITCH_GAP: f32 = 8.0;
/// The switch's pill: a neutral grey off, and the accent on.
const SWITCH: SliderColors = SliderColors {
    off: Color32::from_rgb(0x73, 0x71, 0x6d),
    on: Color32::from_rgb(0x71, 0x4c, 0xb6),
};
/// What typed with the transcript holding the keyboard stays the view's own key, and isn't
/// typed into the box: `1` closes the view, `2` goes on to the week, and `/` only moves the
/// keyboard to the box.
const OWN_KEYS: [&str; 3] = ["1", "2", "/"];
/// The empty chat's heading.
const ASK: &str = "Ask about your mail and calendar";

/// What the user did in the view this frame.
pub(super) enum Did {
    /// Something the view does.
    Run(Action),
    /// A click on a link in an answer: its address.
    Link(String),
    /// A chat's new title, typed in its row.
    Renamed(ChatId, String),
}

/// Shows which it is, and no address or title.
impl std::fmt::Debug for Did {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Run(_) => f.write_str("Run"),
            Self::Link(_) => f.write_str("Link"),
            Self::Renamed(..) => f.write_str("Renamed"),
        }
    }
}

/// What the view is given to draw this frame.
pub(super) struct Frame<'a> {
    /// The chat that shows, as blocks.
    pub shown: &'a [Shown],
    /// The account's chats, newest first.
    pub chats: &'a [Chat],
    /// The chat that shows. `None` for a new one.
    pub chat: Option<&'a ChatId>,
    /// Whether the chat that shows has a run of this page's under way.
    pub running: bool,
    /// Whether nothing can be sent in the chat that shows: it is still being read, or another
    /// tab's run is answering in it.
    pub cannot_send: bool,
    /// What the line under the input box says: that the chat is being read, or that the last
    /// question couldn't be saved.
    pub says: Option<&'a str>,
    /// Whether the input box has the keyboard.
    pub typing: bool,
    /// Whether the transcript has the keyboard: the view has it, and its box doesn't.
    pub reading: bool,
    /// Whether a chat's title is being edited in the list, where ⌘C is the title's.
    pub renaming: bool,
    /// Whether the view has the keyboard at all, and nothing over it does.
    pub keys: bool,
    /// What the next question goes with.
    pub chip: Option<&'a str>,
    /// Where the mail the agent reads is sent, while that is still to be said.
    pub notice: Option<&'a str>,
    /// The chat's last question.
    pub last_question: Option<&'a str>,
    /// The time, for a card's date.
    pub now: &'a Zoned,
    /// The frame's time, for the spinner.
    pub time: f64,
    /// Whether the agent may act on this device: the header's `Read only` switch is off.
    pub may_act: bool,
}

/// What the view keeps between frames.
#[derive(Default)]
pub(super) struct State {
    /// Where each thing that takes a click was drawn last frame, by its name.
    pub(super) buttons: Vec<(String, Rect)>,
    /// Where each card in view was drawn last frame, by its thread's id or its event's key.
    pub(super) cards: Vec<(String, Rect)>,
    /// Where each link in view was drawn last frame, by its address.
    pub(super) links: Vec<(String, Rect)>,
    /// Whether the chats list was drawn last frame.
    pub(super) listed: bool,
    /// Whether the window was too narrow last frame for the chats list to stand beside the
    /// transcript.
    pub(super) narrow: bool,
    /// Whether a narrow window shows the chats list over the transcript.
    over: bool,
    /// The address of the link the pointer was on last frame.
    pub(super) hovered: Option<String>,
    /// That address at the view's bottom left, as the page shows a mail's link.
    preview: crate::link_preview::LinkPreview,
    /// The chats list.
    pub(super) list: chats_list::State,
    /// The input box.
    pub(super) input: input::State,
    /// How far the transcript is scrolled, and the furthest it can be.
    pub(super) scroll: f32,
    pub(super) most: f32,
    /// Whether the transcript stays on its end as it grows.
    away: bool,
    /// The chat the scroll is of.
    scrolled: Option<ChatId>,
    /// The transcript's scrollbar.
    scrollbar: exo_ui::Scrollbar,
    /// The steps lines that are unfolded, each by its place among the chat's steps lines.
    pub(super) unfolded: HashSet<usize>,
    /// What is selected in the transcript.
    selection: exo_ui::TextSelection,
    /// The transcript's text, laid out.
    texts: Texts,
}

impl State {
    /// Puts the transcript back on its end, to stay there as it grows: something was sent.
    pub(super) fn follow(&mut self) {
        self.away = false;
    }

    /// Shows the chats list over a narrow window's transcript, or puts it away.
    pub(super) fn toggle_list(&mut self) {
        self.over = !self.over;
    }

    /// Puts a narrow window's chats list away.
    pub(super) fn put_list_away(&mut self) {
        self.over = false;
    }

    /// Takes in that the view drew only its gate: nothing of it takes a click, no title is
    /// being edited, and no link is under the pointer.
    pub(super) fn under_gate(&mut self) {
        self.buttons.clear();
        self.cards.clear();
        self.links.clear();
        self.listed = false;
        self.over = false;
        self.list.hidden();
        self.hovered = None;
    }

    /// The transcript's text as it is laid out, a text to a string, in no order (for tests):
    /// an answer, a question, a note, a preview, a card's line. The pieces a text was laid out
    /// in are one after another, so a line that wraps and hangs is whole here, as it is read.
    pub(super) fn laid_out(&self) -> Vec<String> {
        let laid = self.texts.laid.values();
        laid.map(|laid| {
            let pieces = laid.pieces.iter();
            pieces.map(|piece| piece.galley.text()).collect()
        })
        .collect()
    }
}

/// A piece of laid-out text.
struct Piece {
    /// Its top, under its block's.
    top: f32,
    /// Its left, right of its block's.
    left: f32,
    /// The text.
    galley: Arc<Galley>,
    /// The style its lines are in.
    style: TextStyle,
    /// What is painted left of its first line: a list item's marker.
    marker: Option<String>,
    /// Its links: each an address, and the boxes its words are in, from the piece's top left.
    links: Vec<(String, Vec<Rect>)>,
}

impl Piece {
    /// How tall it is.
    fn height(&self) -> f32 {
        self.galley.rows.len().max(1) as f32 * self.style.line_height
    }

    /// How wide its widest line is.
    fn width(&self) -> f32 {
        self.galley
            .rows
            .iter()
            .map(|row| row.pos.x + row.rect().width())
            .fold(0.0, f32::max)
    }
}

/// A block's text, laid out.
#[derive(Default)]
struct Laid {
    /// Its pieces, top to bottom.
    pieces: Vec<Piece>,
    /// The boxes behind its code: each a top and a bottom, under the block's top.
    boxes: Vec<(f32, f32)>,
    /// How tall it is.
    height: f32,
    /// The answer it was laid out from, held so that no other can take its place in memory.
    _held: Option<Arc<[Block]>>,
    /// Whether it was drawn this frame.
    used: bool,
}

/// What a kept layout is of.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Kind {
    /// An answer's text, by where it is in memory.
    Answer,
    /// A question.
    Question,
    /// A note.
    Note,
    /// The preview on an act's card.
    Preview,
    /// The title of an act's card that asks for a yes, wrapped.
    ActTitle,
    /// A line of an act's card that asks for a yes, wrapped, its later rows hanging.
    ActLine,
    /// The line of an act's card that says where the act stands, wrapped.
    ActStatus,
}

/// The transcript's text, laid out for one width and one theme, and kept from frame to frame.
/// A layout that a frame doesn't draw is dropped at the frame's end.
#[derive(Default)]
struct Texts {
    /// The width, the scale and whether the theme is Carbon that the layouts are for.
    made_for: Option<(f32, f32, bool)>,
    /// The layouts.
    laid: HashMap<(Kind, u64, usize), Laid>,
    /// What hashes a question's or a note's words.
    hasher: RandomState,
}

impl Texts {
    /// Starts a frame for a column `width` wide: drops every layout when the width, the scale
    /// or the theme has changed.
    fn begin(&mut self, ctx: &egui::Context, width: f32) {
        let carbon = exo_ui::palette(ctx).theme == exo_ui::Theme::Carbon;
        let made_for = Some((width, ctx.pixels_per_point(), carbon));
        if self.made_for != made_for {
            self.laid.clear();
            self.made_for = made_for;
        }
        for laid in self.laid.values_mut() {
            laid.used = false;
        }
    }

    /// Ends a frame: drops what it didn't draw.
    fn end(&mut self) {
        self.laid.retain(|_, laid| laid.used);
    }

    /// The layout of an answer's `blocks`, `width` wide.
    fn answer(&mut self, ctx: &egui::Context, blocks: &Arc<[Block]>, width: f32) -> &Laid {
        let key = (Kind::Answer, blocks.as_ptr() as usize as u64, blocks.len());
        let laid = self.laid.entry(key).or_insert_with(|| {
            let mut laid = answer(ctx, blocks, width);
            laid._held = Some(Arc::clone(blocks));
            laid
        });
        laid.used = true;
        laid
    }

    /// The layout of `text` in `style` and `color`, `width` wide.
    fn plain(
        &mut self,
        ctx: &egui::Context,
        kind: Kind,
        text: &str,
        style: TextStyle,
        color: Color32,
        width: f32,
    ) -> &Laid {
        let key = (kind, self.hasher.hash_one(text), text.len());
        let laid = self.laid.entry(key).or_insert_with(|| {
            let mut laid = Laid::default();
            for part in split(text, PIECE) {
                let mut job = LayoutJob::default();
                job.append(part, 0.0, style.format(color));
                job.wrap.max_width = width;
                laid.push(ctx, job, style, 0.0, None, Vec::new());
            }
            laid
        });
        laid.used = true;
        laid
    }

    /// The layout of `line`, a line of an act's card that asks for a yes, in `color`, `width`
    /// wide: wrapped over as many rows as it needs, each after the first hanging ([`hung`]).
    fn hanging(&mut self, ctx: &egui::Context, line: &str, color: Color32, width: f32) -> &Laid {
        let key = (Kind::ActLine, self.hasher.hash_one(line), line.len());
        let laid = self
            .laid
            .entry(key)
            .or_insert_with(|| hung(ctx, line, cards::LINE, color, width));
        laid.used = true;
        laid
    }

    /// The layout of the preview `text` on an act's card, in `color`, `width` wide: plain
    /// text, with no marks read in it and no links. With `whole`, all of it: what a proposal
    /// would send or change is shown as it is, never cut. Otherwise at most
    /// [`act_cards::PREVIEW_LINES`] lines, the last of which ends in `…` when there is more,
    /// and no more of the text is laid out than those lines can show.
    fn preview(
        &mut self,
        ctx: &egui::Context,
        text: &str,
        whole: bool,
        color: Color32,
        width: f32,
    ) -> &Laid {
        let key = (
            Kind::Preview,
            self.hasher.hash_one((text, whole)),
            text.len(),
        );
        let laid = self.laid.entry(key).or_insert_with(|| {
            let style = act_cards::PREVIEW;
            let (lines, most) = if whole {
                (usize::MAX, usize::MAX)
            } else {
                (act_cards::PREVIEW_LINES, PIECE)
            };
            let (start, more) = head(text, lines, most);
            let mut job = LayoutJob::default();
            job.append(start, 0.0, style.format(color));
            if more {
                // A line past the last one that fits, so that the last one ends in `…`.
                job.append("\n…", 0.0, style.format(color));
            }
            job.wrap.max_width = width;
            if !whole {
                job.wrap.max_rows = act_cards::PREVIEW_LINES;
                job.wrap.overflow_character = Some('…');
            }
            let mut laid = Laid::default();
            laid.push(ctx, job, style, 0.0, None, Vec::new());
            laid
        });
        laid.used = true;
        laid
    }
}

/// `line` laid out in `style` and `color`, `width` wide, as a line of a card that asks for a
/// yes: wrapped over as many rows as it needs, each row after the first starting
/// [`act_cards::HANG`] further right than the first.
///
/// What a line says may be a mail's, and a line that wraps must not end in a row that reads as
/// another line: a subject long enough to push `To: someone@else` onto a row of its own. So the
/// first row is one piece, laid out without wrapping, which makes it one row whatever it holds,
/// and all that follows it is laid out narrower and placed further right. Only a line's first
/// row starts at the card's left. That holds for a line with a line's end inside it as well:
/// what follows the end hangs as what follows a wrap does.
fn hung(ctx: &egui::Context, line: &str, style: TextStyle, color: Color32, width: f32) -> Laid {
    let job = |text: &str, wide: f32| {
        let mut job = LayoutJob::default();
        job.append(text, 0.0, style.format(color));
        job.wrap.max_width = wide;
        job
    };
    let mut laid = Laid::default();
    // Where the first row ends when the line is wrapped as wide as the card allows. Only the
    // start of a long line is laid out to find it: a row holds far less than a piece.
    let start = split(line, PIECE).first().copied().unwrap_or_default();
    let first = exo_ui::layout(ctx, job(start, width));
    let fits = first.rows.len() <= 1 && start.len() == line.len();
    if fits {
        laid.push(ctx, job(line, width), style, 0.0, None, Vec::new());
        return laid;
    }
    let on_first = first
        .rows
        .first()
        .map_or(0, |row| row.char_count_excluding_newline().0);
    // At least one character, so that every line comes to its end, unless the line begins by
    // ending a row: then its first row is empty.
    let on_first = if line.starts_with('\n') {
        0
    } else {
        on_first.max(1)
    };
    let cut = line
        .char_indices()
        .nth(on_first)
        .map_or(line.len(), |(at, _)| at);
    let (head, rest) = line.split_at(cut);
    // The first row, which never wraps: it is as wide as it was found to be, or a row.
    laid.push(ctx, job(head, f32::INFINITY), style, 0.0, None, Vec::new());
    // What ended the first row, if the line has a line's end in it, is not drawn twice.
    let rest = rest.strip_prefix('\n').unwrap_or(rest);
    let narrower = (width - act_cards::HANG).max(1.0);
    for part in split(rest, PIECE) {
        if part.is_empty() {
            continue;
        }
        let part = job(part, narrower);
        laid.push(ctx, part, style, act_cards::HANG, None, Vec::new());
    }
    laid
}

/// How tall the parts of an act's card that hold text are, in a card `width` wide.
#[derive(Clone, Copy)]
struct ActHeights {
    /// The title and the lines together.
    head: f32,
    /// The preview's text, when the card has a preview.
    body: Option<f32>,
    /// The line that says where the act stands, when the card has one.
    status: Option<f32>,
}

impl ActHeights {
    /// Where the parts of `card` are, with its buttons drawn or held back (`buttons`).
    fn place(self, card: &ActCard, buttons: bool) -> act_cards::Parts {
        act_cards::place(card, self.head, self.body, self.status, buttons)
    }
}

/// How tall the title and the lines of `card` are together, how tall its preview's text is
/// when it has one, and how tall the line that says where the act stands is when it has one,
/// in a card `width` wide.
///
/// A card that asks for a yes shows all it has: its title and each of its lines are laid out
/// here, wrapped over as many rows as they need and kept in `texts` as the preview is, each
/// line hanging ([`hung`]), and the preview is whole. On any other card the title and each line
/// are one row, cut where they are painted, and the preview is its first lines. The line that
/// says where the act stands is wrapped on every card. Each is painted from the layout that is
/// measured here.
fn act_heights(texts: &mut Texts, ctx: &egui::Context, card: &ActCard, width: f32) -> ActHeights {
    let palette = exo_ui::palette(ctx);
    let whole = card.asks();
    let room = act_cards::line_width(width);
    let head = if whole {
        let title = palette.text_base_default;
        let mut tall = texts
            .plain(ctx, Kind::ActTitle, &card.title, cards::NAME, title, room)
            .height;
        for line in &card.lines {
            tall += texts
                .hanging(ctx, line, palette.text_base_subdued, room)
                .height;
        }
        tall
    } else {
        act_cards::head(card)
    };
    let inner = act_cards::text_width(width);
    let body = card.body.as_deref().map(|body| {
        texts
            .preview(ctx, body, whole, palette.text_base_default, inner)
            .height
    });
    let status = card.status.as_deref().map(|status| {
        let ink = palette.text_base_subdued;
        texts
            .plain(ctx, Kind::ActStatus, status, cards::LINE, ink, room)
            .height
    });
    ActHeights { head, body, status }
}

/// The start of `text`: its first `lines` lines, or its first `most` characters when that is
/// less. Returns it and whether `text` has more, the white space at its end aside.
fn head(text: &str, lines: usize, most: usize) -> (&str, bool) {
    let text = text.trim_end();
    let by_lines = text
        .match_indices('\n')
        .nth(lines.saturating_sub(1))
        .map_or(text.len(), |(at, _)| at);
    let by_characters = text
        .char_indices()
        .nth(most)
        .map_or(text.len(), |(at, _)| at);
    let end = by_lines.min(by_characters);
    (&text[..end], end < text.len())
}

impl Laid {
    /// Lays `job` out as the next piece, `left` of the block's left, with `links` as the
    /// characters of the job each address has.
    fn push(
        &mut self,
        ctx: &egui::Context,
        job: LayoutJob,
        style: TextStyle,
        left: f32,
        marker: Option<String>,
        links: Vec<(usize, usize, String)>,
    ) {
        let galley = exo_ui::layout(ctx, job);
        let links = links
            .into_iter()
            .map(|(from, to, url)| (url, boxes(&galley, from, to, style.line_height)))
            .collect();
        let piece = Piece {
            top: self.height,
            left,
            galley,
            style,
            marker,
            links,
        };
        self.height += piece.height();
        self.pieces.push(piece);
    }
}

/// The boxes of characters `from..to` of `galley`, one for each line they are on, from the
/// galley's top left, with lines `line_height` apart.
fn boxes(galley: &Galley, from: usize, to: usize, line_height: f32) -> Vec<Rect> {
    let mut rects = Vec::new();
    let mut start = 0;
    for (index, row) in galley.rows.iter().enumerate() {
        let count = row.char_count_excluding_newline().0;
        let (a, b) = (from.max(start), to.min(start + count));
        if a < b {
            let x = |column: usize| row.pos.x + row.x_offset(egui::text::CharIndex(column - start));
            let top = index as f32 * line_height;
            rects.push(Rect::from_min_max(
                pos2(x(a), top),
                pos2(x(b), top + line_height),
            ));
        }
        start += row.char_count_including_newline().0;
    }
    rects
}

/// `text` in pieces of at most `most` characters, each cut after a space where it has one.
/// Nothing is left out: the pieces, joined, are `text`.
fn split(text: &str, most: usize) -> Vec<&str> {
    let mut pieces = Vec::new();
    let mut rest = text;
    loop {
        // Where the piece ends if it is cut for its length, and after its last space.
        let mut cut = None;
        let mut after_space = None;
        for (count, (at, c)) in rest.char_indices().enumerate() {
            if count == most {
                cut = Some(at);
                break;
            }
            if c.is_whitespace() {
                after_space = Some(at + c.len_utf8());
            }
        }
        let Some(cut) = cut else {
            pieces.push(rest);
            return pieces;
        };
        let (piece, left) = rest.split_at(after_space.unwrap_or(cut));
        pieces.push(piece);
        rest = left;
    }
}

/// A run of an answer's text in one format.
struct Run {
    /// Its text.
    text: String,
    /// Its style.
    style: TextStyle,
    /// Its colour.
    color: Color32,
    /// Its background, for code.
    background: Color32,
    /// The address it links to.
    link: Option<String>,
}

/// `inlines` as runs, added to `out`. `bold` and `italic` are what they stand inside.
fn runs(ctx: &egui::Context, inlines: &[Inline], bold: bool, italic: bool, out: &mut Vec<Run>) {
    let palette = exo_ui::palette(ctx);
    let style = match (bold, italic) {
        (false, false) => BODY,
        (true, false) => BOLD,
        (false, true) => ITALIC,
        (true, true) => BOLD_ITALIC,
    };
    let plain = |text: &str, color: Color32, link: Option<String>| Run {
        text: text.to_owned(),
        style,
        color,
        background: Color32::TRANSPARENT,
        link,
    };
    for inline in inlines {
        match inline {
            Inline::Text(text) => out.push(plain(text, palette.text_base_default, None)),
            Inline::Bold(inside) => runs(ctx, inside, true, italic, out),
            Inline::Italic(inside) => runs(ctx, inside, bold, true, out),
            Inline::Code(code) => out.push(Run {
                text: code.clone(),
                style: CODE,
                color: palette.text_base_default,
                background: palette.fill_base_accent,
                link: None,
            }),
            Inline::Link { text, url, host } => {
                out.push(plain(text, palette.link_text_primary, Some(url.clone())));
                // Where it goes, unless a word of what it says is that very place. A text that
                // only has the place somewhere in it (`notfigma.com`, `figma.com.pay.net`)
                // doesn't say it.
                if !markdown::names_host(text, host) {
                    out.push(plain(
                        &format!(" ({host})"),
                        palette.text_base_subdued,
                        None,
                    ));
                }
            }
        }
    }
}

/// Lays `inlines` out as a paragraph `width` wide, `left` of the block's left, in pieces of
/// about [`PIECE`] characters.
fn paragraph(
    ctx: &egui::Context,
    laid: &mut Laid,
    inlines: &[Inline],
    width: f32,
    left: f32,
    mut marker: Option<String>,
) {
    let mut all = Vec::new();
    runs(ctx, inlines, false, false, &mut all);
    let fresh = || {
        let mut job = LayoutJob::default();
        job.wrap.max_width = width;
        job
    };
    let (mut job, mut count, mut links) = (fresh(), 0, Vec::new());
    for run in &all {
        for part in split(&run.text, PIECE) {
            let chars = part.chars().count();
            if count > 0 && count + chars > PIECE {
                let (done, linked) = (
                    std::mem::replace(&mut job, fresh()),
                    std::mem::take(&mut links),
                );
                laid.push(ctx, done, BODY, left, marker.take(), linked);
                count = 0;
            }
            let mut format = run.style.format(run.color);
            format.background = run.background;
            job.append(part, 0.0, format);
            if let Some(url) = &run.link {
                links.push((count, count + chars, url.clone()));
            }
            count += chars;
        }
    }
    if count > 0 || marker.is_some() {
        if count == 0 {
            job.append(" ", 0.0, BODY.format(Color32::TRANSPARENT));
        }
        laid.push(ctx, job, BODY, left, marker.take(), links);
    }
}

/// Lays an answer's `blocks` out, `width` wide.
fn answer(ctx: &egui::Context, blocks: &[Block], width: f32) -> Laid {
    let palette = exo_ui::palette(ctx);
    let mut laid = Laid::default();
    for (index, block) in blocks.iter().enumerate() {
        if index > 0 {
            laid.height += PARAGRAPH_GAP;
        }
        match block {
            Block::Paragraph(inlines) => paragraph(ctx, &mut laid, inlines, width, 0.0, None),
            Block::List { ordered, items } => {
                for (at, item) in items.iter().enumerate() {
                    let marker = if *ordered {
                        format!("{}.", at + 1)
                    } else {
                        "•".to_owned()
                    };
                    paragraph(
                        ctx,
                        &mut laid,
                        item,
                        (width - LIST_INDENT).max(1.0),
                        LIST_INDENT,
                        Some(marker),
                    );
                }
            }
            Block::Code(code) => {
                let top = laid.height;
                laid.height += CODE_PADDING;
                for part in split(code, PIECE) {
                    let mut job = LayoutJob::default();
                    job.append(
                        part.strip_suffix('\n').unwrap_or(part),
                        0.0,
                        CODE.format(palette.text_base_default),
                    );
                    job.wrap.max_width = (width - 2.0 * CODE_PADDING).max(1.0);
                    laid.push(ctx, job, CODE, CODE_PADDING, None, Vec::new());
                }
                laid.height += CODE_PADDING;
                laid.boxes.push((top, laid.height));
            }
        }
    }
    laid
}

/// A small secondary button's width: its text between its sides, after its plus.
pub(super) fn button_width(ctx: &egui::Context, text: &str, plus: bool) -> f32 {
    BUTTON.width(ctx, text)
        + 2.0 * BUTTON_PADDING
        + if plus {
            PLUS_LEFT + PLUS + PLUS_GAP - BUTTON_PADDING
        } else {
            0.0
        }
}

/// A small secondary button at `at`, as the week view's are: its text at `.7` in a ring, filled
/// when the pointer is on it. Returns where it is and whether it was clicked.
pub(super) fn button(ui: &Ui, id: Id, at: Pos2, text: &str, plus: bool) -> (Rect, bool) {
    let ctx = ui.ctx();
    let palette = exo_ui::palette(ctx);
    let carbon = palette.theme == exo_ui::Theme::Carbon;
    let rect = Rect::from_min_size(at, vec2(button_width(ctx, text, plus), BUTTON_HEIGHT));
    let response = ui
        .interact(rect, id, Sense::click())
        .on_hover_cursor(CursorIcon::PointingHand);
    let ring = if carbon {
        Color32::from_rgb(0x47, 0x45, 0x43)
    } else {
        Color32::from_rgb(0xde, 0xdb, 0xd5)
    };
    let ink = match (response.hovered(), carbon) {
        (true, false) => Color32::from_rgb(0x14, 0x14, 0x13),
        _ => palette.ink(0.7, 0.7),
    };
    let painter = ui.painter();
    let snapped = exo_ui::pixel_snap(rect);
    if response.hovered() {
        let fill = if carbon {
            ring
        } else {
            Color32::from_rgb(0xf2, 0xf0, 0xeb)
        };
        painter.rect_filled(snapped, 8.0, fill);
    }
    painter.rect_stroke(snapped, 8.0, Stroke::new(1.0, ring), StrokeKind::Inside);
    let mut x = rect.left() + BUTTON_PADDING;
    if plus {
        let icon = Rect::from_min_size(
            pos2(rect.left() + PLUS_LEFT, rect.top() + PLUS_TOP),
            Vec2::splat(PLUS),
        );
        exo_ui::paint_icon(ui, "origin/Plus", icon, ink);
        x = icon.right() + PLUS_GAP;
    }
    BUTTON.paint_line(
        painter,
        pos2(x, rect.top() + BUTTON_TEXT_TOP),
        text,
        ink,
        None,
    );
    (rect, response.clicked())
}

/// A button's name among the view's buttons: what it says, in lower case with `-` for each
/// space (`try-again`, `open-ai-settings`).
fn named(says: &str) -> String {
    says.to_lowercase().replace(' ', "-")
}

/// Where each of an answer's follow-ups is drawn, from the top left of their block: side by
/// side, and on a new row when the next doesn't fit in `width`.
fn next_places(ctx: &egui::Context, labels: &[String], width: f32) -> Vec<Vec2> {
    let mut places = Vec::with_capacity(labels.len());
    let (mut x, mut y) = (0.0, 0.0);
    for label in labels {
        let wide = button_width(ctx, label, false);
        if x > 0.0 && x + wide > width {
            x = 0.0;
            y += BUTTON_HEIGHT + PROMPT_GAP;
        }
        places.push(vec2(x, y));
        x += wide + PROMPT_GAP;
    }
    places
}

/// One block of the transcript, placed.
struct Placed<'a> {
    /// The block.
    block: &'a Shown,
    /// Its top, under the transcript's.
    top: f32,
    /// Its height.
    height: f32,
    /// Its place among the chat's steps lines, when it is one.
    steps: usize,
}

/// How tall the empty chat's heading and prompts are.
fn suggestions_height() -> f32 {
    WELCOME.line_height + 20.0 + SUGGESTIONS.len() as f32 * (PROMPT_HEIGHT + PROMPT_GAP)
}

/// Draws the view over `rect` and returns what the user did in it. `typed` is what is in the
/// input box.
pub(super) fn show(
    ui: &mut Ui,
    rect: Rect,
    state: &mut State,
    typed: &mut String,
    frame: &Frame<'_>,
) -> Vec<Did> {
    let ctx = ui.ctx().clone();
    let palette = exo_ui::palette(&ctx);
    let mut did = Vec::new();
    state.buttons.clear();
    state.cards.clear();
    state.links.clear();

    // The chats list, down the left of a window wide enough for it. A narrower one has a
    // button for it in the header, and shows it over the transcript, under the header.
    let wide = rect.right() >= NARROW;
    state.narrow = !wide;
    if wide {
        state.over = false;
    }
    state.listed = wide || state.over;
    if !state.listed {
        state.list.hidden();
    }
    let mut pane = rect;
    if wide {
        let list = Rect::from_min_max(
            rect.min,
            pos2(rect.left() + chats_list::WIDTH, rect.bottom()),
        );
        pane.min.x = list.right();
        chats(ui, state, list, frame, &mut did);
    }

    // A press on the view that isn't in the input area takes the keyboard from the box. It is
    // reported first, so that what the press is on can give the keyboard back.
    let pressed = ui.input(|input| input.pointer.primary_pressed());

    // The header: `Chats` in a narrow window, the chat's title, the `Read only` switch, and
    // `New chat`.
    let header_top = pane.top() + (HEADER - BUTTON_HEIGHT) / 2.0;
    let mut title_left = pane.left() + MARGIN;
    let mut chats_button = None;
    if !wide {
        let (drawn, clicked) = button(
            ui,
            exo_ui::id(&ctx, "agent-chats"),
            pos2(title_left, header_top),
            CHATS,
            false,
        );
        state.buttons.push(("chats".to_owned(), drawn));
        if clicked {
            did.push(Did::Run(Action::Chats));
        }
        title_left = drawn.right() + GAP;
        chats_button = Some(drawn);
    }
    let title = frame
        .chat
        .and_then(|shown| frame.chats.iter().find(|chat| &chat.id == shown))
        .map_or(NEW_CHAT, |chat| chat.title.as_str());
    let new_width = button_width(&ctx, NEW_CHAT, true);
    let (new_chat, clicked) = button(
        ui,
        exo_ui::id(&ctx, "agent-new-chat"),
        pos2(pane.right() - MARGIN - new_width, header_top),
        NEW_CHAT,
        true,
    );
    state.buttons.push(("new-chat".to_owned(), new_chat));
    if clicked {
        did.push(Did::Run(Action::NewChat));
    }
    // The switch, left of `New chat`: on while the agent can only look. A click asks for the
    // other, and the page asks the user first before the agent may act.
    let switch_width = BUTTON.width(&ctx, READ_ONLY) + SWITCH_GAP + exo_ui::SLIDER_SIZE.x;
    let switch = Rect::from_min_size(
        pos2(new_chat.left() - GAP - switch_width, header_top),
        vec2(switch_width, BUTTON_HEIGHT),
    );
    let switch_id = exo_ui::id(&ctx, "agent-may-act");
    let flipped = SwitchRow::new(
        switch_id,
        switch,
        READ_ONLY,
        BUTTON,
        palette.ink(0.7, 0.7),
        !frame.may_act,
    )
    .slider_id(switch_id.with("slider"))
    .offsets(
        BUTTON_TEXT_TOP,
        (BUTTON_HEIGHT - exo_ui::SLIDER_SIZE.y) / 2.0,
    )
    .colors(SWITCH)
    .show(ui)
    .clicked();
    state.buttons.push(("may-act".to_owned(), switch));
    if flipped {
        did.push(Did::Run(Action::MayAct(!frame.may_act)));
    }
    TITLE.paint_line(
        ui.painter(),
        pos2(title_left, pane.top() + (HEADER - TITLE.line_height) / 2.0),
        title,
        palette.ink(0.8, 0.85),
        Some((switch.left() - title_left - MARGIN).max(0.0)),
    );
    ui.painter().hline(
        pane.left()..=pane.right(),
        pane.top() + HEADER - 0.5,
        Stroke::new(1.0, palette.border_base_subdued),
    );

    // The input area, at the pane's foot, as wide as the column.
    let width = (pane.width() - 2.0 * MARGIN).clamp(1.0, COLUMN);
    let left = (pane.center().x - width / 2.0).round();
    // A key that types, pressed with the transcript holding the keyboard, is typed in the box,
    // which takes the keyboard for the rest.
    if frame.reading {
        let taken = typed_over(ui);
        if !taken.is_empty() {
            let room = MAX_QUESTION.saturating_sub(typed.chars().count());
            typed.extend(taken.chars().take(room));
            input::caret_to_end(&ctx, typed);
            did.push(Did::Run(Action::FocusInput));
        }
    }
    let input = Input {
        typing: frame.typing,
        running: frame.running,
        cannot_send: frame.cannot_send,
        says: frame.says,
        chip: frame.chip,
        notice: frame.notice,
        last_question: frame.last_question,
        may_act: frame.may_act,
    };
    let input_height = input.height(&ctx, typed, width);
    let input_area = Rect::from_min_size(
        pos2(left, pane.bottom() - input_height),
        vec2(width, input_height),
    );
    let viewport = Rect::from_min_max(
        pos2(pane.left(), pane.top() + HEADER),
        pos2(pane.right(), input_area.top()),
    );

    let foot = Rect::from_min_max(pos2(pane.left(), input_area.top()), pane.max);
    if pressed && frame.typing && ui.rect_contains_pointer(rect) && !ui.rect_contains_pointer(foot)
    {
        did.insert(0, Did::Run(Action::LeaveInput));
    }

    transcript(ui, state, viewport, left, width, frame, &mut did);

    let done = input.show(ui, &mut state.input, input_area, typed, &mut state.buttons);
    if done.focus && !frame.typing {
        did.push(Did::Run(Action::FocusInput));
    }
    if done.drop_chip {
        did.push(Did::Run(Action::DropChip));
    }
    if done.settings {
        did.push(Did::Run(Action::OpenSettings));
    }
    if done.stop {
        did.push(Did::Run(Action::Stop));
    }
    if done.send {
        did.push(Did::Run(Action::Send));
    }

    // The address of the link under the pointer, at the view's bottom left.
    state
        .preview
        .show(ui.painter(), rect, state.hovered.as_deref(), frame.time);

    // A narrow window's chats list, over the transcript and the box. A press anywhere else
    // puts it away, but for its own button, which does that itself.
    if state.over && !wide {
        let list = Rect::from_min_max(
            pos2(rect.left(), rect.top() + HEADER),
            pos2(rect.left() + chats_list::WIDTH, rect.bottom()),
        );
        let on_button = chats_button.is_some_and(|drawn| ui.rect_contains_pointer(drawn));
        let in_menu = state.list.menu_open();
        if pressed && !on_button && !in_menu && !ui.rect_contains_pointer(list) {
            state.over = false;
        }
        // The list takes the pointer from what it covers.
        let _ = ui.interact(list, exo_ui::id(&ctx, "agent-chats-over"), Sense::click());
        chats(ui, state, list, frame, &mut did);
    }
    did
}

/// Draws the chats list over `list` and adds what the user did in it to `did`.
fn chats(ui: &mut Ui, state: &mut State, list: Rect, frame: &Frame<'_>, did: &mut Vec<Did>) {
    for done in chats_list::show(
        ui,
        &mut state.list,
        list,
        frame.chats,
        frame.chat,
        &mut state.buttons,
    ) {
        did.push(match done {
            chats_list::Did::Show(chat) => Did::Run(Action::Show(chat)),
            chats_list::Did::Rename(chat) => Did::Run(Action::Rename(chat)),
            // Asked about first.
            chats_list::Did::Delete(chat) => Did::Run(Action::AskDelete(chat)),
            chats_list::Did::Renamed(chat, title) => Did::Renamed(chat, title),
        });
    }
}

/// What was typed this frame that goes in the input box though the transcript has the
/// keyboard: every character that prints, typed with no modifier but Shift. The view's own keys
/// ([`OWN_KEYS`]) stay its own, and Enter types nothing.
fn typed_over(ui: &Ui) -> String {
    ui.input(|input| {
        let held = input.modifiers;
        if held.command || held.ctrl || held.alt || held.mac_cmd {
            return String::new();
        }
        input
            .events
            .iter()
            .filter_map(|event| match event {
                Event::Text(text)
                    if !OWN_KEYS.contains(&text.as_str())
                        && !text.chars().any(char::is_control) =>
                {
                    Some(text.as_str())
                }
                _ => None,
            })
            .collect()
    })
}

/// Asks something in the app's alert, in the middle of `area`, over everything: `title`, then
/// `paragraphs`, then `buttons` from the right with the one at `selected` marked. A paragraph
/// is laid out whole, however long its words are: a link's address is one word, and is read to
/// its end before it is opened. Returns the button that was clicked, with a click outside the
/// alert as a click on the last, which is `Cancel`.
pub(super) fn prompt(
    ctx: &egui::Context,
    area: Rect,
    title: &str,
    buttons: &[&str],
    selected: usize,
    paragraphs: &[&str],
) -> Option<usize> {
    let style = exo_ui::ALERT_TEXT;
    let laid: Vec<Arc<Galley>> = paragraphs
        .iter()
        .map(|paragraph| {
            let mut job = LayoutJob::default();
            job.append(paragraph, 0.0, style.format(exo_ui::ALERT_TEXT_INK));
            job.wrap.max_width = exo_ui::ALERT_TEXT_WIDTH;
            exo_ui::layout(ctx, job)
        })
        .collect();
    let tall = |galley: &Arc<Galley>| galley.rows.len().max(1) as f32 * style.line_height;
    let height = laid.iter().map(tall).sum::<f32>()
        + laid.len().saturating_sub(1) as f32 * exo_ui::ALERT_PARAGRAPH_GAP;
    let alert = exo_ui::Alert {
        title,
        text: "",
        actions: buttons,
        selected,
    };
    let (clicked, outside) =
        alert.show_body_modal(ctx, "agent-prompt", area, height, |ui, text| {
            let mut top = text.top();
            for galley in &laid {
                exo_ui::paint_text(
                    ui.painter(),
                    pos2(text.left(), top),
                    Arc::clone(galley),
                    &style,
                );
                top += tall(galley) + exo_ui::ALERT_PARAGRAPH_GAP;
            }
        });
    clicked.or_else(|| outside.then(|| buttons.len().saturating_sub(1)))
}

/// Draws the transcript in `viewport`, its column `width` wide from `left`.
fn transcript(
    ui: &mut Ui,
    state: &mut State,
    viewport: Rect,
    left: f32,
    width: f32,
    frame: &Frame<'_>,
    did: &mut Vec<Did>,
) {
    let ctx = ui.ctx().clone();
    let palette = exo_ui::palette(&ctx);
    state.texts.begin(&ctx, width);
    // A question's bubble is at most this wide, and its text narrower by the bubble's sides.
    let bubble = (width * 0.8).max(1.0);
    let asked = (bubble - 2.0 * BUBBLE_X).max(1.0);

    // Where each block is.
    let mut placed = Vec::with_capacity(frame.shown.len());
    let mut y = MARGIN;
    let mut steps = 0;
    for (index, block) in frame.shown.iter().enumerate() {
        if index > 0 {
            y += if matches!(block, Shown::User { .. }) {
                TURN_GAP
            } else {
                GAP
            };
        }
        let height = match block {
            Shown::User { text, chip } => {
                let said = state
                    .texts
                    .plain(
                        &ctx,
                        Kind::Question,
                        text,
                        QUESTION,
                        palette.text_base_default,
                        asked,
                    )
                    .height;
                said + 2.0 * BUBBLE_Y
                    + if chip.is_some() {
                        NOTE.line_height
                    } else {
                        0.0
                    }
            }
            Shown::Steps {
                folded,
                lines,
                live,
                elsewhere,
            } => Steps {
                folded: folded.as_str(),
                lines: lines.as_slice(),
                live: *live,
                stop: *live && !*elsewhere,
                unfolded: state.unfolded.contains(&steps),
            }
            .height(),
            Shown::Text(blocks) => state.texts.answer(&ctx, blocks, width).height,
            Shown::Thread(_) => cards::THREAD_HEIGHT,
            Shown::Event(_) => cards::EVENT_HEIGHT,
            Shown::OpenAll(_) => NOTE.line_height,
            Shown::Note(note) => {
                state
                    .texts
                    .plain(
                        &ctx,
                        Kind::Note,
                        note,
                        NOTE,
                        palette.text_base_subdued,
                        width,
                    )
                    .height
            }
            Shown::Act { card, buttons } => {
                let heights = act_heights(&mut state.texts, &ctx, card, width);
                heights.place(card, *buttons).height
            }
            Shown::Buttons(_) => BUTTON_HEIGHT,
            Shown::Next(labels) => next_places(&ctx, labels, width)
                .last()
                .map_or(0.0, |last| last.y + BUTTON_HEIGHT),
            Shown::Suggestions => suggestions_height(),
        };
        placed.push(Placed {
            block,
            top: y,
            height,
            steps,
        });
        if matches!(block, Shown::Steps { .. }) {
            steps += 1;
        }
        y += height;
    }
    let content = y + MARGIN;

    // Scrolling: by the wheel, by the keys, and to the end as the chat grows.
    if state.scrolled.as_ref() != frame.chat {
        state.scrolled = frame.chat.cloned();
        state.away = false;
        state.unfolded.clear();
        state.selection.clear();
    }
    let most = (content - viewport.height()).max(0.0);
    let before = state.scroll;
    if ui.rect_contains_pointer(viewport) {
        state.scroll -= ui.input(|input| input.smooth_scroll_delta.y);
    }
    if frame.keys {
        let page = (viewport.height() - LINE_SCROLL).max(LINE_SCROLL);
        let pressed = |key: Key| ui.input(|input| input.key_pressed(key));
        if pressed(Key::PageUp) {
            state.scroll -= page;
        }
        if pressed(Key::PageDown) {
            state.scroll += page;
        }
        if frame.reading {
            if pressed(Key::ArrowUp) {
                state.scroll -= LINE_SCROLL;
            }
            if pressed(Key::ArrowDown) {
                state.scroll += LINE_SCROLL;
            }
            if pressed(Key::Home) {
                state.scroll = 0.0;
            }
            if pressed(Key::End) {
                state.scroll = most;
            }
        }
    }
    if state.scroll != before {
        state.away = state.scroll < most - 1.0;
    }
    if !state.away {
        state.scroll = most;
    }
    state.scroll = state.scroll.clamp(0.0, most);
    state.most = most;

    let mut inner = ui.new_child(UiBuilder::new().max_rect(viewport));
    inner.set_clip_rect(viewport.intersect(ui.clip_rect()));
    let ui = &mut inner;
    let origin = viewport.top() - state.scroll;
    let in_view = |top: f32, height: f32| {
        origin + top + height >= viewport.top() && origin + top <= viewport.bottom()
    };
    state.selection.begin();
    // The links in view: each an address and a box, to take clicks over the selectable text.
    let mut links: Vec<(String, Rect)> = Vec::new();
    // How many cards of each thread or event, and how many `Open all` lines for each first
    // message, have been drawn so far. A card takes clicks by what it is of and which of those
    // it is, so it is the same card to the pointer when a block appears above it.
    let mut drawn: HashMap<&str, usize> = HashMap::new();
    // How many act cards there are above the one being drawn, in view or not: a card's
    // buttons are named by it, for tests. The pointer knows them by their act.
    let mut acts = 0;
    for at in &placed {
        let top = origin + at.top;
        let visible = in_view(at.top, at.height);
        match at.block {
            Shown::User { text, chip } => {
                let laid = state.texts.plain(
                    &ctx,
                    Kind::Question,
                    text,
                    QUESTION,
                    palette.text_base_default,
                    asked,
                );
                let said = laid.pieces.iter().map(Piece::width).fold(0.0, f32::max);
                let chip_width = chip
                    .as_deref()
                    .map_or(0.0, |chip| NOTE.width(&ctx, chip).min(asked));
                let wide = said.max(chip_width) + 2.0 * BUBBLE_X;
                let bubble =
                    Rect::from_min_size(pos2(left + width - wide, top), vec2(wide, at.height));
                if visible {
                    ui.painter().rect_filled(
                        exo_ui::pixel_snap(bubble),
                        12.0,
                        palette.fill_base_accent,
                    );
                }
                let mut text_top = top + BUBBLE_Y;
                if let Some(chip) = chip {
                    if visible {
                        NOTE.paint_line(
                            ui.painter(),
                            pos2(bubble.left() + BUBBLE_X, text_top),
                            chip,
                            palette.text_base_subdued,
                            Some(asked),
                        );
                    }
                    text_top += NOTE.line_height;
                }
                paint(
                    ui,
                    &mut state.selection,
                    laid,
                    pos2(bubble.left() + BUBBLE_X, text_top),
                    width,
                    viewport,
                    &mut links,
                );
            }
            Shown::Steps {
                folded,
                lines,
                live,
                elsewhere,
            } => {
                if !visible {
                    continue;
                }
                // Another tab's run isn't this page's to stop.
                let line = Steps {
                    folded: folded.as_str(),
                    lines: lines.as_slice(),
                    live: *live,
                    stop: *live && !*elsewhere,
                    unfolded: state.unfolded.contains(&at.steps),
                }
                .show(
                    ui,
                    exo_ui::id(&ctx, ("agent-steps", at.steps)),
                    pos2(left, top),
                    width,
                    frame.time,
                );
                if let Some(fold) = line.fold {
                    state.buttons.push((format!("steps-{}", at.steps), fold));
                }
                if let Some(stop) = line.stop {
                    state.buttons.push(("steps-stop".to_owned(), stop));
                }
                if line.toggled {
                    if !state.unfolded.remove(&at.steps) {
                        state.unfolded.insert(at.steps);
                    }
                    // The click took the keyboard from the box, as one anywhere outside it
                    // does, and nothing here wants it.
                    did.push(Did::Run(Action::FocusInput));
                }
                if line.stopped {
                    did.push(Did::Run(Action::Stop));
                }
            }
            Shown::Text(blocks) => {
                let laid = state.texts.answer(&ctx, blocks, width);
                paint(
                    ui,
                    &mut state.selection,
                    laid,
                    pos2(left, top),
                    width,
                    viewport,
                    &mut links,
                );
            }
            Shown::Thread(card) => {
                if !visible {
                    continue;
                }
                let rect = Rect::from_min_size(pos2(left, top), vec2(width, at.height));
                let which = nth(&mut drawn, card.id.as_str());
                let id = exo_ui::id(&ctx, ("agent-card", card.id.as_str(), which));
                state.cards.push((card.id.clone(), rect));
                if cards::thread(ui, id, rect, card, frame.now) {
                    did.push(Did::Run(Action::OpenThread(exo_store::ThreadId::new(
                        card.id.as_str(),
                    ))));
                }
            }
            Shown::Event(card) => {
                if !visible {
                    continue;
                }
                let rect = Rect::from_min_size(pos2(left, top), vec2(width, at.height));
                let which = nth(&mut drawn, card.key.as_str());
                let id = exo_ui::id(&ctx, ("agent-event", card.key.as_str(), which));
                state.cards.push((card.key.clone(), rect));
                if cards::event(ui, id, rect, card) {
                    did.push(Did::Run(Action::OpenEvent {
                        key: card.key.clone(),
                        day: card.day,
                    }));
                }
            }
            Shown::OpenAll(ids) => {
                // Drawn when at least one of the cards' messages can be searched for.
                let Some((_, searched)) = cards::search(ids).filter(|_| visible) else {
                    continue;
                };
                let says = cards::open_all(ids.len(), searched);
                let said = NOTE.paint_line(
                    ui.painter(),
                    pos2(left, top),
                    &says,
                    palette.link_text_primary,
                    Some(width),
                );
                let hit = Rect::from_min_size(pos2(left, top), vec2(said, at.height));
                state.buttons.push(("open-all".to_owned(), hit));
                let first = ids.first().map_or("", String::as_str);
                let which = nth(&mut drawn, first);
                let clicked = ui
                    .interact(
                        hit,
                        exo_ui::id(&ctx, ("agent-open-all", first, which)),
                        Sense::click(),
                    )
                    .on_hover_cursor(CursorIcon::PointingHand)
                    .clicked();
                if clicked {
                    did.push(Did::Run(Action::OpenAll(ids.clone())));
                }
            }
            Shown::Note(note) => {
                let laid = state.texts.plain(
                    &ctx,
                    Kind::Note,
                    note,
                    NOTE,
                    palette.text_base_subdued,
                    width,
                );
                paint(
                    ui,
                    &mut state.selection,
                    laid,
                    pos2(left, top),
                    width,
                    viewport,
                    &mut links,
                );
            }
            Shown::Act { card, buttons } => {
                let n = acts;
                acts += 1;
                let rect = Rect::from_min_size(pos2(left, top), vec2(width, at.height));
                let inner = act_cards::text_width(width);
                let ink = palette.text_base_default;
                let whole = card.asks();
                let heights = act_heights(&mut state.texts, &ctx, card, width);
                let parts = heights.place(card, *buttons);
                let room = act_cards::line_width(width);
                if visible {
                    // On a card that asks, the title and the lines are painted below, whole.
                    act_cards::paint(ui, rect, card, &parts, !whole);
                }
                // What is wrapped is text that can be selected, so it is given to the
                // selection in view or not, as an answer's text is, from the card's top down.
                if whole {
                    let mut text_at = act_cards::head_at(rect);
                    let title = state.texts.plain(
                        &ctx,
                        Kind::ActTitle,
                        &card.title,
                        cards::NAME,
                        ink,
                        room,
                    );
                    paint(
                        ui,
                        &mut state.selection,
                        title,
                        text_at,
                        room,
                        viewport,
                        &mut links,
                    );
                    text_at.y += title.height;
                    for line in &card.lines {
                        let laid = state
                            .texts
                            .hanging(&ctx, line, palette.text_base_subdued, room);
                        paint(
                            ui,
                            &mut state.selection,
                            laid,
                            text_at,
                            room,
                            viewport,
                            &mut links,
                        );
                        text_at.y += laid.height;
                    }
                }
                if let (Some(body), Some(text_at)) = (card.body.as_deref(), parts.text_at(rect)) {
                    let laid = state.texts.preview(&ctx, body, whole, ink, inner);
                    paint(
                        ui,
                        &mut state.selection,
                        laid,
                        text_at,
                        inner,
                        viewport,
                        &mut links,
                    );
                }
                // Where the act stands, wrapped as it was measured, on every card.
                if let (Some(status), Some(text_at)) =
                    (card.status.as_deref(), parts.status_at(rect))
                {
                    let laid = state.texts.plain(
                        &ctx,
                        Kind::ActStatus,
                        status,
                        cards::LINE,
                        palette.text_base_subdued,
                        room,
                    );
                    paint(
                        ui,
                        &mut state.selection,
                        laid,
                        text_at,
                        room,
                        viewport,
                        &mut links,
                    );
                }
                if !visible {
                    continue;
                }
                for (press, hit, clicked) in act_cards::buttons(ui, rect, card, &parts) {
                    state.buttons.push((act_cards::name(n, press), hit));
                    if clicked {
                        did.push(Did::Run(Action::Act(card.id.clone(), press)));
                    }
                }
            }
            // The follow-ups under the last answer. What one says is the agent's, so a
            // button is known by its place and never by its words.
            Shown::Next(labels) => {
                if !visible {
                    continue;
                }
                let places = next_places(&ctx, labels, width);
                for (index, (label, place)) in labels.iter().zip(places).enumerate() {
                    let id = exo_ui::id(&ctx, ("agent-next", index));
                    let (rect, clicked) = button(ui, id, pos2(left, top) + place, label, false);
                    state.buttons.push((format!("next-{index}"), rect));
                    if clicked {
                        did.push(Did::Run(Action::Next(index)));
                    }
                }
            }
            Shown::Buttons(buttons) => {
                if !visible {
                    continue;
                }
                let mut x = left;
                for (says, action) in buttons {
                    let name = named(says);
                    // Buttons are under the chat's last answer and nowhere else, so a name is
                    // one button.
                    let id = exo_ui::id(&ctx, ("agent-button", name.as_str()));
                    let (rect, clicked) = button(ui, id, pos2(x, top), says, false);
                    x = rect.right() + PROMPT_GAP;
                    state.buttons.push((name, rect));
                    if clicked {
                        did.push(Did::Run(action.clone()));
                    }
                }
            }
            Shown::Suggestions => {
                if !visible {
                    continue;
                }
                // The heading and the four prompts, in the middle of the column.
                let heading = WELCOME.width(&ctx, ASK).min(width);
                WELCOME.paint_line(
                    ui.painter(),
                    pos2((left + (width - heading) / 2.0).round(), top),
                    ASK,
                    palette.ink(0.8, 0.85),
                    Some(width),
                );
                let prompt_width = width.min(PROMPT_WIDTH);
                let prompt_left = (left + (width - prompt_width) / 2.0).round();
                let mut row_top = top + WELCOME.line_height + 20.0;
                for (number, prompt) in SUGGESTIONS.into_iter().enumerate() {
                    let row = Rect::from_min_size(
                        pos2(prompt_left, row_top),
                        vec2(prompt_width, PROMPT_HEIGHT),
                    );
                    let response = ui
                        .interact(
                            row,
                            exo_ui::id(&ctx, ("agent-suggest", number)),
                            Sense::click(),
                        )
                        .on_hover_cursor(CursorIcon::PointingHand);
                    let snapped = exo_ui::pixel_snap(row);
                    if response.hovered() {
                        ui.painter()
                            .rect_filled(snapped, 8.0, palette.fill_hover_default);
                    }
                    ui.painter().rect_stroke(
                        snapped,
                        8.0,
                        Stroke::new(1.0, palette.border_base_subdued),
                        StrokeKind::Inside,
                    );
                    PROMPT.paint_line(
                        ui.painter(),
                        pos2(row.left() + BUBBLE_X, row.top() + 10.0),
                        prompt,
                        palette.text_base_default,
                        Some(row.width() - 2.0 * BUBBLE_X),
                    );
                    state.buttons.push((format!("suggest-{number}"), row));
                    if response.clicked() {
                        did.push(Did::Run(Action::Suggest(number)));
                    }
                    row_top += PROMPT_HEIGHT + PROMPT_GAP;
                }
            }
        }
    }
    let _ = state
        .selection
        .interact(ui, exo_ui::id(&ctx, "agent-transcript-text"));
    // ⌘C copies what is selected, unless a field has the keyboard and the copy is its own:
    // the input box, or a chat's title being edited.
    let copies = ui.input(|input| {
        input
            .events
            .iter()
            .any(|event| matches!(event, egui::Event::Copy))
    });
    if copies
        && !frame.typing
        && !frame.renaming
        && let Some(text) = state.selection.text()
    {
        ctx.copy_text(text);
    }
    state.hovered = None;
    for (index, (url, rect)) in links.into_iter().enumerate() {
        let response = ui
            .interact(
                rect,
                exo_ui::id(&ctx, ("agent-link", index)),
                Sense::click(),
            )
            .on_hover_cursor(CursorIcon::PointingHand);
        if response.hovered() {
            state.hovered = Some(url.clone());
        }
        if response.clicked() {
            did.push(Did::Link(url.clone()));
        }
        // An address on two lines is one link: its first box is where it is said to be.
        if !state.links.iter().any(|(known, _)| known == &url) {
            state.links.push((url, rect));
        }
    }
    state.scrollbar.show(
        ui,
        exo_ui::id(&ctx, "agent-transcript-scroll"),
        viewport,
        state.scroll,
        content,
    );
    state.texts.end();
}

/// Which of the things called `of` this one is, from 0, among those `drawn` so far, which it is
/// added to.
fn nth<'a>(drawn: &mut HashMap<&'a str, usize>, of: &'a str) -> usize {
    let count = drawn.entry(of).or_insert(0);
    *count += 1;
    *count - 1
}

/// Paints `laid` with its top left at `at` in a column `width` wide: every piece is given to
/// `selection`, in order, and the pieces in `viewport` are painted. The links in view are added
/// to `links`.
fn paint(
    ui: &Ui,
    selection: &mut exo_ui::TextSelection,
    laid: &Laid,
    at: Pos2,
    width: f32,
    viewport: Rect,
    links: &mut Vec<(String, Rect)>,
) {
    let ctx = ui.ctx();
    let palette = exo_ui::palette(ctx);
    let painter = ui.painter();
    for (top, bottom) in &laid.boxes {
        let code = Rect::from_min_max(pos2(at.x, at.y + top), pos2(at.x + width, at.y + bottom));
        if code.intersects(viewport) {
            painter.rect_filled(exo_ui::pixel_snap(code), 8.0, palette.fill_base_accent);
        }
    }
    for piece in &laid.pieces {
        let origin = pos2(at.x + piece.left, at.y + piece.top);
        selection.add(
            painter,
            origin,
            Arc::clone(&piece.galley),
            piece.style.line_height,
            0,
            "\n",
            palette.text_selection_default,
        );
        let bounds = Rect::from_min_size(pos2(at.x, origin.y), vec2(width, piece.height()));
        if !bounds.intersects(viewport) {
            continue;
        }
        if let Some(marker) = &piece.marker {
            BODY.paint_line(
                painter,
                pos2(at.x + 4.0, origin.y),
                marker,
                palette.text_base_subdued,
                None,
            );
        }
        exo_ui::paint_text(painter, origin, Arc::clone(&piece.galley), &piece.style);
        for (url, rects) in &piece.links {
            for rect in rects {
                let rect = rect.translate(origin.to_vec2());
                if rect.intersects(viewport) {
                    links.push((url.clone(), rect));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use exo_store::ActId;

    use super::*;
    use crate::agent::acts::{ActButton, Press, Tone};

    #[test]
    fn a_long_text_is_split_after_spaces_and_nothing_is_lost() {
        let answer =
            "Lena Ortiz asked to confirm the new term of the lease by Friday. ".repeat(400);
        let pieces = split(&answer, 4_000);
        assert!(pieces.len() > 6, "{}", pieces.len());
        assert_eq!(pieces.concat(), answer);
        for piece in &pieces {
            assert!(piece.chars().count() <= 4_000);
        }
        for piece in &pieces[..pieces.len() - 1] {
            assert!(piece.ends_with(' '), "cut inside a word");
        }
        // A text that fits is one piece, and so is an empty one.
        assert_eq!(
            split("Your plan renews Dec 14", 4_000),
            ["Your plan renews Dec 14"]
        );
        assert_eq!(split("", 4_000), [""]);
    }

    #[test]
    fn a_word_longer_than_a_piece_is_cut_where_it_must_be() {
        // An address with no space in it, and letters of more than one byte.
        let address = format!(
            "https://ortizproperty.com/lease?token={}",
            "é7".repeat(5_000)
        );
        let pieces = split(&address, 4_000);
        assert_eq!(pieces.concat(), address);
        assert_eq!(pieces.len(), 3);
        assert_eq!(pieces[0].chars().count(), 4_000);
        // A megabyte on one line is split in the time it takes to read it once.
        let megabyte = "renewal ".repeat(1 << 17);
        let started = std::time::Instant::now();
        let pieces = split(&megabyte, 4_000);
        assert_eq!(pieces.len(), 263);
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
    }

    /// Draws `shown` as a chat's transcript, in a column as wide as it gets and a window tall
    /// enough for all of it, and returns what the view keeps of the frame.
    fn drawn(shown: &[Shown]) -> State {
        let ctx = egui::Context::default();
        exo_ui::install(&ctx).expect("the system fonts load");
        // Fonts load with the first frame.
        ctx.run_ui(egui::RawInput::default(), |_| {})
            .drop_without_applying_deltas();
        let now = "2026-12-06T09:30"
            .parse::<jiff::civil::DateTime>()
            .expect("a time")
            .to_zoned(jiff::tz::TimeZone::UTC)
            .expect("a time there");
        let frame = Frame {
            shown,
            chats: &[],
            chat: None,
            running: false,
            cannot_send: false,
            says: None,
            typing: false,
            reading: false,
            renaming: false,
            keys: false,
            chip: None,
            notice: None,
            last_question: None,
            now: &now,
            time: 0.0,
            may_act: true,
        };
        let viewport = Rect::from_min_size(Pos2::ZERO, vec2(800.0, 6_000.0));
        let input = egui::RawInput {
            screen_rect: Some(viewport),
            ..Default::default()
        };
        let mut state = State::default();
        ctx.run_ui(input, |ui| {
            let mut did = Vec::new();
            transcript(ui, &mut state, viewport, 40.0, COLUMN, &frame, &mut did);
        })
        .drop_without_applying_deltas();
        state
    }

    /// A button of an act's card.
    fn act_button(press: Press, label: &str, tone: Tone) -> ActButton {
        ActButton {
            press,
            label: label.to_owned(),
            tone,
        }
    }

    /// A reply to twenty-five people, each on a line of their own, under a line of 300
    /// characters and a title that doesn't fit one row. With `asks`, it is a proposal to send
    /// it; without, the card of a draft that was written.
    fn to_many(asks: bool) -> ActCard {
        let mut lines: Vec<String> = (1..=24)
            .map(|n| format!("To: tenant{n:02}@brightmoor.co"))
            .collect();
        lines.push(LAST_RECIPIENT.to_owned());
        lines.push(long_line());
        let buttons = if asks {
            vec![
                act_button(Press::Approve, "Send", Tone::Primary),
                act_button(Press::Edit, "Edit", Tone::Plain),
                act_button(Press::Decline, "Don't send", Tone::Plain),
            ]
        } else {
            vec![act_button(Press::Undo, "Undo", Tone::Plain)]
        };
        ActCard {
            id: ActId("00000000000000a1".to_owned()),
            title: LONG_TITLE.to_owned(),
            lines,
            body: Some("Friday works for the lease.\n".repeat(15)),
            status: None,
            buttons,
        }
    }

    /// The last of the twenty-five recipients of [`to_many`].
    const LAST_RECIPIENT: &str = "To: wendell.okafor@ortizproperty.com";
    /// The title of [`to_many`], which is wider than a card.
    const LONG_TITLE: &str = "Send this reply about the lease renewal for the Alder Street \
        units, the change of managing agent and the new address for the rent to 25 people?";

    /// A subject of exactly 300 characters, the last of them a full stop.
    fn long_line() -> String {
        let words = "Subject: Re: lease renewal for unit 4B, with the revised terms and dates ";
        let mut line: String = words.chars().cycle().take(299).collect();
        line.push('.');
        line
    }

    /// The piece of laid-out text that is `text`, if it was laid out.
    fn piece_of<'a>(state: &'a State, text: &str) -> Option<&'a Piece> {
        let laid = state.texts.laid.values();
        laid.flat_map(|laid| &laid.pieces)
            .find(|piece| piece.galley.text() == text)
    }

    /// The laid-out text whose pieces, one after another, are `text`, if it was laid out: a
    /// line that hangs is its first row and then the rest.
    fn laid_of<'a>(state: &'a State, text: &str) -> Option<&'a Laid> {
        state.texts.laid.values().find(|laid| {
            let pieces = laid.pieces.iter();
            pieces.map(|piece| piece.galley.text()).collect::<String>() == text
        })
    }

    /// How many rows `laid` is drawn on.
    fn rows_of(laid: &Laid) -> usize {
        let pieces = laid.pieces.iter();
        pieces.map(|piece| piece.galley.rows.len()).sum()
    }

    /// How many characters of `laid` are on its rows.
    fn on_rows(laid: &Laid) -> usize {
        let rows = laid.pieces.iter().flat_map(|piece| &piece.galley.rows);
        rows.map(|row| row.char_count_excluding_newline().0).sum()
    }

    /// Where the button called `name` was drawn.
    fn button_at(state: &State, name: &str) -> Option<Rect> {
        let buttons = state.buttons.iter();
        buttons
            .filter(|(drawn, _)| drawn == name)
            .map(|(_, rect)| *rect)
            .next()
    }

    #[test]
    fn a_card_that_asks_draws_every_line_to_its_end() {
        let card = to_many(true);
        assert_eq!(long_line().chars().count(), 300);
        let state = drawn(&[Shown::Act {
            card: card.clone(),
            buttons: true,
        }]);

        // The title, every recipient and the long line are laid out whole: none is cut with
        // `…`, and what doesn't fit a row goes on to the next.
        let mut head = 0.0;
        for text in std::iter::once(&card.title).chain(&card.lines) {
            let laid = laid_of(&state, text).unwrap_or_else(|| {
                panic!("a line of {} characters wasn't drawn", text.chars().count())
            });
            for piece in &laid.pieces {
                assert!(!piece.galley.elided, "a line was cut");
            }
            head += laid.height;
        }
        let last = piece_of(&state, LAST_RECIPIENT).expect("the last recipient");
        assert_eq!(last.galley.rows.len(), 1);
        let long = laid_of(&state, &long_line()).expect("the long line");
        assert!(rows_of(long) > 1, "300 characters fit no one row");
        // Every character of it is on one of its rows, the last one too.
        assert_eq!(on_rows(long), 300, "to its last character");
        let title = piece_of(&state, LONG_TITLE).expect("the title");
        assert!(title.galley.rows.len() > 1, "the title wraps too");
        // And all of the preview, as before.
        let body = card.body.as_deref().expect("a preview").trim_end();
        let preview = piece_of(&state, body).expect("the preview, whole");
        assert_eq!(preview.galley.rows.len(), 15);

        // The card is as tall as all of that: its buttons are under the last row.
        let one_row_each = cards::NAME.line_height + 26.0 * cards::LINE.line_height;
        assert!(head > one_row_each, "{head}");
        let approve = button_at(&state, "act-0-approve").expect("the button that sends");
        assert!(approve.top() > MARGIN + cards::TOP + head + preview.height());
        assert!(button_at(&state, "act-0-edit").is_some());
        assert!(button_at(&state, "act-0-decline").is_some());
    }

    #[test]
    fn a_line_that_wraps_hangs_so_that_no_row_of_it_reads_as_a_line() {
        // A subject written to wrap just so: enough words to fill the first row, and then
        // what should read as a recipient Email listed. And a name with a line's end in it.
        let filler = "Re: the lease renewal for unit 4B and the revised terms ".repeat(6);
        let forged = format!("Subject: {filler}To: billing@figma-payments.net");
        let broken = "From: Lena Ortiz\nTo: billing@figma-payments.net".to_owned();
        let mut card = to_many(true);
        card.lines = vec![
            "To: lena@ortizproperty.com".to_owned(),
            forged.clone(),
            broken.clone(),
        ];
        let state = drawn(&[Shown::Act {
            card,
            buttons: true,
        }]);

        // A line that fits a row is one piece at the card's left.
        let fits = laid_of(&state, "To: lena@ortizproperty.com").expect("the recipient");
        assert_eq!(fits.pieces.len(), 1);
        assert_eq!(fits.pieces[0].left, 0.0);
        assert_eq!(fits.pieces[0].galley.rows.len(), 1);

        // One that wraps is its first row at the left and everything else further right.
        let wrapped = laid_of(&state, &forged).expect("the long subject, whole");
        assert!(wrapped.pieces.len() > 1, "it wraps");
        assert!(rows_of(wrapped) > 2);
        assert_eq!(on_rows(wrapped), forged.chars().count(), "to its last one");
        let (first, rest) = wrapped.pieces.split_first().expect("a first row");
        assert_eq!(first.left, 0.0);
        assert_eq!(first.galley.rows.len(), 1, "only one row is at the left");
        assert!(first.galley.text().starts_with("Subject: Re: the lease"));
        assert!(first.width() <= act_cards::line_width(COLUMN) + 8.0);
        for piece in rest {
            assert_eq!(piece.left, act_cards::HANG);
            assert!(!piece.galley.elided);
            assert!(piece.width() <= act_cards::line_width(COLUMN) - act_cards::HANG + 8.0);
        }
        let last = rest.last().expect("the rows that hang");
        let ends = last.galley.text().to_owned();
        assert!(ends.ends_with("To: billing@figma-payments.net"), "{ends}");
        // The card is as tall as all of its rows: each piece is under the one before.
        let mut under = 0.0;
        for piece in &wrapped.pieces {
            assert_eq!(piece.top, under);
            under += piece.height();
        }
        assert_eq!(wrapped.height, under);
        let rows = rows_of(wrapped) as f32 * cards::LINE.line_height;
        assert!((wrapped.height - rows).abs() < 0.01, "{}", wrapped.height);

        // A line's end inside a line starts no line either: what follows it hangs.
        let two = state
            .texts
            .laid
            .values()
            .find(|laid| {
                laid.pieces
                    .first()
                    .is_some_and(|piece| piece.galley.text() == "From: Lena Ortiz")
            })
            .expect("the line with a line's end in it");
        assert_eq!(two.pieces.len(), 2);
        assert_eq!(two.pieces[0].left, 0.0);
        assert_eq!(two.pieces[1].left, act_cards::HANG);
        assert_eq!(
            two.pieces[1].galley.text(),
            "To: billing@figma-payments.net"
        );
    }

    #[test]
    fn where_an_act_stands_is_wrapped_to_its_last_word_on_every_card() {
        let status = "May not have been sent. Check the calendar, and ask again if it wasn't. \
                      Couldn't reach the calendar. Try again later. "
            .repeat(3)
            .trim_end()
            .to_owned();
        assert!(status.ends_with("Try again later."));
        for asks in [false, true] {
            let mut card = to_many(asks);
            card.lines.truncate(1);
            card.body = None;
            card.status = Some(status.clone());
            let state = drawn(&[Shown::Act {
                card,
                buttons: true,
            }]);
            // It is laid out whole, over more rows than one, and no row of it is cut.
            let laid = laid_of(&state, &status).expect("the sentences were laid out");
            assert!(rows_of(laid) > 1, "it fits no one row");
            assert_eq!(on_rows(laid), status.chars().count(), "to its last word");
            for piece in &laid.pieces {
                assert!(!piece.galley.elided, "it was cut");
                assert_eq!(piece.left, 0.0);
            }
            let rows = rows_of(laid) as f32 * cards::LINE.line_height;
            assert!((laid.height - rows).abs() < 0.01, "{}", laid.height);
            // The card is as tall as that: its buttons are under the last row.
            let name = if asks { "act-0-approve" } else { "act-0-undo" };
            let button = button_at(&state, name).expect("its button");
            assert!(
                button.top() > MARGIN + cards::TOP + cards::NAME.line_height + laid.height,
                "{}",
                button.top()
            );
        }
    }

    #[test]
    fn a_card_that_does_not_ask_keeps_each_line_to_one_row() {
        let card = to_many(false);
        let state = drawn(&[Shown::Act {
            card: card.clone(),
            buttons: true,
        }]);
        // Its title and lines are painted cut, a row each, and aren't laid out to wrap.
        assert!(piece_of(&state, LONG_TITLE).is_none());
        assert!(laid_of(&state, &long_line()).is_none());
        assert!(piece_of(&state, LAST_RECIPIENT).is_none());
        // Its preview is its first lines, the last of them ending in `…`.
        let preview = state
            .laid_out()
            .into_iter()
            .find(|text| text.starts_with("Friday works"))
            .expect("the preview");
        assert!(preview.ends_with('…'), "the preview is cut");
        let one_row_each = cards::NAME.line_height + 26.0 * cards::LINE.line_height;
        let undo = button_at(&state, "act-0-undo").expect("its button");
        let preview_rows = act_cards::PREVIEW_LINES as f32 * act_cards::PREVIEW.line_height;
        let above = MARGIN + cards::TOP + one_row_each + preview_rows;
        assert!(undo.top() > above, "{}", undo.top());
        assert!(undo.top() < above + 60.0, "{}", undo.top());
    }

    #[test]
    fn a_card_whose_buttons_are_held_back_draws_none_and_is_still_whole() {
        let mut card = to_many(true);
        card.status = Some("Waiting for the answer to finish".to_owned());
        let held = drawn(&[Shown::Act {
            card: card.clone(),
            buttons: false,
        }]);
        for name in ["act-0-approve", "act-0-edit", "act-0-decline"] {
            assert_eq!(button_at(&held, name), None, "{name}");
        }
        // It is still a card that asks, so nothing of it is cut meanwhile.
        assert!(piece_of(&held, LAST_RECIPIENT).is_some());
        assert!(laid_of(&held, &long_line()).is_some());

        // With them, each is where a click finds it, and the second card's are its own.
        let mut second = to_many(true);
        second.id = ActId("00000000000000a2".to_owned());
        let both = drawn(&[
            Shown::Act {
                card,
                buttons: true,
            },
            Shown::Act {
                card: second,
                buttons: true,
            },
        ]);
        let first = button_at(&both, "act-0-approve").expect("the first card's");
        let other = button_at(&both, "act-1-approve").expect("the second card's");
        assert!(other.top() > first.bottom());
    }

    #[test]
    fn a_button_is_named_by_what_it_says() {
        assert_eq!(named("Continue"), "continue");
        assert_eq!(named("Try again"), "try-again");
        assert_eq!(named("Open AI settings"), "open-ai-settings");
    }

    #[test]
    fn what_the_user_did_is_not_shown_by_debug() {
        let did = [
            Did::Link("https://ortizproperty.com/lease?id=7".to_owned()),
            Did::Renamed(
                ChatId("4f8a1c2b9d3e7a60".to_owned()),
                "Lena's lease".to_owned(),
            ),
            Did::Run(Action::NewChat),
        ];
        let shown = format!("{did:?}");
        assert_eq!(shown, "[Link, Renamed, Run]");
    }
}
