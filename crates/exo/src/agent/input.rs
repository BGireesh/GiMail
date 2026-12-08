//! The input box, with the context chip above it and the notice under it.
//!
//! The box grows with what is typed, from one line to [`MAX_ROWS`], and scrolls past that.
//! Enter sends and Shift+Enter is a new line. Up in an empty box brings the chat's last
//! question back. While a run goes, the button beside the box is `Stop` and Enter sends
//! nothing. What is typed is cut to the length a question may have
//! ([`MAX_QUESTION`](super::chat::MAX_QUESTION)), and a line under the box counts the characters
//! once that length is near ([`length_line`]).
//!
//! While nothing can be sent in the chat, the send button is drawn as it is with an empty box
//! and Enter sends nothing. A line under the box says why when the transcript doesn't: that the
//! chat is still being read, or that the last question couldn't be saved.
//!
//! The chip says what the next question goes with (`This thread: …`), and its `×` drops it.
//! The notice says where the mail the agent reads is sent, until a question has been sent, and
//! its `Settings` opens the AI settings.

use egui::{
    Color32, CursorIcon, Event, ImeEvent, Key, Rect, Sense, Stroke, StrokeKind, Ui, UiBuilder,
    Vec2, pos2, vec2,
};
use exo_ui::{Family, Font, TextStyle};

use super::chat::MAX_QUESTION;

/// What is typed: 14px/20px.
const TYPED: TextStyle = TextStyle::new(Font::new(Family::Sans, 400), 14.0, 20.0);
/// The chip and the notice: 12px/16px.
const SMALL: TextStyle = TextStyle::new(Font::new(Family::Sans, 400), 12.0, 16.0);
/// The most lines the box shows before it scrolls.
const MAX_ROWS: usize = 6;
/// Above the chip, or the box when there is no chip.
const TOP: f32 = 8.0;
/// Under the notice, or the box when there is no notice.
const BOTTOM: f32 = 16.0;
/// The chip's height.
const CHIP: f32 = 24.0;
/// Between the chip and the box, and between the box and the notice.
const GAP: f32 = 6.0;
/// Between the box's edge and what is typed, left and right.
const PADDING_X: f32 = 12.0;
/// Between the box's edge and what is typed, above and under.
const PADDING_Y: f32 = 8.0;
/// The send button's side.
const SEND: f32 = 28.0;
/// Between what is typed and the send button, and between the button and the box's edge.
const SEND_GAP: f32 = 4.0;
/// The chip's `×`: its box's side.
const CLOSE: f32 = 16.0;
/// What the empty box says while the agent can only look.
const HINT: &str = "Ask about your mail and calendar…";
/// What the empty box says while the agent may act.
const HINT_ACT: &str = "Ask about your mail or hand over a job…";
/// The notice's link.
const SETTINGS: &str = "Settings";
/// How many characters short of the most a question may have the count of them starts to show.
const NEAR: usize = 200;

/// What the input box keeps between frames.
#[derive(Default)]
pub(super) struct State {
    /// Whether an input method is composing text in the box, where Enter is its own.
    composing: bool,
    /// How tall the box was drawn last frame (for tests).
    pub(super) height: f32,
    /// What the line under the box said last frame, if there was one (for tests).
    pub(super) said: Option<String>,
    /// Whether the send button was drawn last frame as one a click sends with (for tests).
    pub(super) lit: bool,
    /// What the box said it is for last frame, which it shows while it is empty (for tests).
    pub(super) hint: &'static str,
}

/// What the input area is this frame.
pub(super) struct Input<'a> {
    /// Whether the box has the keyboard.
    pub typing: bool,
    /// Whether the chat that shows has a run of this page's under way, which `Stop` stops.
    pub running: bool,
    /// Whether nothing can be sent in the chat that shows, whatever is typed: it is still
    /// being read, or another tab's run is answering in it.
    pub cannot_send: bool,
    /// What the line under the box says, when what is typed isn't near its limit.
    pub says: Option<&'a str>,
    /// What the next question goes with, as the chip says it.
    pub chip: Option<&'a str>,
    /// Where the mail the agent reads is sent, while that is still to be said.
    pub notice: Option<&'a str>,
    /// The chat's last question, which Up brings back.
    pub last_question: Option<&'a str>,
    /// Whether the agent may act on this device, which the empty box's words follow.
    pub may_act: bool,
}

