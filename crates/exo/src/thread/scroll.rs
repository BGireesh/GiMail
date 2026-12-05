//! Scroll positioning, keyboard paging/stepping, and scroll animations in the open thread.

use std::collections::HashMap;

use egui::{Rect, Ui};
use exo_ui::motion::CubicBezier;

use super::{
    Action, Entry, Layout, MESSAGES_MARGIN_TOP, MESSAGES_PADDING_TOP, Placed, STEP, ThreadView,
    header, highlight, message, overflow,
};
use crate::{body::Bodies, notes::Notes};

/// Four steps: where a message lands below the top when scrolled to, and how far ↑/↓ scroll
/// within one.
const IDEAL_TOP: f32 = 4.0 * STEP;
/// 16px: how far a message may poke out before ↑/↓ or N/P reposition.
const SLACK: f32 = 16.0;
/// The keyboard's scroll animation, an estimate.
const SCROLL_DURATION: f32 = 0.2;
/// Opening a draft scrolls to it over 500ms.
const DRAFT_SCROLL_DURATION: f32 = 0.5;
/// While typing, a draft's bottom stays this far above the messages'.
const DRAFT_MARGIN_BOTTOM: f32 = 28.0;

/// An animated scroll.
#[derive(Clone, Copy, Debug)]
pub(super) struct ScrollAnimation {
    pub(super) from: f32,
    pub(super) to: f32,
    pub(super) started: f64,
    pub(super) duration: f32,
}

/// Scroll offsets, wide-column widths, animation, viewport/content geometry, layout placement,
/// scrollbars, and focus highlight.
#[derive(Default)]
pub(super) struct ScrollState {
    /// Vertical scroll offset, in px.
    pub(super) scroll: f32,
    /// Horizontal scroll offset and limit in a widened column, in px.
    pub(super) scroll_x: f32,
    pub(super) max_scroll_x: f32,
    /// Expanded messages whose bodies are wider than the standard column, mapped to their width.
    pub(super) wide: HashMap<String, f32>,
    pub(super) animation: Option<ScrollAnimation>,
    /// The first layout scrolls to a new thread's starting position.
    pub(super) positioned: bool,
    /// A message to bring into view on the next frame.
    pub(super) reveal: Option<(String, isize)>,
    /// The message whose draft to bring into view.
    pub(super) reveal_draft: Option<String>,
    /// Whether the draft being typed in showed when last looked at.
    pub(super) draft_was_in_view: bool,
    /// The wheel scrolled the draft being typed in out of its place at the bottom, when the draft
    /// had had this many changes and the thread's drafts were this tall together. The thread then
    /// stays where the wheel left it, to read while replying, until the draft changes or the
    /// drafts' height does. Moving the caret alone, or text still being composed (IME), leaves
    /// the thread where it is.
    pub(super) draft_let_go: Option<(u64, f32)>,
    /// Scroll to the end once everything is measured (a reply was just sent).
    pub(super) reveal_end: bool,
    /// A note to bring into view on the next frame.
    pub(super) reveal_note: Option<String>,
    /// The message column on screen, under the header, from the last frame.
    pub(super) messages: Option<Rect>,
    /// `+ Add thread note` under the header, as last drawn.
    pub(super) add_note: Option<Rect>,
    /// Where each message's card or row was painted last frame, those in view.
    pub(super) cards: Vec<(String, Rect)>,
    /// The message column's visible height and the content's, from the last frame.
    pub(super) viewport: f32,
    pub(super) content: f32,
    /// Each item's top in the content and its height, from the last frame.
    pub(super) tops: Vec<(f32, f32)>,
    /// The column's entries as last laid out, and where its content ends.
    pub(super) entries: Vec<Placed>,
    pub(super) end: f32,
    /// The wheel gesture under way, and the body it scrolls sideways if any.
    pub(super) gesture: overflow::Gesture,
    /// The messages' vertical and horizontal scrollbars.
    pub(super) scrollbar: exo_ui::Scrollbar,
    pub(super) scrollbar_x: exo_ui::Scrollbar,
    /// The bar that slides to the focused message.
    pub(super) highlight: highlight::Highlight,
}

impl ThreadView {
    /// How far the messages are scrolled, in px.
    pub fn scroll(&self) -> f32 {
        self.scroll_state.scroll
    }

