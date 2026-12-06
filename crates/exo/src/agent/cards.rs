//! The cards under an answer: a thread's, an event's, and `Open all`.
//!
//! A card is Exo's own drawing of something the account's store has
//! ([`ThreadCard`], [`EventCard`]): nothing on it is the model's words. A thread's card says who
//! really sent the mail, the address beside the name they chose, and says so when the mail is in
//! Spam or Trash. A click on a card opens what it names, in Mail or in the calendar.
//!
//! `Open all` searches Mail for the cards' messages by their `Message-ID`s ([`search`]).

use egui::{CursorIcon, Id, Rect, Sense, Stroke, StrokeKind, Ui, pos2, vec2};
use exo_ui::{Family, Font, TextStyle};
use jiff::Zoned;

use super::chat::{EventCard, ThreadCard};

/// A thread card's height: three 16px lines between 10px edges.
pub(super) const THREAD_HEIGHT: f32 = 68.0;
/// An event card's height: two 16px lines between 10px edges.
pub(super) const EVENT_HEIGHT: f32 = 52.0;
/// Between a card's edge and its text, on each side.
const PADDING: f32 = 12.0;
/// Between a card's top and its first line.
const TOP: f32 = 10.0;
/// A card's corners.
const RADIUS: f32 = 8.0;
/// Between two things on a card's first line.
const GAP: f32 = 6.0;
/// The most messages `Open all` searches for. A search for more is longer than a query may be.
const MAX_SEARCHED: usize = 25;

/// Who a card is from, and an event's title: 12px/16px bold, as an unread row's sender is.
const NAME: TextStyle = TextStyle::new(Font::new(Family::Sans, 700), 12.0, 16.0);
/// The rest of a card: 12px/16px, as a row of the mail list is.
const LINE: TextStyle = TextStyle::new(Font::new(Family::Sans, 400), 12.0, 16.0);
/// `Spam` or `Trash` on a card: 11px/16px.
const FLAG: TextStyle = TextStyle::new(Font::new(Family::Sans, 600), 11.0, 16.0);

/// A card's box over `rect`, which takes clicks as `id`. Returns whether it was clicked.
fn frame(ui: &Ui, id: Id, rect: Rect) -> bool {
    let palette = exo_ui::palette(ui.ctx());
    let response = ui
        .interact(rect, id, Sense::click())
        .on_hover_cursor(CursorIcon::PointingHand);
    let snapped = exo_ui::pixel_snap(rect);
    let fill = if response.hovered() {
        palette.fill_hover_default
    } else {
        palette.background_elevated_default
    };
    ui.painter().rect_filled(snapped, RADIUS, fill);
    ui.painter().rect_stroke(
        snapped,
        RADIUS,
        Stroke::new(1.0, palette.border_base_subdued),
        StrokeKind::Inside,
    );
    response.clicked()
}

/// A thread's card over `rect`: who sent it with their address, `Spam` or `Trash` if it is
/// there, and its date; its subject; and the start of the mail. Returns whether it was clicked.
pub(super) fn thread(ui: &Ui, id: Id, rect: Rect, card: &ThreadCard, now: &Zoned) -> bool {
    let ctx = ui.ctx().clone();
    let palette = exo_ui::palette(&ctx);
    let clicked = frame(ui, id, rect);
    let painter = ui.painter().with_clip_rect(rect.intersect(ui.clip_rect()));
    let (left, right) = (rect.left() + PADDING, rect.right() - PADDING);
    let top = rect.top() + TOP;

    let date = crate::format::dates::row(card.date, now);
    let date_width = LINE.width(&ctx, &date);
    LINE.paint_line(
        &painter,
        pos2(right - date_width, top),
        &date,
        palette.text_base_subdued,
        None,
    );
    // The flag keeps its room, and the name and the address share what is left.
    let flag_width = card
        .flag
        .map_or(0.0, |flag| FLAG.width(&ctx, flag) + 3.0 * GAP);
    let room = (right - date_width - 2.0 * GAP - flag_width - left).max(0.0);
    let mut x = left;
    x += NAME.paint_line(
        &painter,
        pos2(x, top),
        &card.sender,
        palette.text_base_default,
        Some(room),
    );
    // A sender with no name is shown by their address, once.
    if card.sender_address != card.sender && !card.sender_address.is_empty() {
        x += GAP;
        let address = format!("<{}>", card.sender_address);
        x += LINE.paint_line(
            &painter,
            pos2(x, top),
            &address,
            palette.text_base_subdued,
            Some((left + room - x).max(0.0)),
        );
    }
    if let Some(flag) = card.flag {
        let width = FLAG.width(&ctx, flag);
        let badge = Rect::from_min_size(pos2(x + GAP, top), vec2(width + 2.0 * GAP, 16.0));
        painter.rect_stroke(
            exo_ui::pixel_snap(badge),
            4.0,
            Stroke::new(1.0, palette.text_critical_default),
            StrokeKind::Inside,
        );
        FLAG.paint_line(
            &painter,
            pos2(badge.left() + GAP, top),
            flag,
            palette.text_critical_default,
            None,
        );
    }
    LINE.paint_line(
        &painter,
        pos2(left, top + 16.0),
        &card.subject,
        palette.text_base_default,
        Some(right - left),
    );
    LINE.paint_line(
        &painter,
        pos2(left, top + 32.0),
        &card.snippet,
        palette.text_base_subdued,
        Some(right - left),
    );
    clicked
}

