//! The Improve writing panel: the right pane while a [`Rewrite`] exists.
//!
//! Under the title is the rewrite, drawn formatted by an editor that takes no presses and no
//! keys, and scrolled when it's long. Under that are `Writing…` while a request is in progress,
//! what went wrong when one failed, `Accept` and `Discard`, the three follow-ups, the box for a
//! typed instruction, and last the name of what answered. When nothing can be rewritten any
//! more, the panel has only a sentence and `Close`.
//!
//! The panel is laid out like the Settings menu: the same title, side padding and room for the
//! pane's footer.

use egui::{CursorIcon, Rect, Sense, Ui, UiBuilder, pos2, vec2};
use exo_ai::Choice;
use exo_editor::EditorStyle;
use exo_ui::{ActionKind, DIALOG_ACTION_HEIGHT, DialogAction, Family, Font, TextStyle};

use super::rewrite::{Ask, MAX_INSTRUCTION, Rewrite, Step, instruction_id};

/// The panel's title, and its first follow-up.
const IMPROVE: &str = "Improve writing";
/// Beside the spinner while a request is in progress.
const WRITING: &str = "Writing…";
const ACCEPT: &str = "Accept";
const DISCARD: &str = "Discard";
const SHORTEN: &str = "Shorten";
const LENGTHEN: &str = "Lengthen";
/// The box's placeholder.
const TELL: &str = "Tell AI what to change";
/// The only button when nothing can be rewritten any more.
const CLOSE: &str = "Close";
/// The link under an error the AI settings can fix.
const SETTINGS: &str = "Open AI settings";

/// The title's top, as the Settings menu's: `padding: 36px 2rem 16px` around a 20px line.
const TITLE_TOP: f32 = 36.0;
/// Where the panel's body starts.
const BODY_TOP: f32 = 72.0;
/// The right pane's footer, which the panel stays above.
const FOOTER_HEIGHT: f32 = 62.0;
/// The title: 16px/20px.
const TITLE: TextStyle = TextStyle::new(Font::new(Family::Sans, 400), 16.0, 20.0);
/// Everything else the panel writes itself: 12px/20px.
const LINE: TextStyle = TextStyle::new(Font::new(Family::Sans, 400), 12.0, 20.0);
/// The cross: a 12px icon in a 28px square that takes the click.
const CROSS: f32 = 12.0;
const CROSS_HIT: f32 = 28.0;
/// The spinner, and the gap before `Writing…`.
const SPINNER: f32 = 14.0;
const SPINNER_GAP: f32 = 8.0;
/// Between the panel's parts.
const PART_GAP: f32 = 16.0;
/// Between `Accept` and `Discard`.
const ACTION_GAP: f32 = 8.0;
/// Between the follow-ups on a line, and between their lines when the pane is too narrow for one.
const FOLLOW_GAP: f32 = 16.0;
const FOLLOW_ROW_GAP: f32 = 4.0;
/// Between the box's rule and the name of what answered.
const NAME_ABOVE: f32 = 8.0;
/// The least height the rewrite gets, however much is under it.
const LEAST_REWRITE: f32 = 60.0;
/// How faint the old rewrite is while a new one is written.
const DIMMED: f32 = 0.45;

/// Where each of several things `widths` wide goes when they follow one another `gap` apart on
/// lines `room` wide: its line, and how far from the line's start. One that doesn't fit starts
/// the next line.
fn flow(widths: &[f32], gap: f32, room: f32) -> Vec<(usize, f32)> {
    let (mut row, mut x) = (0, 0.0_f32);
    widths
        .iter()
        .map(|&width| {
            if x > 0.0 && x + width > room {
                row += 1;
                x = 0.0;
            }
            let at = (row, x);
            x += width + gap;
            at
        })
        .collect()
}