    /// ↓ / ↑: scrolls within the focused message, and past its edge moves to the next or previous
    /// message. A press that isn't held (`repeat`) moves past the first message to the header,
    /// and past the last to the Show New Messages bar.
    pub fn arrow(&mut self, delta: isize, repeat: bool) {
        let Some(at) = self.focus_index() else { return };
        let Some(&(top, height)) = self.scroll_state.tops.get(at) else {
            return;
        };
        let (view_top, view_bottom) = (
            self.scroll_state.scroll,
            self.scroll_state.scroll + self.scroll_state.viewport,
        );
        let target = if delta > 0 && top + height > view_bottom {
            Some(self.scroll_state.scroll + IDEAL_TOP)
        } else if delta < 0 && top < view_top {
            Some(self.scroll_state.scroll - IDEAL_TOP)
        } else {
            None
        };
        match target {
            Some(to) if self.clamp_scroll(to) != self.scroll_state.scroll => self.animate_to(to),
            _ if !repeat && self.arrow_out(delta, at) => {}
            _ => self.next_message(delta),
        }
    }

    /// Space / ⇧Space: scrolls a page down or up, then focuses the message nearest the middle.
    pub fn page(&mut self, direction: isize) {
        let viewport = self.scroll_state.viewport;
        let page = viewport - MESSAGES_PADDING_TOP - SLACK;
        let to = self.clamp_scroll(self.scroll_state.scroll + direction as f32 * page);
        self.animate_to(to);
        let middle = to + viewport / 2.0;
        let central = self
            .scroll_state
            .tops
            .iter()
            .position(|&(top, height)| top + height + 16.0 > middle);
        let at = match (direction, central) {
            _ if to <= 0.0 => 0,
            _ if to >= self.max_scroll() => self.items.len().saturating_sub(1),
            (_, Some(at)) => at,
            (_, None) => self.items.len().saturating_sub(1),
        };
        if let Some(item) = self.items.get(at) {
            self.focus = Some(item.id.clone());
        }
    }

    /// `g g` / ⌘↑ and ⇧G / ⌘↓: focuses the first or last message and scrolls to the top or
    /// bottom.
    pub fn jump(&mut self, to_end: bool) {
        let at = if to_end {
            self.items.len().saturating_sub(1)
        } else {
            0
        };
        if let Some(item) = self.items.get(at) {
            self.focus = Some(item.id.clone());
        }
        let to = if to_end { self.max_scroll() } else { 0.0 };
        self.animate_to(to);
    }

    pub(super) fn max_scroll(&self) -> f32 {
        (self.scroll_state.content - self.scroll_state.viewport).max(0.0)
    }

    pub(super) fn clamp_scroll(&self, to: f32) -> f32 {
        to.clamp(0.0, self.max_scroll())
    }

    pub(super) fn animate_to(&mut self, to: f32) {
        self.animate_over(to, SCROLL_DURATION);
    }

    pub(super) fn animate_over(&mut self, to: f32, duration: f32) {
        let to = self.clamp_scroll(to);
        self.scroll_state.animation = Some(ScrollAnimation {
            from: self.scroll_state.scroll,
            to,
            started: f64::NAN,
            duration,
        });
    }

    /// Where each message in view was painted last frame: its id and its card or row (for
    /// tests).
    pub fn card_rects(&self) -> Vec<(String, Rect)> {
        self.scroll_state.cards.clone()
    }

    /// Scrolls note `id`'s card into view once the thread is laid out: from the notes pane's
    /// timeline, or a search result opened for it.
    pub fn reveal_note(&mut self, id: &str) {
        self.scroll_state.reveal_note = Some(id.to_owned());
    }

    /// The message column on screen, under the header, as last drawn.
    pub fn messages_rect(&self) -> Rect {
        self.scroll_state.messages.unwrap_or(Rect::NOTHING)
    }

    /// `+ Add thread note` pinned under the header, as last drawn. None while notes show in the
    /// pane only.
    pub fn add_note_rect(&self) -> Option<Rect> {
        self.scroll_state.add_note
    }

    /// Brings note `id`'s card into view, as the notes pane's timeline asks: its top under the
    /// messages' padding when it's above the fold, else its bottom above the messages'. A note
    /// the column doesn't show is left alone.
    fn scroll_to_note(&mut self, id: &str, notes: &exo_store::ThreadNotes) {
        let Some(placed) = self
            .scroll_state
            .entries
            .iter()
            .find(|placed| match placed.entry {
                Entry::ThreadNote(at) | Entry::MessageNote(at) => {
                    notes.notes.get(at).is_some_and(|note| note.id == id)
                }
                _ => false,
            })
            .copied()
        else {
            return;
        };
        self.scroll_to_placed(placed);
    }