/// What the user did in the input area this frame.
#[derive(Default)]
pub(super) struct Did {
    /// Enter, or a click on the send button.
    pub send: bool,
    /// A click on `Stop`.
    pub stop: bool,
    /// A click on the chip's `×`.
    pub drop_chip: bool,
    /// A click on the notice's `Settings`.
    pub settings: bool,
    /// A click in the box, which takes the keyboard.
    pub focus: bool,
}

/// `count` as it is written, with a comma before each three digits: `3,812`.
fn grouped(count: usize) -> String {
    let digits = count.to_string();
    let mut written = String::with_capacity(digits.len() + digits.len() / 3);
    for (at, digit) in digits.chars().enumerate() {
        if at > 0 && (digits.len() - at).is_multiple_of(3) {
            written.push(',');
        }
        written.push(digit);
    }
    written
}

/// What the line under the box says of how long `typed` is: nothing until it is within
/// [`NEAR`] of the most a question may have, then how many characters of the most it is, and
/// at the most that the rest won't be sent. What is typed is cut at the most, so it is never
/// longer.
pub(super) fn length_line(typed: &str) -> Option<String> {
    let count = typed.chars().count();
    let most = grouped(MAX_QUESTION);
    if count >= MAX_QUESTION {
        Some(format!("{most} characters at most; the rest won't be sent"))
    } else if count + NEAR >= MAX_QUESTION {
        Some(format!("{} of {most} characters", grouped(count)))
    } else {
        None
    }
}

/// Puts the box's caret after the last character of `typed`, for text that was put in the box
/// from outside it: what the box remembers of its caret is from before that.
pub(super) fn caret_to_end(ctx: &egui::Context, typed: &str) {
    let id = exo_ui::id(ctx, "agent-input");
    let mut edit = egui::text_edit::TextEditState::load(ctx, id).unwrap_or_default();
    let end = egui::text::CCursor::new(egui::text::CharIndex(typed.chars().count()));
    edit.cursor
        .set_char_range(Some(egui::text::CCursorRange::one(end)));
    edit.store(ctx, id);
}

/// How many lines `typed` takes in a box whose text is `width` wide.
fn rows(ctx: &egui::Context, typed: &str, width: f32) -> usize {
    if typed.is_empty() {
        return 1;
    }
    exo_ui::layout(ctx, job(typed, Color32::PLACEHOLDER, width))
        .rows
        .len()
        .max(1)
}

/// `typed` as the box lays it out, `width` wide.
fn job(typed: &str, color: Color32, width: f32) -> egui::text::LayoutJob {
    let mut job = egui::text::LayoutJob::default();
    job.append(typed, 0.0, TYPED.without_ligatures().format(color));
    job.wrap.max_width = width;
    job
}

/// How wide what is typed may be in an input area `width` wide.
fn text_width(width: f32) -> f32 {
    (width - 2.0 * PADDING_X - SEND - SEND_GAP).max(1.0)
}

