//! The card of something the agent did or proposed ([`ActCard`]).
//!
//! It is drawn as a thread's card is: the same fill, border, corners, sides and text styles
//! (`cards`). From the top it has a title, its lines of detail, a preview in a box of its own,
//! a line that says where the act stands, and a row of buttons. Any of them but the title may
//! be missing. Unlike a thread's card it takes no click itself: only its buttons do, and the
//! text of its preview can be selected.
//!
//! A card that asks for a yes ([`ActCard::asks`]) shows everything it has, uncut: the user
//! decides on exactly what it shows, so a recipient, a guest or a thread that didn't fit a
//! line must not be one they never saw. Its title and each of its lines are wrapped over as
//! many rows as they need, and its preview is whole. On any other card the title and each
//! line are cut to one row, and the preview to [`PREVIEW_LINES`] lines.
//!
//! A line that wraps hangs: its first row starts at the card's left as every line does, and
//! each row it goes on to starts [`HANG`] further right. A line's words may be a mail's, a
//! subject or a name, and one long enough to wrap could otherwise end in a row that reads as a
//! line of its own, `To:` someone the user never agreed to. Indented, no row of it can pass for
//! one of Email's lines, all of which start at the left.
//!
//! The line that says where the act stands is a sentence or two, and is wrapped on every card,
//! so that it is read to its end.
//!
//! [`place`] says where each part is and how tall the card is, which the transcript needs
//! before it draws anything. Text that wraps is laid out by `view`, which keeps every layout
//! of the transcript, and `place` is told how tall it came out: the title and the lines
//! together ([`head`] is their height where each is one row), the preview, which is plain
//! text, never markdown and never links, and the line that says where the act stands.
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

/// How much further right than its first row each later row of a wrapped line starts, on a
/// card that asks for a yes.
pub(super) const HANG: f32 = 16.0;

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

    /// Where the line that says where the act stands starts, in a card drawn in `rect`.
    pub(super) fn status_at(&self, rect: Rect) -> Option<Pos2> {
        let top = self.status?;
        Some(pos2(rect.left() + PADDING, rect.top() + top))
    }
}

/// How wide a preview's text is in a card `width` wide.
pub(super) fn text_width(width: f32) -> f32 {
    (width - 2.0 * (PADDING + INSET)).max(1.0)
}

/// How wide the title, the lines and the line that says where the act stands are in a card
/// `width` wide.
pub(super) fn line_width(width: f32) -> f32 {
    (width - 2.0 * PADDING).max(1.0)
}

/// Where the title starts, in a card drawn in `rect`. The lines follow under it.
pub(super) fn head_at(rect: Rect) -> Pos2 {
    pos2(rect.left() + PADDING, rect.top() + TOP)
}

/// How tall the title and the lines of `card` are together where each is cut to one row,
/// which is on every card that doesn't ask for a yes.
pub(super) fn head(card: &ActCard) -> f32 {
    NAME.line_height + card.lines.len() as f32 * LINE.line_height
}