    /// Brings the note editor into view: its top under the messages' padding when it's above
    /// the fold, else its bottom above the messages'.
    fn scroll_to_note_editor(&mut self) {
        let Some(placed) = self
            .scroll_state
            .entries
            .iter()
            .find(|placed| placed.entry == Entry::NoteEditor)
            .copied()
        else {
            return;
        };
        self.scroll_to_placed(placed);
    }

    /// Scrolls `placed` into view: its top under the messages' padding when it's above the fold,
    /// else its bottom above the messages'.
    fn scroll_to_placed(&mut self, placed: Placed) {
        let (top, bottom) = (placed.top, placed.top + placed.height);
        let above = top - MESSAGES_PADDING_TOP;
        let viewport = self.scroll_state.viewport;
        if above < self.scroll_state.scroll {
            self.animate_to(above);
        } else if bottom > self.scroll_state.scroll + viewport - DRAFT_MARGIN_BOTTOM {
            self.animate_to((bottom - viewport + DRAFT_MARGIN_BOTTOM).min(above));
        }
    }

    /// Brings a caret typed or moved past the fold in the note editor back into view, as a
    /// reply's is. (With notes in the pane only, the pane keeps its own.)
    fn keep_note_caret_in_view(&mut self, notes: &mut Notes) {
        if !self
            .scroll_state
            .entries
            .iter()
            .any(|placed| placed.entry == Entry::NoteEditor)
        {
            return;
        }
        let Some(caret) = notes.take_caret() else {
            return;
        };
        if self.scroll_state.animation.is_some() {
            return;
        }
        let Some(messages) = self.scroll_state.messages else {
            return;
        };
        let top = messages.top() + MESSAGES_PADDING_TOP;
        let bottom = messages.bottom() - DRAFT_MARGIN_BOTTOM;
        if caret.bottom() > bottom {
            self.scroll_state.scroll =
                self.clamp_scroll(self.scroll_state.scroll + caret.bottom() - bottom);
        } else if caret.top() < top {
            self.scroll_state.scroll =
                self.clamp_scroll(self.scroll_state.scroll + caret.top() - top);
        }
    }

    /// Focuses message `id` and scrolls its new draft into view on the next frame.
    pub fn reveal_draft(&mut self, id: &str) {
        self.focus = Some(id.to_owned());
        self.scroll_state.reveal_draft = Some(id.to_owned());
    }

    /// Focuses message `id`, a reply just sent that the next copy of the thread has, and scrolls
    /// to the end once it's measured.
    pub fn reveal_sent(&mut self, id: &str) {
        self.focus = Some(id.to_owned());
        self.scroll_state.reveal_end = true;
        // Shown at once, not behind the Show New Messages bar.
        self.action.admitted.insert(id.to_owned());
    }

    /// Where a newly opened thread scrolls: past all but four of the collapsed messages above the
    /// first expanded one. When the only expanded message is the last, the scroll puts that
    /// message `IDEAL_TOP` below the top instead.
    pub(super) fn initial_scroll(&self, collapsed_scroll: f32) -> f32 {
        let first_expanded = self.items.iter().position(|item| item.expanded);
        let target = match first_expanded {
            Some(at) if at + 1 == self.items.len() => self.scroll_state.tops[at].0 - IDEAL_TOP,
            _ => collapsed_scroll,
        };
        self.clamp_scroll(target)
    }

    /// Scrolls to what an in-message link pointed at, `top` CSS px down message `id`'s body, so
    /// that it starts just under the scrolled header.
    pub(super) fn scroll_to_anchor(
        &mut self,
        ui: &Ui,
        layout: &Layout,
        id: &str,
        top: f32,
        bodies: &Bodies,
    ) {
        let Some(at) = self.items.iter().position(|item| item.id == id) else {
            return;
        };
        let Some(message) = self.message(id) else {
            return;
        };
        let body = message::body_offset(self.items[at].header_expanded, message);
        let invite = self.invite_block(ui, id, self.item_layout(layout, at).inner.width(), bodies);
        // The messages start under the header's bottom padding. Once scrolled, the header ends
        // `SCROLLED_INSET` above its bottom.
        let under_header = -MESSAGES_MARGIN_TOP - header::SCROLLED_INSET;
        self.scroll_state.animation = None;
        self.scroll_state.scroll =
            self.clamp_scroll(self.scroll_state.tops[at].0 + body + invite + top - under_header);
    }