/// What the panel has under the rewrite. It's worked out before anything is drawn, so the
/// rewrite gets the room that is left.
struct Under {
    /// Whether the spinner and `Writing…` show.
    writing: bool,
    /// The lines of what went wrong, or of the panel's note.
    message: Vec<String>,
    /// Whether `Open AI settings` follows the message.
    link: bool,
    /// Whether the panel has only its note and `Close`.
    note: bool,
    /// Where each follow-up goes ([`flow`]).
    follow: Vec<(usize, f32)>,
    /// The name of what answered.
    name: Option<String>,
}

impl Under {
    /// How tall the follow-ups are.
    fn follow_height(&self) -> f32 {
        let rows = self.follow.last().map_or(1, |(row, _)| row + 1);
        rows as f32 * LINE.line_height + (rows - 1) as f32 * FOLLOW_ROW_GAP
    }

    /// How tall everything under the rewrite is, with the gap over each part.
    fn height(&self) -> f32 {
        let mut height = PART_GAP + DIALOG_ACTION_HEIGHT;
        if self.writing {
            height += PART_GAP + LINE.line_height;
        }
        if !self.message.is_empty() {
            let lines = self.message.len() + usize::from(self.link);
            height += PART_GAP + lines as f32 * LINE.line_height;
        }
        if !self.note {
            height += PART_GAP + self.follow_height() + PART_GAP + LINE.line_height + 1.0;
            if self.name.is_some() {
                height += NAME_ABOVE + LINE.line_height;
            }
        }
        height
    }
}

/// What a frame of the panel came to.
struct Outcome {
    /// What a click or Enter asked for.
    step: Option<Step>,
    /// Whether the box has the keyboard.
    typing: bool,
    /// Whether the step is a click on a follow-up, which leaves the pointer where `Writing…`
    /// pushes `Discard` to.
    followed: bool,
}