/// Where the parts of `card` are. `head` is how tall its title and its lines are together:
/// [`head`] where each is one row, and what they came to, laid out [`line_width`] wide, on a
/// card that asks. `body` is how tall its preview's text is, laid out [`text_width`] wide,
/// when it has one, and `status` how tall the line that says where the act stands is, wrapped
/// [`line_width`] wide, when it has one. `buttons` is whether its buttons are drawn: a card
/// whose buttons are held back has no row for them.
pub(super) fn place(
    card: &ActCard,
    head: f32,
    body: Option<f32>,
    status: Option<f32>,
    buttons: bool,
) -> Parts {
    let mut y = TOP + head;
    let body = body.map(|text| {
        y += PART_GAP;
        let placed = (y, text + 2.0 * INSET);
        y += placed.1;
        placed
    });
    let status = status.map(|tall| {
        y += STATUS_GAP;
        let top = y;
        y += tall;
        top
    });
    let buttons = (buttons && !card.buttons.is_empty()).then(|| {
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

/// Paints `card` in `rect` but for its text that wraps and its buttons: its fill and border
/// and the box behind its preview. And, with `head`, its title and its lines, each cut to one
/// row. Without, they are the caller's to paint, wrapped: that is a card that asks, which cuts
/// nothing. The preview's text and the line that says where the act stands are always the
/// caller's.
pub(super) fn paint(ui: &Ui, rect: Rect, card: &ActCard, parts: &Parts, head: bool) {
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
    if head {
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
    }
    if let Some((top, height)) = parts.body {
        let inset = Rect::from_min_size(
            pos2(left, rect.top() + top),
            vec2((rect.width() - 2.0 * PADDING).max(1.0), height),
        );
        painter.rect_filled(exo_ui::pixel_snap(inset), RADIUS, palette.fill_base_accent);
    }
}

/// Draws the buttons of `card` in a card drawn in `rect`, left to right, when `parts` has a
/// row for them. Returns what each one does, where it is and whether it was clicked.
///
/// A button is known to the pointer by its act and what it does, never by where its card is
/// among the chat's cards: a card that appears above it while a click is on its way must not
/// make the click another card's. An act has one card, and a card at most one button for a
/// press, so the two are one button.
pub(super) fn buttons(
    ui: &Ui,
    rect: Rect,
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
            let id = exo_ui::id(
                ui.ctx(),
                ("agent-act", card.id.0.as_str(), button.press.name()),
            );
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
        let with_button = place(&card, head(&card), None, None, true);
        assert_eq!(
            with_button.height,
            TOP + NAME.line_height + PART_GAP + view::BUTTON_HEIGHT + TOP
        );
        assert_eq!(with_button.text_at(Rect::ZERO), None);
        assert_eq!(with_button.status_at(Rect::ZERO), None);

        // Undone: the button goes and a line says so.
        let mut undone = starred();
        undone.buttons.clear();
        undone.status = Some("Undone".to_owned());
        let one_row = Some(LINE.line_height);
        let placed = place(&undone, head(&undone), None, one_row, true);
        assert_eq!(
            placed.height,
            TOP + NAME.line_height + STATUS_GAP + LINE.line_height + TOP
        );
        let rect = Rect::from_min_size(pos2(40.0, 100.0), vec2(600.0, placed.height));
        assert_eq!(
            placed.status_at(rect),
            Some(pos2(
                40.0 + PADDING,
                100.0 + TOP + NAME.line_height + STATUS_GAP
            ))
        );

        // A proposal to send: two lines, a preview three lines tall, and its buttons.
        let mut reply = starred();
        reply.lines = vec![
            "To: lena@ortizproperty.com".to_owned(),
            "Re: lease renewal".to_owned(),
        ];
        reply.body = Some("Friday works.".to_owned());
        let text = 3.0 * PREVIEW.line_height;
        assert_eq!(head(&reply), NAME.line_height + 2.0 * LINE.line_height);
        let placed = place(&reply, head(&reply), Some(text), None, true);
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
        assert_eq!(line_width(600.0), 600.0 - 2.0 * PADDING);
        assert_eq!(line_width(10.0), 1.0, "never less than nothing");
        assert_eq!(head_at(rect), pos2(40.0 + PADDING, 100.0 + TOP));
    }

    #[test]
    fn a_card_that_asks_is_as_tall_as_its_wrapped_lines() {
        // A proposal to send to many: its recipients took nine rows where its two lines
        // would have been two, and the card is taller by the difference.
        let mut reply = starred();
        reply.lines = vec![
            "To: lena@ortizproperty.com".to_owned(),
            "Re: lease renewal".to_owned(),
        ];
        reply.buttons = vec![ActButton {
            press: Press::Approve,
            label: "Send".to_owned(),
            tone: Tone::Primary,
        }];
        assert!(reply.asks());
        let wrapped = NAME.line_height + 9.0 * LINE.line_height;
        let tall = place(&reply, wrapped, None, None, true);
        let cut = place(&reply, head(&reply), None, None, true);
        assert_eq!(tall.height - cut.height, 7.0 * LINE.line_height);
        assert_eq!(
            tall.height,
            TOP + wrapped + PART_GAP + view::BUTTON_HEIGHT + TOP
        );
    }

    #[test]
    fn a_card_whose_buttons_are_held_back_has_no_row_for_them() {
        let mut waiting = starred();
        waiting.status = Some("Waiting for the answer to finish".to_owned());
        let one_row = Some(LINE.line_height);
        let held = place(&waiting, head(&waiting), None, one_row, false);
        assert_eq!(
            held.height,
            TOP + NAME.line_height + STATUS_GAP + LINE.line_height + TOP
        );
        let shown = place(&waiting, head(&waiting), None, one_row, true);
        assert_eq!(shown.height - held.height, PART_GAP + view::BUTTON_HEIGHT);
    }

    #[test]
    fn a_card_is_as_tall_as_its_wrapped_status() {
        // A sentence that took three rows where the card is narrow: the card is two rows
        // taller, and its button is under the last of them.
        let mut unsure = starred();
        unsure.status =
            Some("May not have been sent. Check the calendar, and ask again if it wasn't.".into());
        let one = place(&unsure, head(&unsure), None, Some(LINE.line_height), true);
        let three = place(
            &unsure,
            head(&unsure),
            None,
            Some(3.0 * LINE.line_height),
            true,
        );
        assert_eq!(three.height - one.height, 2.0 * LINE.line_height);
        assert_eq!(
            three.height,
            TOP + NAME.line_height
                + STATUS_GAP
                + 3.0 * LINE.line_height
                + PART_GAP
                + view::BUTTON_HEIGHT
                + TOP
        );
        // A card with nothing to say of where it stands has no room for it.
        let none = place(&starred(), head(&unsure), None, None, true);
        assert_eq!(one.height - none.height, STATUS_GAP + LINE.line_height);
    }

    #[test]
    fn a_button_is_named_by_its_card_s_place_and_what_it_does() {
        assert_eq!(name(0, Press::Undo), "act-0-undo");
        assert_eq!(name(3, Press::Undo), "act-3-undo");
    }
}