impl Input<'_> {
    /// What the line under the box says with `typed` in the box, if anything: why nothing can
    /// be sent, before how long what is typed is.
    fn line(&self, typed: &str) -> Option<String> {
        match self.says {
            Some(says) if self.cannot_send => Some(says.to_owned()),
            says => length_line(typed).or_else(|| says.map(str::to_owned)),
        }
    }

    /// How tall the input area is, `width` wide, with `typed` in its box.
    pub(super) fn height(&self, ctx: &egui::Context, typed: &str, width: f32) -> f32 {
        let shown = rows(ctx, typed, text_width(width)).min(MAX_ROWS);
        let mut height = TOP + 2.0 * PADDING_Y + shown as f32 * TYPED.line_height + BOTTOM;
        if self.chip.is_some() {
            height += CHIP + GAP;
        }
        if self.line(typed).is_some() {
            height += GAP + SMALL.line_height;
        }
        if self.notice.is_some() {
            height += GAP + SMALL.line_height;
        }
        height
    }

    /// Draws the input area over `area`, which is as tall as [`Input::height`] says, with
    /// `typed` in its box. Each thing that takes a click is added to `buttons` by its name.
    pub(super) fn show(
        &self,
        ui: &mut Ui,
        state: &mut State,
        area: Rect,
        typed: &mut String,
        buttons: &mut Vec<(String, Rect)>,
    ) -> Did {
        let ctx = ui.ctx().clone();
        let palette = exo_ui::palette(&ctx);
        let mut did = Did::default();
        let mut top = area.top() + TOP;
        // As the area's height was worked out, before anything is typed this frame.
        let line = self.line(typed);

        if let Some(chip) = self.chip {
            let room = (area.width() - CLOSE - 3.0 * PADDING_X).max(0.0);
            let width = SMALL.width(&ctx, chip).min(room);
            let pill = Rect::from_min_size(
                pos2(area.left(), top),
                vec2(width + CLOSE + 2.5 * PADDING_X, CHIP),
            );
            ui.painter()
                .rect_filled(exo_ui::pixel_snap(pill), 6.0, palette.fill_base_accent);
            SMALL.paint_line(
                ui.painter(),
                pos2(pill.left() + PADDING_X, pill.top() + 4.0),
                chip,
                palette.text_base_subdued,
                Some(room),
            );
            let close = Rect::from_center_size(
                pos2(
                    pill.right() - PADDING_X / 2.0 - CLOSE / 2.0,
                    pill.center().y,
                ),
                Vec2::splat(CLOSE),
            );
            let response = ui
                .interact(close, exo_ui::id(&ctx, "agent-chip-x"), Sense::click())
                .on_hover_cursor(CursorIcon::PointingHand);
            let ink = if response.hovered() {
                palette.text_base_default
            } else {
                palette.text_base_subdued
            };
            // The `×`: two strokes across a 7px square.
            let arm = 3.5;
            let (center, stroke) = (close.center(), Stroke::new(1.25, ink));
            ui.painter().line_segment(
                [center - Vec2::splat(arm), center + Vec2::splat(arm)],
                stroke,
            );
            ui.painter()
                .line_segment([center + vec2(-arm, arm), center + vec2(arm, -arm)], stroke);
            did.drop_chip = response.clicked();
            buttons.push(("chip-x".to_owned(), close));
            top += CHIP + GAP;
        }

        // The box.
        let wrap = text_width(area.width());
        let shown = rows(&ctx, typed, wrap).min(MAX_ROWS);
        let text_height = shown as f32 * TYPED.line_height;
        let boxed = Rect::from_min_size(
            pos2(area.left(), top),
            vec2(area.width(), text_height + 2.0 * PADDING_Y),
        );
        state.height = boxed.height();
        let id = exo_ui::id(&ctx, "agent-input");
        let focused = ctx.memory(|memory| memory.has_focus(id));
        if self.typing && !focused {
            ctx.memory_mut(|memory| memory.request_focus(id));
            ctx.request_repaint();
        } else if !self.typing && focused {
            ctx.memory_mut(|memory| memory.surrender_focus(id));
        }
        let ring = if self.typing {
            palette.border_base_active
        } else {
            palette.border_base_default
        };
        let snapped = exo_ui::pixel_snap(boxed);
        ui.painter()
            .rect_filled(snapped, 10.0, palette.background_elevated_default);
        ui.painter()
            .rect_stroke(snapped, 10.0, Stroke::new(1.0, ring), StrokeKind::Inside);
        // A click on the box's padding is a click in the box.
        did.focus = ui
            .interact(boxed, exo_ui::id(&ctx, "agent-input-box"), Sense::click())
            .on_hover_cursor(CursorIcon::Text)
            .clicked();
        buttons.push(("input".to_owned(), boxed));

        // The box's own keys, taken before the editor sees them: Enter sends, unless an input
        // method is composing, where Enter is its own; Up in an empty box recalls.
        let mut enter = false;
        if self.typing && focused {
            let mut committed = false;
            ui.input(|input| {
                for event in &input.events {
                    match event {
                        Event::Ime(ImeEvent::Preedit { text, .. }) => {
                            state.composing = !text.is_empty();
                        }
                        Event::Ime(ImeEvent::Commit(_)) => {
                            state.composing = false;
                            committed = true;
                        }
                        _ => {}
                    }
                }
            });
            if !state.composing && !committed {
                ui.input_mut(|input| {
                    input.events.retain(|event| {
                        let sends = matches!(
                            event,
                            Event::Key {
                                key: Key::Enter,
                                pressed: true,
                                modifiers,
                                ..
                            } if !modifiers.shift && !modifiers.alt && !modifiers.ctrl && !modifiers.command
                        );
                        enter |= sends;
                        !sends
                    });
                });
                if typed.is_empty()
                    && ui.input(|input| input.key_pressed(Key::ArrowUp))
                    && let Some(last) = self.last_question
                {
                    last.clone_into(typed);
                }
            }
        } else {
            state.composing = false;
        }

        let text_rect = Rect::from_min_size(
            pos2(boxed.left() + PADDING_X, boxed.top() + PADDING_Y),
            vec2(wrap, text_height),
        );
        let color = palette.text_base_default;
        let mut layouter = |ui: &Ui, text: &dyn egui::TextBuffer, width: f32| {
            exo_ui::layout(ui.ctx(), job(text.as_str(), color, width))
        };
        let mut child = ui.new_child(
            UiBuilder::new()
                .max_rect(text_rect)
                .id_salt("agent-input-editor"),
        );
        child.set_clip_rect(text_rect.intersect(ui.clip_rect()));
        let response = egui::ScrollArea::vertical()
            .id_salt("agent-input-scroll")
            .max_height(text_height)
            .auto_shrink([false, false])
            .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
            .show(&mut child, |ui| {
                ui.add(
                    egui::TextEdit::multiline(typed)
                        .id(id)
                        .frame(egui::Frame::NONE)
                        .margin(egui::Margin::ZERO)
                        .desired_width(wrap)
                        .desired_rows(1)
                        .layouter(&mut layouter),
                )
            })
            .inner;
        did.focus |= response.clicked();
        if typed.chars().count() > MAX_QUESTION {
            *typed = typed.chars().take(MAX_QUESTION).collect();
        }
        let hint = if self.may_act { HINT_ACT } else { HINT };
        state.hint = hint;
        if typed.is_empty() {
            TYPED.paint_line(
                ui.painter(),
                text_rect.min,
                hint,
                palette.text_base_subdued,
                Some(wrap),
            );
        }

        // Send, or Stop while a run goes.
        let send = Rect::from_min_size(
            pos2(
                boxed.right() - SEND_GAP - SEND,
                boxed.bottom() - (2.0 * PADDING_Y + TYPED.line_height - SEND) / 2.0 - SEND,
            ),
            Vec2::splat(SEND),
        );
        let can_send = !typed.trim().is_empty() && !self.cannot_send;
        let lit = self.running || can_send;
        state.lit = lit && !self.running;
        let response = ui.interact(send, exo_ui::id(&ctx, "agent-send"), Sense::click());
        let response = if lit {
            response.on_hover_cursor(CursorIcon::PointingHand)
        } else {
            response
        };
        let fill = if lit {
            palette.text_base_default
        } else {
            palette.fill_base_accent
        };
        let ink = if lit {
            palette.background_base_default
        } else {
            palette.text_base_subdued
        };
        ui.painter()
            .rect_filled(exo_ui::pixel_snap(send), 8.0, fill);
        let center = send.center();
        if self.running {
            ui.painter()
                .rect_filled(Rect::from_center_size(center, Vec2::splat(10.0)), 2.0, ink);
            did.stop = response.clicked();
            buttons.push(("stop".to_owned(), send));
        } else {
            // An arrow that points up.
            let stroke = Stroke::new(1.5, ink);
            let (tip, tail) = (center - vec2(0.0, 6.0), center + vec2(0.0, 6.0));
            ui.painter().line_segment([tip, tail], stroke);
            ui.painter()
                .line_segment([tip, tip + vec2(-5.0, 5.0)], stroke);
            ui.painter()
                .line_segment([tip, tip + vec2(5.0, 5.0)], stroke);
            did.send =
                (response.clicked() && can_send) || (enter && !self.running && !self.cannot_send);
            buttons.push(("send".to_owned(), send));
        }

        let mut under = boxed.bottom();
        if let Some(line) = &line {
            SMALL.paint_line(
                ui.painter(),
                pos2(area.left(), under + GAP),
                line,
                palette.text_base_subdued,
                Some(area.width()),
            );
            under += GAP + SMALL.line_height;
        }
        state.said = line;

        if let Some(notice) = self.notice {
            let at = pos2(area.left(), under + GAP);
            let link_width = SMALL.width(&ctx, SETTINGS);
            let room = (area.width() - link_width - GAP).max(0.0);
            let said = SMALL.paint_line(
                ui.painter(),
                at,
                notice,
                palette.text_base_subdued,
                Some(room),
            );
            let link = Rect::from_min_size(
                pos2(at.x + said + GAP, at.y),
                vec2(link_width, SMALL.line_height),
            );
            SMALL.paint_line(
                ui.painter(),
                link.min,
                SETTINGS,
                palette.link_text_primary,
                None,
            );
            did.settings = ui
                .interact(
                    link,
                    exo_ui::id(&ctx, "agent-notice-settings"),
                    Sense::click(),
                )
                .on_hover_cursor(CursorIcon::PointingHand)
                .clicked();
            buttons.push(("notice-settings".to_owned(), link));
        }
        did
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_count_shows_near_the_limit_and_says_what_is_cut_at_it() {
        let question = "are there renewal emails I haven't responded to? ";
        assert_eq!(length_line(""), None);
        assert_eq!(length_line(question), None);
        let typed = |count: usize| -> String { question.chars().cycle().take(count).collect() };
        assert_eq!(length_line(&typed(3_799)), None);
        assert_eq!(
            length_line(&typed(3_800)).as_deref(),
            Some("3,800 of 4,000 characters")
        );
        assert_eq!(
            length_line(&typed(3_999)).as_deref(),
            Some("3,999 of 4,000 characters")
        );
        let over = "4,000 characters at most; the rest won't be sent";
        assert_eq!(length_line(&typed(4_000)).as_deref(), Some(over));
        assert_eq!(length_line(&typed(5_200)).as_deref(), Some(over));
        // Characters are counted, not bytes.
        let accented: String = "é".repeat(3_812);
        assert_eq!(
            length_line(&accented).as_deref(),
            Some("3,812 of 4,000 characters")
        );
    }

    #[test]
    fn a_count_is_written_with_commas() {
        assert_eq!(grouped(0), "0");
        assert_eq!(grouped(999), "999");
        assert_eq!(grouped(4_000), "4,000");
        assert_eq!(grouped(1_234_567), "1,234,567");
    }

    #[test]
    fn why_nothing_can_be_sent_is_said_before_the_count() {
        let input = |cannot_send, says| Input {
            typing: true,
            running: false,
            cannot_send,
            says,
            chip: None,
            notice: None,
            last_question: None,
            may_act: false,
        };
        let long = "renewal ".repeat(490);
        assert_eq!(
            input(true, Some("Loading this chat…"))
                .line(&long)
                .as_deref(),
            Some("Loading this chat…")
        );
        // What couldn't be saved is said until what is typed nears its limit.
        let unsaved = "That couldn't be saved. Try again.";
        assert_eq!(
            input(false, Some(unsaved)).line("and Lena's?").as_deref(),
            Some(unsaved)
        );
        assert_eq!(
            input(false, Some(unsaved)).line(&long).as_deref(),
            Some("3,920 of 4,000 characters")
        );
        assert_eq!(input(true, None).line("and Lena's?"), None);
        assert_eq!(input(false, None).line(""), None);
    }
}
