//! The steps line: what the agent did, folded to one line, or live while it works.
//!
//! An answer's steps are one line under the question ([`Shown::Steps`](super::chat::Shown)),
//! with a caret that unfolds them to a line each. While the run goes, the line is the step
//! under way beside a spinner, with `Stop` after it when the run is this page's to stop.

use egui::{CursorIcon, Id, Pos2, Rect, Sense, Ui, Vec2, pos2, vec2};
use exo_ui::{Family, Font, TextStyle};

/// A step's line: 12px/18px.
const LINE: TextStyle = TextStyle::new(Font::new(Family::Sans, 400), 12.0, 18.0);
/// The folded line's height.
const FOLDED: f32 = 20.0;
/// The caret's and the spinner's box, at the line's left.
const MARK: f32 = 12.0;
/// From the line's left to its text.
const INDENT: f32 = 18.0;
/// Between the live line's text and its `Stop`.
const STOP_GAP: f32 = 12.0;
/// The live line's button.
const STOP: &str = "Stop";

/// What a steps line is this frame.
pub(super) struct Steps<'a> {
    /// The one line the steps are folded into, or the step under way.
    pub folded: &'a str,
    /// Every step's line.
    pub lines: &'a [String],
    /// Whether the run is still going.
    pub live: bool,
    /// Whether the live line has `Stop`: the run is this page's, and not another tab's.
    pub stop: bool,
    /// Whether the lines show under the folded one.
    pub unfolded: bool,
}

/// What came of drawing a steps line.
pub(super) struct Drawn {
    /// Where the folded line takes clicks, if it unfolds.
    pub fold: Option<Rect>,
    /// Whether that was clicked.
    pub toggled: bool,
    /// Where the live line's `Stop` is, if it has one.
    pub stop: Option<Rect>,
    /// Whether that was clicked.
    pub stopped: bool,
}

impl Steps<'_> {
    /// Whether there is anything to unfold: a run that ended, with a step or more.
    fn unfolds(&self) -> bool {
        !self.live && !self.lines.is_empty()
    }

    /// How tall the line is, with its lines under it when they show.
    pub(super) fn height(&self) -> f32 {
        if self.unfolded && self.unfolds() {
            FOLDED + self.lines.len() as f32 * LINE.line_height
        } else {
            FOLDED
        }
    }

    /// Draws the line with its top left at `at`, `width` wide, at the time `now`.
    pub(super) fn show(&self, ui: &Ui, id: Id, at: Pos2, width: f32, now: f64) -> Drawn {
        let ctx = ui.ctx().clone();
        let palette = exo_ui::palette(&ctx);
        let painter = ui.painter();
        let ink = palette.text_base_subdued;
        let mark = Rect::from_min_size(pos2(at.x, at.y + 4.0), Vec2::splat(MARK));
        let mut drawn = Drawn {
            fold: None,
            toggled: false,
            stop: None,
            stopped: false,
        };
        let stop_width = LINE.width(&ctx, STOP);
        let room = if self.live && self.stop {
            width - INDENT - STOP_GAP - stop_width
        } else {
            width - INDENT
        }
        .max(0.0);
        let text_at = pos2(at.x + INDENT, at.y + 1.0);
        if self.live {
            exo_ui::paint_spinner(painter, mark, now, ink);
            let said = LINE.paint_line(painter, text_at, self.folded, ink, Some(room));
            if !self.stop {
                return drawn;
            }
            let stop = Rect::from_min_size(
                pos2(text_at.x + said + STOP_GAP, text_at.y),
                vec2(stop_width, LINE.line_height),
            );
            LINE.paint_line(painter, stop.min, STOP, palette.link_text_primary, None);
            drawn.stopped = ui
                .interact(stop, id.with("stop"), Sense::click())
                .on_hover_cursor(CursorIcon::PointingHand)
                .clicked();
            drawn.stop = Some(stop);
            return drawn;
        }
        if self.unfolds() {
            let hit = Rect::from_min_size(at, vec2(width, FOLDED));
            let response = ui
                .interact(hit, id, Sense::click())
                .on_hover_cursor(CursorIcon::PointingHand);
            let caret = if self.unfolded {
                "legacy/DEPRECATED_downCaret"
            } else {
                "legacy/DEPRECATED_rightCaret"
            };
            let ink = if response.hovered() {
                palette.text_base_default
            } else {
                ink
            };
            exo_ui::paint_icon(ui, caret, exo_ui::icon_rect(&ctx, caret, mark), ink);
            LINE.paint_line(painter, text_at, self.folded, ink, Some(room));
            drawn.fold = Some(hit);
            drawn.toggled = response.clicked();
        } else {
            LINE.paint_line(painter, text_at, self.folded, ink, Some(room));
        }
        if self.unfolded && self.unfolds() {
            for (index, line) in self.lines.iter().enumerate() {
                LINE.paint_line(
                    painter,
                    pos2(text_at.x, at.y + FOLDED + index as f32 * LINE.line_height),
                    line,
                    ink,
                    Some(room),
                );
            }
        }
        drawn
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_steps_line_is_as_tall_as_what_it_shows() {
        let lines = [
            "Searched mail for \"renewal\" · 2 threads".to_owned(),
            "Read a thread".to_owned(),
        ];
        let steps = |live, unfolded| Steps {
            folded: "Searched mail for \"renewal\" · 2 threads · Read a thread",
            lines: &lines,
            live,
            stop: live,
            unfolded,
        };
        assert_eq!(steps(false, false).height(), 20.0);
        assert_eq!(steps(false, true).height(), 56.0);
        // A run under way shows the step it is on, and unfolds nothing.
        assert_eq!(steps(true, true).height(), 20.0);
        let none = Steps {
            folded: "Thinking",
            lines: &[],
            live: false,
            stop: false,
            unfolded: true,
        };
        assert_eq!(none.height(), 20.0);
    }
}
