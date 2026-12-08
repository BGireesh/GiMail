//! The card of something the agent did or proposed ([`ActCard`]).
//!
//! It is drawn as a thread's card is: the same fill, border, corners, sides and text styles
//! (`cards`). From the top it has a title, its lines of detail, each cut to one line, a
//! preview in a box of its own, a line that says where the act stands, and a row of buttons.
//! Any of them but the title may be missing. Unlike a thread's card it takes no click itself:
//! only its buttons do, and the text of its preview can be selected.
//!
//! [`place`] says where each part is and how tall the card is, which the transcript needs
//! before it draws anything. The preview's text is laid out by `view`, which keeps every
//! layout of the transcript: it is plain text, never markdown and never links, at most
//! [`PREVIEW_LINES`] lines of it, unless the card asks for a yes ([`ActCard::asks`]): what a
//! proposal would send or change is shown whole.
//!
//! A button is drawn by its [`Tone`]: plain as the view's other small buttons, primary filled
//! with the accent the app's forms use, and a destructive one in the palette's critical
//! colour.

use egui::{Color32, CursorIcon, Id, Pos2, Rect, Sense, Stroke, StrokeKind, Ui, pos2, vec2};
use exo_ui::{Family, Font, TextStyle};

use super::{
    acts::{ActButton, ActCard, Press, Tone},
    cards::{LINE, NAME, PADDING, RADIUS, TOP},
    view,
};

/// The most lines of a preview that are drawn on a card that doesn't ask for a yes. One with
/// more ends in `…`.
pub(super) const PREVIEW_LINES: usize = 12;
/// A preview's text.
pub(super) const PREVIEW: TextStyle = TextStyle::new(Font::new(Family::Sans, 400), 13.0, 19.0);

/// The gap above the preview's box and above the row of buttons.
const PART_GAP: f32 = 8.0;
/// The gap above the line that says where the act stands.
const STATUS_GAP: f32 = 4.0;
/// Between the preview's box and its text, on every side.
const INSET: f32 = 8.0;
/// The gap between two buttons.
const BUTTON_GAP: f32 = 8.0;
/// A primary button's text, which is on the accent in either theme.
const ON_ACCENT: Color32 = Color32::from_rgb(0x14, 0x14, 0x13);

/// Where a card's parts are, each a distance under the card's top.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Parts {
    /// The top of the preview's box and how tall the box is, when the card has a preview.
    body: Option<(f32, f32)>,
    /// The top of the line that says where the act stands, when the card has one.
    status: Option<f32>,
    /// The top of the row of buttons, when the card has any.
    buttons: Option<f32>,
    /// How tall the card is.
    pub height: f32,
}

impl Parts {
    /// Where the preview's text starts, in a card drawn in `rect`.
    pub(super) fn text_at(&self, rect: Rect) -> Option<Pos2> {
        let (top, _) = self.body?;
        Some(pos2(
            rect.left() + PADDING + INSET,
            rect.top() + top + INSET,
        ))
    }
}

/// How wide a preview's text is in a card `width` wide.
pub(super) fn text_width(width: f32) -> f32 {
    (width - 2.0 * (PADDING + INSET)).max(1.0)
}

/// Where the parts of `card` are. `body` is how tall its preview's text is, laid out
/// [`text_width`] wide, when it has one.
pub(super) fn place(card: &ActCard, body: Option<f32>) -> Parts {
    let mut y = TOP + NAME.line_height + card.lines.len() as f32 * LINE.line_height;
    let body = body.map(|text| {
        y += PART_GAP;
        let placed = (y, text + 2.0 * INSET);
        y += placed.1;
        placed
    });
    let status = card.status.as_ref().map(|_| {
        y += STATUS_GAP;
        let top = y;
        y += LINE.line_height;
        top
    });
    let buttons = (!card.buttons.is_empty()).then(|| {
        y += PART_GAP;
        let top = y;
        y += view::BUTTON_HEIGHT;
        top
    });
    Parts {
        body,
        status,
        buttons,
        height: y + TOP,
    }
}

/// A button's name among the view's buttons, for tests: `act-0-undo` for `Undo` on the first
/// act card from the top of the chat.
pub(super) fn name(n: usize, press: Press) -> String {
    format!("act-{n}-{}", press.name())
}

/// Paints `card` in `rect` but for its preview's text and its buttons: its fill and border,
/// its title, its lines, the box behind its preview and the line that says where it stands.
pub(super) fn paint(ui: &Ui, rect: Rect, card: &ActCard, parts: &Parts) {
    let palette = exo_ui::palette(ui.ctx());
    let painter = ui.painter();
    let snapped = exo_ui::pixel_snap(rect);
    painter.rect_filled(snapped, RADIUS, palette.background_elevated_default);
    painter.rect_stroke(
        snapped,
        RADIUS,
        Stroke::new(1.0, palette.border_base_subdued),
        StrokeKind::Inside,
    );
    let left = rect.left() + PADDING;
    let room = Some((rect.width() - 2.0 * PADDING).max(1.0));
    let mut y = rect.top() + TOP;
    NAME.paint_line(
        painter,
        pos2(left, y),
        &card.title,
        palette.text_base_default,
        room,
    );
    y += NAME.line_height;
    for line in &card.lines {
        LINE.paint_line(
            painter,
            pos2(left, y),
            line,
            palette.text_base_subdued,
            room,
        );
        y += LINE.line_height;
    }
    if let Some((top, height)) = parts.body {
        let inset = Rect::from_min_size(
            pos2(left, rect.top() + top),
            vec2((rect.width() - 2.0 * PADDING).max(1.0), height),
        );
        painter.rect_filled(exo_ui::pixel_snap(inset), RADIUS, palette.fill_base_accent);
    }
    if let (Some(top), Some(status)) = (parts.status, &card.status) {
        LINE.paint_line(
            painter,
            pos2(left, rect.top() + top),
            status,
            palette.text_base_subdued,
            room,
        );
    }
}