/// An event's card over `rect`: its title, and when it is with how many are invited. Returns
/// whether it was clicked.
pub(super) fn event(ui: &Ui, id: Id, rect: Rect, card: &EventCard) -> bool {
    let palette = exo_ui::palette(ui.ctx());
    let clicked = frame(ui, id, rect);
    let painter = ui.painter().with_clip_rect(rect.intersect(ui.clip_rect()));
    let (left, right) = (rect.left() + PADDING, rect.right() - PADDING);
    let top = rect.top() + TOP;
    NAME.paint_line(
        &painter,
        pos2(left, top),
        &card.title,
        palette.text_base_default,
        Some(right - left),
    );
    let when = match card.guests {
        0 => card.when.clone(),
        1 => format!("{} · 1 guest", card.when),
        guests => format!("{} · {guests} guests", card.when),
    };
    LINE.paint_line(
        &painter,
        pos2(left, top + 16.0),
        &when,
        palette.text_base_subdued,
        Some(right - left),
    );
    clicked
}

/// The search that finds the messages with the `Message-ID`s `ids`, and how many of them it
/// looks for: each as `rfc822msgid:…`, joined by `OR`. An id is the sender's own words, so one
/// that could end its term or start another (a space, a quote, a bracket) is left out, and so
/// is an empty one. At most [`MAX_SEARCHED`] are searched for. `None` when none can be.
pub(super) fn search(ids: &[String]) -> Option<(String, usize)> {
    let terms: Vec<String> = ids
        .iter()
        .map(|id| {
            let id = id.trim();
            let id = id.strip_prefix('<').unwrap_or(id);
            id.strip_suffix('>').unwrap_or(id)
        })
        .filter(|id| !id.is_empty() && id.chars().all(is_plain))
        .take(MAX_SEARCHED)
        .map(|id| format!("rfc822msgid:{id}"))
        .collect();
    if terms.is_empty() {
        return None;
    }
    let count = terms.len();
    Some((terms.join(" OR "), count))
}

/// Whether `c` may stand in a `Message-ID` that is searched for: seen, ASCII, and nothing a
/// search reads as more than a letter of a word.
fn is_plain(c: char) -> bool {
    c.is_ascii_graphic() && !matches!(c, '"' | '\'' | '(' | ')' | '{' | '}' | '<' | '>')
}

/// What `Open all` says for `total` cards of which the search finds `searched`.
pub(super) fn open_all(total: usize, searched: usize) -> String {
    if searched == total {
        format!("Open all {total} as a search")
    } else {
        format!("Open the first {searched} as a search")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_all_searches_for_each_message_id() {
        let ids = [
            "renewal-1214@figma.com".to_owned(),
            "<CAF3k9-lease@mail.ortizproperty.com>".to_owned(),
        ];
        assert_eq!(
            search(&ids),
            Some((
                "rfc822msgid:renewal-1214@figma.com OR rfc822msgid:CAF3k9-lease@mail.ortizproperty.com"
                    .to_owned(),
                2
            ))
        );
        assert_eq!(open_all(2, 2), "Open all 2 as a search");
    }

    #[test]
    fn a_message_id_that_could_change_the_search_is_left_out() {
        // A sender writes their own `Message-ID`. None of these may add a term to the search.
        let ids = [
            "renewal-1214@figma.com".to_owned(),
            "x@figma.com OR in:trash".to_owned(),
            "x@figma.com\" OR \"in:spam".to_owned(),
            "x@figma.com) OR (label:private".to_owned(),
            "{x@figma.com from:lena@ortizproperty.com}".to_owned(),
            "x@figma.com\tOR\tis:starred".to_owned(),
            "ren\u{e9}wal@figma.com".to_owned(),
            "<>".to_owned(),
            String::new(),
        ];
        assert_eq!(
            search(&ids),
            Some(("rfc822msgid:renewal-1214@figma.com".to_owned(), 1))
        );
        assert_eq!(open_all(9, 1), "Open the first 1 as a search");
        assert_eq!(search(&ids[1..]), None);
    }

    #[test]
    fn open_all_searches_for_at_most_twenty_five() {
        let ids: Vec<String> = (0..60)
            .map(|at| format!("renewal-{at}@figma.com"))
            .collect();
        let (query, searched) = search(&ids).expect("a search");
        assert_eq!(searched, 25);
        assert_eq!(query.matches("rfc822msgid:").count(), 25);
        assert!(
            query.ends_with("rfc822msgid:renewal-24@figma.com"),
            "{query}"
        );
        assert_eq!(open_all(60, 25), "Open the first 25 as a search");
    }
}