    /// Brings a draft into view. A card that fits is scrolled up to its top. Otherwise the draft's
    /// bottom is brought into view.
    pub(super) fn scroll_to_draft(&mut self, id: &str) {
        let Some(at) = self.items.iter().position(|item| item.id == id) else {
            return;
        };
        let Some(&(top, height)) = self.scroll_state.tops.get(at) else {
            return;
        };
        let viewport = self.scroll_state.viewport;
        let fits = height + MESSAGES_PADDING_TOP <= viewport;
        let to = if fits && top < self.scroll_state.scroll + MESSAGES_PADDING_TOP {
            top - MESSAGES_PADDING_TOP
        } else if top + height > self.scroll_state.scroll + viewport - DRAFT_MARGIN_BOTTOM {
            if fits {
                top - MESSAGES_PADDING_TOP
            } else {
                top + height - viewport + DRAFT_MARGIN_BOTTOM
            }
        } else {
            return;
        };
        self.animate_over(to, DRAFT_SCROLL_DURATION);
    }

    /// The lowest bottom of the messages with a draft under them, in the content.
    fn drafts_bottom(&self, drafts: &HashMap<String, f32>) -> Option<f32> {
        self.items
            .iter()
            .zip(&self.scroll_state.tops)
            .filter(|(item, _)| drafts.get(&item.id).is_some_and(|height| *height > 0.0))
            .map(|(_, (top, height))| top + height)
            .reduce(f32::max)
    }

    /// Where the thread scrolls to keep the drafts' bottom 28px above the messages' bottom, when
    /// it is lower than that.
    fn draft_scroll(&self, drafts: &HashMap<String, f32>) -> Option<f32> {
        let viewport = self.scroll_state.viewport;
        self.drafts_bottom(drafts)
            .filter(|bottom| *bottom > self.scroll_state.scroll + viewport - DRAFT_MARGIN_BOTTOM)
            .map(|bottom| self.clamp_scroll(bottom - viewport + DRAFT_MARGIN_BOTTOM))
    }

    /// Whether the drafts' bottom is lower than where [`Self::keep_draft_in_view`] keeps it, by
    /// more than the scroll's rounding to a device pixel.
    fn draft_bottom_below_view(&self, drafts: &HashMap<String, f32>) -> bool {
        self.draft_scroll(drafts)
            .is_some_and(|to| to > self.scroll_state.scroll + 1.0)
    }

    /// Keeps the focused draft's bottom 28px above the messages' bottom.
    pub(super) fn keep_draft_in_view(&mut self, drafts: &HashMap<String, f32>) {
        if let Some(to) = self.draft_scroll(drafts) {
            self.scroll_state.scroll = to;
        }
    }

    /// Whether a draft (its form, at the bottom of its message's card) shows in the viewport.
    pub(super) fn draft_in_view(&self, drafts: &HashMap<String, f32>) -> bool {
        let (view_top, view_bottom) = (
            self.scroll_state.scroll,
            self.scroll_state.scroll + self.scroll_state.viewport,
        );
        self.items
            .iter()
            .zip(&self.scroll_state.tops)
            .any(|(item, (top, height))| {
                drafts.get(&item.id).is_some_and(|draft| {
                    *draft > 0.0 && top + height - draft < view_bottom && top + height > view_top
                })
            })
    }

    /// N moving onto a message just below the fold scrolls a step. A message that's out of view
    /// scrolls to `IDEAL_TOP` below the top.
    pub(super) fn scroll_to_message(&mut self, id: &str, direction: isize) {
        let Some(at) = self.items.iter().position(|item| item.id == id) else {
            return;
        };
        let Some(&(top, height)) = self.scroll_state.tops.get(at) else {
            return;
        };
        let (view_top, view_bottom) = (
            self.scroll_state.scroll,
            self.scroll_state.scroll + self.scroll_state.viewport,
        );
        if direction > 0 && top > view_bottom - IDEAL_TOP / 2.0 && top < view_bottom + IDEAL_TOP {
            self.animate_to(self.scroll_state.scroll + IDEAL_TOP);
        } else if top + SLACK > view_bottom || top + height - SLACK < view_top {
            self.animate_to(top - IDEAL_TOP);
        }
    }