/// Draws the panel for `rewrite` in `pane` (the right pane's inside), above the pane's footer.
/// `default` is what a request would go to now, which the last line names until something has
/// answered.
fn show(
    ui: &mut Ui,
    pane: Rect,
    rem: f32,
    now: f64,
    rewrite: &mut Rewrite,
    default: Option<Choice>,
) -> Outcome {
    let ctx = ui.ctx().clone();
    let palette = exo_ui::palette(&ctx);
    let carbon = palette.theme == exo_ui::Theme::Carbon;
    let clip = pane.intersect(ui.clip_rect());
    let mut ui = ui.new_child(UiBuilder::new().max_rect(pane).id_salt("rewrite-panel"));
    ui.set_clip_rect(clip);
    let painter = ui.painter().clone();
    let left = pane.left() + 2.0 * rem;
    let width = pane.width() - 4.0 * rem;
    let right = left + width;
    let mut step = None;
    let mut typing = false;
    let mut followed = false;
    rewrite.buttons.clear();

    // The title, and the cross at its right with its icon's edge on the text's edge.
    let title_top = pane.top() + TITLE_TOP;
    TITLE.paint_line(
        &painter,
        pos2(left, title_top),
        IMPROVE,
        palette.ink(0.8, 0.85),
        Some(width - CROSS_HIT),
    );
    let cross_hit = Rect::from_center_size(
        pos2(right - CROSS / 2.0, title_top + TITLE.line_height / 2.0),
        vec2(CROSS_HIT, CROSS_HIT),
    );
    let cross = Rect::from_center_size(cross_hit.center(), vec2(CROSS, CROSS));
    if exo_ui::IconButton::new("legacy/close")
        .show(&ui, exo_ui::id(&ctx, "rewrite-close"), cross_hit, cross)
        .clicked()
    {
        step = Some(Step::Discard);
    }
    rewrite.buttons.push(("close", cross_hit));

    let body = Rect::from_min_max(
        pos2(left, pane.top() + BODY_TOP),
        pos2(right, pane.bottom() - FOOTER_HEIGHT),
    );
    let running = rewrite.is_running();
    let note = rewrite.is_note();
    // `Writing…` has just pushed the buttons down, under a pointer that was on a follow-up.
    let settling = rewrite.is_settling(ctx.input(|input| input.time));
    let follow_ups = [
        ("improve", IMPROVE, Ask::Improve),
        ("shorten", SHORTEN, Ask::Shorten),
        ("lengthen", LENGTHEN, Ask::Lengthen),
    ];
    let widths: Vec<f32> = follow_ups
        .iter()
        .map(|(_, label, _)| LINE.width(&ctx, label))
        .collect();
    let under = Under {
        writing: running,
        message: rewrite
            .message()
            .map(|message| LINE.wrap(&ctx, message, width))
            .unwrap_or_default(),
        link: rewrite.links_settings(),
        note,
        follow: flow(&widths, FOLLOW_GAP, width),
        name: rewrite.named().or(default).map(Choice::name),
    };

    // The rewrite, in the room the rest leaves. An old one is faint while a new one is written.
    let mut y = body.top() - PART_GAP;
    let content = rewrite
        .preview_editor()
        .map(|editor| editor.height(&ui, width, left));
    if let Some(content) = content {
        let room = (body.height() - under.height()).max(LEAST_REWRITE);
        let view = Rect::from_min_size(body.min, vec2(width, content.min(room)));
        if ui.rect_contains_pointer(view) {
            rewrite.scroll -= ui.input(|input| input.smooth_scroll_delta.y);
        }
        rewrite.scroll = rewrite
            .scroll
            .clamp(0.0, (content - view.height()).max(0.0));
        let scroll = rewrite.scroll;
        if let Some(editor) = rewrite.preview_editor() {
            let page = Rect::from_min_size(pos2(left, view.top() - scroll), vec2(width, content));
            let mut child =
                ui.new_child(UiBuilder::new().max_rect(page).id_salt("rewrite-preview"));
            child.set_clip_rect(view.intersect(clip));
            if running {
                child.set_opacity(DIMMED);
            }
            let shown = editor.ui(&mut child, &EditorStyle::default());
            // Read-only, as a note's card is: an overlay takes the presses, and the editor gives
            // up the keyboard.
            ui.interact(
                view,
                exo_ui::id(&ctx, "rewrite-preview-off"),
                Sense::click_and_drag(),
            );
            ui.memory_mut(|memory| memory.surrender_focus(shown.response.id));
        }
        rewrite.bar.show(
            &ui,
            exo_ui::id(&ctx, "rewrite-preview-bar"),
            view,
            scroll,
            content,
        );
        y = view.bottom();
    }

    if under.writing {
        y += PART_GAP;
        let spinner = Rect::from_min_size(
            pos2(left, y + (LINE.line_height - SPINNER) / 2.0),
            vec2(SPINNER, SPINNER),
        );
        exo_ui::paint_spinner(&painter, spinner, now, palette.text_base_subdued);
        LINE.paint_line(
            &painter,
            pos2(spinner.right() + SPINNER_GAP, y),
            WRITING,
            palette.text_base_subdued,
            None,
        );
        y += LINE.line_height;
    }

    if !under.message.is_empty() {
        y += PART_GAP;
        let ink = if rewrite.is_failed() {
            palette.text_critical_default
        } else {
            palette.text_base_default
        };
        for line in &under.message {
            LINE.paint_line(&painter, pos2(left, y), line, ink, Some(width));
            y += LINE.line_height;
        }
        if under.link {
            let link_width = LINE.paint_line(
                &painter,
                pos2(left, y),
                SETTINGS,
                palette.link_text_primary,
                None,
            );
            let hit = Rect::from_min_size(pos2(left, y), vec2(link_width, LINE.line_height));
            if ui
                .interact(hit, exo_ui::id(&ctx, "rewrite-settings"), Sense::click())
                .on_hover_cursor(CursorIcon::PointingHand)
                .clicked()
            {
                step = Some(Step::Settings);
            }
            rewrite.buttons.push(("settings", hit));
            y += LINE.line_height;
        }
    }

    // `Accept` is off while a request is in progress and while there's no rewrite. For a moment
    // after a follow-up starts its request, `Discard` takes no click either: it's now where the
    // follow-ups were, and a second click meant for one would stop the request.
    y += PART_GAP;
    let actions = if note {
        vec![("close", CLOSE, ActionKind::Plain, Step::Discard, true)]
    } else {
        let can_accept = rewrite.accepted().is_some();
        vec![
            (
                "accept",
                ACCEPT,
                ActionKind::Primary,
                Step::Accept,
                can_accept,
            ),
            ("discard", DISCARD, ActionKind::Plain, Step::Discard, true),
        ]
    };
    let mut x = left;
    for (name, label, kind, then, enabled) in actions {
        let action = DialogAction::new(label, kind).enabled(enabled).dark(carbon);
        let rect = Rect::from_min_size(pos2(x, y), vec2(action.width(&ctx), DIALOG_ACTION_HEIGHT));
        let clicked = action
            .show(&ui, exo_ui::id(&ctx, ("rewrite-action", name)), rect)
            .clicked();
        if enabled {
            if clicked && !settling {
                step = Some(then);
            }
            rewrite.buttons.push((name, rect));
        }
        x = rect.right() + ACTION_GAP;
    }
    y += DIALOG_ACTION_HEIGHT;

    if !note {
        // The follow-ups, which are off while a request is in progress.
        y += PART_GAP;
        for ((name, label, ask), (&(row, offset), &label_width)) in
            follow_ups.into_iter().zip(under.follow.iter().zip(&widths))
        {
            let at = pos2(
                left + offset,
                y + row as f32 * (LINE.line_height + FOLLOW_ROW_GAP),
            );
            let hit = Rect::from_min_size(at, vec2(label_width, LINE.line_height));
            let ink = if running {
                palette.ink(0.25, 0.25)
            } else {
                let response = ui
                    .interact(
                        hit,
                        exo_ui::id(&ctx, ("rewrite-follow-up", name)),
                        Sense::click(),
                    )
                    .on_hover_cursor(CursorIcon::PointingHand);
                if response.clicked() {
                    step = Some(Step::Ask(ask));
                    followed = true;
                }
                rewrite.buttons.push((name, hit));
                if response.hovered() {
                    palette.text_base_default
                } else {
                    palette.ink(0.6, 0.6)
                }
            };
            LINE.paint_line(&painter, at, label, ink, None);
        }
        y += under.follow_height();

        // The box, over a rule that takes the active color while the box has the keyboard. Enter
        // sends what is typed, and so does ⌘Enter, which is a command of the panel's
        // (`rewrite::register`). What is typed stays in the box until its request has started.
        // Nothing gives the box the keyboard but a click in it.
        y += PART_GAP;
        let line = Rect::from_min_size(pos2(left, y), vec2(width, LINE.line_height));
        if rewrite.instruction.is_empty() {
            LINE.paint_line(
                &painter,
                line.min,
                TELL,
                palette.text_base_subdued,
                Some(width),
            );
        }
        let response = exo_ui::text_field(
            &mut ui,
            instruction_id(&ctx),
            &mut rewrite.instruction,
            line,
            &LINE,
            palette.text_base_default,
            palette.text_selection_default,
        );
        if rewrite.instruction.chars().count() > MAX_INSTRUCTION {
            rewrite.instruction = rewrite.instruction.chars().take(MAX_INSTRUCTION).collect();
        }
        typing = response.has_focus();
        painter.rect_filled(
            Rect::from_min_size(pos2(line.left(), line.bottom()), vec2(width, 1.0)),
            0.0,
            if typing {
                palette.border_base_active
            } else {
                palette.border_base_default
            },
        );
        if !running
            && response.lost_focus()
            && ui.input(|input| input.key_pressed(egui::Key::Enter))
        {
            step = Some(Step::Ask(Ask::Typed));
            followed = false;
        }
        rewrite.buttons.push(("instruction", line));
        y += LINE.line_height + 1.0;

        // Last, what answered, so it's plain where the text went.
        if let Some(name) = &under.name {
            LINE.paint_line(
                &painter,
                pos2(left, y + NAME_ABOVE),
                name,
                palette.text_base_subdued,
                Some(width),
            );
        }
    }

    Outcome {
        step,
        typing,
        followed,
    }
}