/// Draws the buttons of `card`, the `n`th act card from the top of the chat, in a card drawn
/// in `rect`, left to right. Returns what each one does, where it is and whether it was
/// clicked. A card has at most one button for a press, so the card's number and the press
/// are one button to the pointer.
pub(super) fn buttons(
    ui: &Ui,
    rect: Rect,
    n: usize,
    card: &ActCard,
    parts: &Parts,
) -> Vec<(Press, Rect, bool)> {
    let Some(top) = parts.buttons else {
        return Vec::new();
    };
    let mut x = rect.left() + PADDING;
    card.buttons
        .iter()
        .map(|button| {
            let id = exo_ui::id(ui.ctx(), ("agent-act", n, button.press.name()));
            let (drawn, clicked) = toned(ui, id, pos2(x, rect.top() + top), button);
            x = drawn.right() + BUTTON_GAP;
            (button.press, drawn, clicked)
        })
        .collect()
}

/// One button at `at`, drawn by its tone. Returns where it is and whether it was clicked.
fn toned(ui: &Ui, id: Id, at: Pos2, button: &ActButton) -> (Rect, bool) {
    let primary = match button.tone {
        Tone::Plain => return view::button(ui, id, at, &button.label, false),
        Tone::Primary => true,
        Tone::Danger => false,
    };
    let ctx = ui.ctx();
    let palette = exo_ui::palette(ctx);
    let size = vec2(
        view::button_width(ctx, &button.label, false),
        view::BUTTON_HEIGHT,
    );
    let rect = Rect::from_min_size(at, size);
    let response = ui
        .interact(rect, id, Sense::click())
        .on_hover_cursor(CursorIcon::PointingHand);
    let painter = ui.painter();
    let snapped = exo_ui::pixel_snap(rect);
    let ink = if primary {
        let accent = palette.background_brand_default;
        let fill = if response.hovered() {
            accent.gamma_multiply(0.85)
        } else {
            accent
        };
        painter.rect_filled(snapped, RADIUS, fill);
        ON_ACCENT
    } else {
        if response.hovered() {
            let wash = palette.text_critical_default.gamma_multiply(0.15);
            painter.rect_filled(snapped, RADIUS, wash);
        }
        painter.rect_stroke(
            snapped,
            RADIUS,
            Stroke::new(1.0, palette.border_critical_default),
            StrokeKind::Inside,
        );
        palette.text_critical_default
    };
    view::BUTTON.paint_line(
        painter,
        pos2(
            rect.left() + view::BUTTON_PADDING,
            rect.top() + view::BUTTON_TEXT_TOP,
        ),
        &button.label,
        ink,
        None,
    );
    (rect, response.clicked())
}

#[cfg(test)]
mod tests {
    use exo_store::ActId;

    use super::*;

    /// A card that says threads were starred, with `Undo`.
    fn starred() -> ActCard {
        ActCard {
            id: ActId("00000000000000a1".to_owned()),
            title: "Starred 2 threads".to_owned(),
            lines: Vec::new(),
            body: None,
            status: None,
            buttons: vec![ActButton {
                press: Press::Undo,
                label: "Undo".to_owned(),
                tone: Tone::Plain,
            }],
        }
    }

    #[test]
    fn a_card_is_as_tall_as_its_parts() {
        let card = starred();
        let with_button = place(&card, None);
        assert_eq!(
            with_button.height,
            TOP + NAME.line_height + PART_GAP + view::BUTTON_HEIGHT + TOP
        );
        assert_eq!(with_button.text_at(Rect::ZERO), None);

        // Undone: the button goes and a line says so.
        let mut undone = starred();
        undone.buttons.clear();
        undone.status = Some("Undone".to_owned());
        assert_eq!(
            place(&undone, None).height,
            TOP + NAME.line_height + STATUS_GAP + LINE.line_height + TOP
        );

        // A proposal to send: two lines, a preview three lines tall, and its buttons.
        let mut reply = starred();
        reply.lines = vec![
            "To: lena@ortizproperty.com".to_owned(),
            "Re: lease renewal".to_owned(),
        ];
        reply.body = Some("Friday works.".to_owned());
        let text = 3.0 * PREVIEW.line_height;
        let placed = place(&reply, Some(text));
        let above = TOP + NAME.line_height + 2.0 * LINE.line_height + PART_GAP;
        assert_eq!(
            placed.height,
            above + text + 2.0 * INSET + PART_GAP + view::BUTTON_HEIGHT + TOP
        );
        let rect = Rect::from_min_size(pos2(40.0, 100.0), vec2(600.0, placed.height));
        assert_eq!(
            placed.text_at(rect),
            Some(pos2(40.0 + PADDING + INSET, 100.0 + above + INSET))
        );
        assert_eq!(text_width(600.0), 600.0 - 2.0 * (PADDING + INSET));
        assert_eq!(text_width(10.0), 1.0, "never less than nothing");
    }

    #[test]
    fn a_button_is_named_by_its_card_s_place_and_what_it_does() {
        assert_eq!(name(0, Press::Undo), "act-0-undo");
        assert_eq!(name(3, Press::Undo), "act-3-undo");
    }
}