    /// Applies initial positioning, pending reveals, draft tracking, animations, wheel input, and
    /// device-pixel snapping to `self.scroll_state.scroll`.
    #[expect(
        clippy::too_many_arguments,
        reason = "advances one frame's scroll state from layout and input"
    )]
    pub(super) fn settle_scroll(
        &mut self,
        ui: &Ui,
        layout: &Layout,
        messages: Rect,
        collapsed_scroll: f32,
        anchored: Option<(String, f32)>,
        reveal: Option<egui::Vec2>,
        wheel_y: f32,
        typing: bool,
        followed: Option<u64>,
        bodies: &Bodies,
        drafts: Option<&crate::compose::Inline<'_>>,
        draft_heights: &HashMap<String, f32>,
        actions: &mut Vec<Action>,
        now: f64,
        scale: f32,
        notes: &mut Notes,
        all_notes: &exo_store::ThreadNotes,
    ) {
        let measured = self
            .items
            .iter()
            .all(|item| !item.expanded || bodies.height_known(&item.id));
        if !self.scroll_state.positioned && measured {
            self.scroll_state.positioned = true;
            self.scroll_state.scroll = self.initial_scroll(collapsed_scroll);
        }
        if let Some((id, direction)) = self.scroll_state.reveal.take() {
            self.scroll_to_message(&id, direction);
        }
        if let Some(id) = self.scroll_state.reveal_draft.take().filter(|_| measured) {
            self.scroll_to_draft(&id);
        }
        if self.scroll_state.reveal_end && measured {
            self.scroll_state.reveal_end = false;
            self.animate_to(self.max_scroll());
        }
        if let Some((id, top)) = anchored {
            self.scroll_to_anchor(ui, layout, &id, top, bodies);
        }
        // With notes in the pane only, the pane scrolls to its own editor.
        if notes.placement() == exo_store::NotesPlacement::Thread && notes.take_reveal() {
            self.scroll_to_note_editor();
        }
        self.keep_note_caret_in_view(notes);
        // Once the thread has its first position, which would otherwise undo the scroll.
        if self.scroll_state.positioned
            && let Some(id) = self.scroll_state.reveal_note.take()
        {
            self.scroll_to_note(&id, all_notes);
        }
        // In the items' order, so the sum is the same from frame to frame.
        let drafts_height: f32 = self
            .items
            .iter()
            .filter_map(|item| draft_heights.get(&item.id))
            .sum();
        let followed = followed.map(|edits| (edits, drafts_height));
        if self.scroll_state.draft_let_go != followed {
            self.scroll_state.draft_let_go = None;
        }
        if followed.is_some()
            && self.scroll_state.draft_let_go.is_none()
            && self.scroll_state.animation.is_none()
        {
            self.keep_draft_in_view(draft_heights);
        }
        // When the draft being typed in scrolls away, suggest popping it out.
        if typing {
            let in_view = self.draft_in_view(draft_heights);
            if self.scroll_state.draft_was_in_view && !in_view {
                actions.push(Action::PopOutHint);
            }
            self.scroll_state.draft_was_in_view = in_view;
        }
        if let Some(animation) = &mut self.scroll_state.animation {
            if animation.started.is_nan() {
                animation.started = now;
            }
            let progress = ((now - animation.started) as f32 / animation.duration).min(1.0);
            self.scroll_state.scroll =
                animation.from + (animation.to - animation.from) * CubicBezier::EASE.at(progress);
            if progress >= 1.0 {
                self.scroll_state.animation = None;
            } else {
                ui.ctx().request_repaint();
            }
        }
        let mut wheeled = false;
        if ui.rect_contains_pointer(messages) {
            let pointer = ui.input(|input| input.pointer.hover_pos());
            // A reply at its max height scrolls its own body first.
            let form = pointer
                .zip(drafts)
                .is_some_and(|(at, drafts)| drafts.takes_wheel(at, wheel_y));
            if wheel_y != 0.0 && !form {
                self.scroll_state.animation = None;
                self.scroll_state.scroll -= wheel_y;
                wheeled = true;
            }
        }
        if let Some(delta) = reveal.map(|reveal| reveal.y).filter(|delta| *delta != 0.0) {
            self.scroll_state.animation = None;
            self.scroll_state.scroll += delta;
        }
        self.scroll_state.scroll = self.clamp_scroll(self.scroll_state.scroll);
        // Scroll offsets land on device pixels, as Chromium's do.
        self.scroll_state.scroll = (self.scroll_state.scroll * scale).round() / scale;
        // The wheel lets go of the draft only by moving it from where it's kept.
        if wheeled && followed.is_some() && self.draft_bottom_below_view(draft_heights) {
            self.scroll_state.draft_let_go = followed;
        }
    }
}