impl crate::Mail {
    /// Draws the Improve writing panel in `pane` (the right pane's inside) and carries out what
    /// was clicked in it. A press in the panel counts as one in the draft, so the draft keeps
    /// the keyboard and stays open.
    pub(crate) fn show_rewrite_panel(&mut self, ui: &mut Ui, pane: Rect, rem: f32, now: f64) {
        let Some(mut rewrite) = self.rewrite.take() else {
            return;
        };
        if ui.input(|input| input.pointer.any_pressed()) && ui.rect_contains_pointer(pane) {
            self.compose.pressed_inside = true;
        }
        let default = self
            .ai
            .as_ref()
            .filter(|ai| ai.is_on())
            .and_then(|ai| ai.default());
        let outcome = show(ui, pane, rem, now, &mut rewrite, default);
        self.rewrite = Some(rewrite);
        self.compose.rewrite_typing = outcome.typing;
        // What was typed in the box this frame changes what ⌘Enter does.
        self.rewrite_tell_keys();
        if let Some(step) = outcome.step {
            self.rewrite_run(step, now);
            // Enter in the box moves nothing under the pointer, so `Discard` takes a click at once.
            if outcome.followed {
                let at = self.ctx.input(|input| input.time);
                if let Some(rewrite) = self.rewrite.as_mut() {
                    rewrite.followed(at);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn under(follow: Vec<(usize, f32)>) -> Under {
        Under {
            writing: false,
            message: Vec::new(),
            link: false,
            note: false,
            follow,
            name: None,
        }
    }

    #[test]
    fn follow_ups_that_fit_share_a_line() {
        assert_eq!(
            flow(&[90.0, 50.0, 60.0], 16.0, 300.0),
            vec![(0, 0.0), (0, 106.0), (0, 172.0)]
        );
    }

    #[test]
    fn a_follow_up_that_does_not_fit_starts_the_next_line() {
        assert_eq!(
            flow(&[90.0, 50.0, 60.0], 16.0, 160.0),
            vec![(0, 0.0), (0, 106.0), (1, 0.0)]
        );
        // One wider than the line still gets a line.
        assert_eq!(flow(&[90.0, 50.0], 16.0, 40.0), vec![(0, 0.0), (1, 0.0)]);
    }

    #[test]
    fn the_room_under_the_rewrite_grows_with_what_is_shown_there() {
        let plain = under(vec![(0, 0.0), (0, 106.0), (0, 172.0)]);
        let base = plain.height();
        assert_eq!(
            base,
            PART_GAP
                + DIALOG_ACTION_HEIGHT
                + PART_GAP
                + LINE.line_height
                + PART_GAP
                + LINE.line_height
                + 1.0
        );
        let wrapped = under(vec![(0, 0.0), (0, 106.0), (1, 0.0)]);
        assert_eq!(wrapped.height(), base + LINE.line_height + FOLLOW_ROW_GAP);
        let failed = Under {
            message: vec!["one".to_owned(), "two".to_owned()],
            link: true,
            name: Some("Codex".to_owned()),
            ..under(vec![(0, 0.0)])
        };
        assert_eq!(
            failed.height(),
            base + PART_GAP + 3.0 * LINE.line_height + NAME_ABOVE + LINE.line_height
        );
        let note = Under {
            note: true,
            message: vec!["one".to_owned()],
            ..under(Vec::new())
        };
        assert_eq!(
            note.height(),
            PART_GAP + DIALOG_ACTION_HEIGHT + PART_GAP + LINE.line_height
        );
    }
}
