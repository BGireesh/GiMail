//! The cards under an answer: a thread's, an event's, and `Open all`.
//!
//! A card is Exo's own drawing of something the account's store has
//! ([`ThreadCard`], [`EventCard`]): nothing on it is the model's words. A thread's card says who
//! really sent the mail, the address beside the name they chose, and says so when the mail is in
//! Spam or Trash. The address is laid out first and the name gets the room that is left
//! ([`sender_line`]), so no name, however long, moves the address off the card. An event's
//! card says who made the event when that isn't the user, and what the user hasn't answered
//! ([`event_line`]). A click on a card opens what it names, in Mail or in the calendar.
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
pub(super) const PADDING: f32 = 12.0;
/// Between a card's top and its first line.
pub(super) const TOP: f32 = 10.0;
/// A card's corners.
pub(super) const RADIUS: f32 = 8.0;
/// Between two things on a card's first line.
const GAP: f32 = 6.0;
/// The most messages `Open all` searches for. A search for more is longer than a query may be.
const MAX_SEARCHED: usize = 25;

/// Who a card is from, and an event's title: 12px/16px bold, as an unread row's sender is.
pub(super) const NAME: TextStyle = TextStyle::new(Font::new(Family::Sans, 700), 12.0, 16.0);
/// The rest of a card: 12px/16px, as a row of the mail list is.
pub(super) const LINE: TextStyle = TextStyle::new(Font::new(Family::Sans, 400), 12.0, 16.0);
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

/// What a thread card's first line says of who sent the mail, and in how much room.
#[derive(Clone, PartialEq)]
pub(super) struct SenderLine {
    /// The room the sender's name is painted in. A name wider than it ends in `…`.
    pub name_room: f32,
    /// The sender's address as it is painted after the name, in its `<` and `>`: whole, or
    /// with a `…` in its middle when it is wider than half the line. `None` when the card has
    /// no address to say beside the name.
    pub address: Option<String>,
}

/// Shows the name's room and how long the address is, and not the address.
impl std::fmt::Debug for SenderLine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let address = self.address.as_ref().map(|address| address.chars().count());
        f.debug_struct("SenderLine")
            .field("name_room", &self.name_room)
            .field("address", &address)
            .finish()
    }
}

/// How the sender's name and address share `room`, the width of a thread card's first line
/// that is theirs. `address` is the address as it is written there (`<billing@figma.com>`),
/// `name_width` how wide the whole name is, and `measure` how wide a text is as the address is
/// painted.
///
/// The address comes first: the name is whatever the sender chose to be called, and the address
/// is who they are. It is painted whole when it fits in half the room, or in what a short name
/// leaves of it, and otherwise with a `…` in its middle, which keeps its start and its domain.
/// The name gets the rest.
pub(super) fn sender_line(
    address: Option<&str>,
    room: f32,
    name_width: f32,
    measure: impl Fn(&str) -> f32,
) -> SenderLine {
    let Some(address) = address else {
        return SenderLine {
            name_room: room,
            address: None,
        };
    };
    let address_room = (room / 2.0).max(room - name_width - GAP).max(0.0);
    let address = elide_middle(address, address_room, &measure);
    SenderLine {
        name_room: (room - measure(&address) - GAP).max(0.0),
        address: Some(address),
    }
}

/// `text` as it fits in `room`: whole, or its start and its end with a `…` between them, as
/// many characters of both as fit. `measure` says how wide a text is.
fn elide_middle(text: &str, room: f32, measure: &impl Fn(&str) -> f32) -> String {
    if measure(text) <= room {
        return text.to_owned();
    }
    let characters: Vec<char> = text.chars().collect();
    // `kept` characters of the text, half from each end, around the `…`.
    let shown = |kept: usize| -> String {
        let (start, end) = (kept.div_ceil(2), kept / 2);
        characters
            .iter()
            .take(start)
            .chain(std::iter::once(&'…'))
            .chain(characters.iter().skip(characters.len().saturating_sub(end)))
            .collect()
    };
    // The most characters that fit, between none and all but one.
    let (mut fits, mut most) = (0, characters.len().saturating_sub(1));
    while fits < most {
        let tried = (fits + most).div_ceil(2);
        if measure(&shown(tried)) <= room {
            fits = tried;
        } else {
            most = tried - 1;
        }
    }
    shown(fits)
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
    // A sender with no name is shown by their address, once.
    let named = card.sender_address != card.sender && !card.sender_address.is_empty();
    let address = named.then(|| format!("<{}>", card.sender_address));
    let line = sender_line(
        address.as_deref(),
        room,
        NAME.width(&ctx, &card.sender),
        |text| LINE.width(&ctx, text),
    );
    // An address that stands for the name keeps its domain, as one beside a name does. It is
    // fitted here, so it isn't fitted again where it is painted.
    let (sender, name_room) = if card.sender == card.sender_address {
        let fitted = elide_middle(&card.sender, room, &|text: &str| NAME.width(&ctx, text));
        (std::borrow::Cow::Owned(fitted), None)
    } else {
        (
            std::borrow::Cow::Borrowed(card.sender.as_str()),
            Some(line.name_room),
        )
    };
    let mut x = left;
    x += NAME.paint_line(
        &painter,
        pos2(x, top),
        &sender,
        palette.text_base_default,
        name_room,
    );
    if let Some(address) = &line.address {
        x += GAP;
        // It was fitted to its room already. Fitted again here, a hair too wide, it would
        // lose its end, which is its domain.
        x += LINE.paint_line(
            &painter,
            pos2(x, top),
            address,
            palette.text_base_subdued,
            None,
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

/// An event card's second line in `room`: when the event is, how many are invited, what the
/// user answered if they haven't accepted, and whose event it is when it isn't the user's own,
/// as `From billing@figma-payments.net`. Anyone can put an event on a calendar by inviting its
/// owner, so a card says when someone else did. The address is last and takes the room that is
/// left, with a `…` in its middle when it is wider. `measure` says how wide a text is.
pub(super) fn event_line(card: &EventCard, room: f32, measure: impl Fn(&str) -> f32) -> String {
    let mut line = match card.guests {
        0 => card.when.clone(),
        1 => format!("{} · 1 guest", card.when),
        guests => format!("{} · {guests} guests", card.when),
    };
    if let Some(rsvp) = card.rsvp {
        line.push_str(" · ");
        line.push_str(rsvp);
    }
    if let Some(organizer) = &card.organizer {
        line.push_str(" · From ");
        let left = (room - measure(&line)).max(0.0);
        line.push_str(&elide_middle(organizer, left, &measure));
    }
    line
}

/// An event's card over `rect`: its title, and what [`event_line`] says of it. Returns whether
/// it was clicked.
pub(super) fn event(ui: &Ui, id: Id, rect: Rect, card: &EventCard) -> bool {
    let ctx = ui.ctx().clone();
    let palette = exo_ui::palette(&ctx);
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
    let when = event_line(card, right - left, |text| LINE.width(&ctx, text));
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

    /// How wide `text` is at seven pixels a character.
    fn width(text: &str) -> f32 {
        text.chars().count() as f32 * 7.0
    }

    #[test]
    fn a_long_name_leaves_the_whole_address_on_the_card() {
        // A name written to fill the line and push who really sent the mail off the card.
        let name = "Google Account Security Team ".repeat(7);
        assert!(name.chars().count() > 200, "{}", name.chars().count());
        let address = "<security@accounts-google.security-check.net>";
        let room = 700.0;
        let line = sender_line(Some(address), room, width(&name), width);
        assert_eq!(line.address.as_deref(), Some(address));
        assert_eq!(line.name_room, room - width(address) - GAP);
        assert!(line.name_room + GAP + width(address) <= room);
        // Painted in its room, the name ends in `…` and the address follows it whole.
        assert!(width(&name) > line.name_room);

        // A name that leaves room leaves it to the address, past half the line.
        let long = format!("<billing@{}.figma-payments.net>", "invoices".repeat(7));
        assert!(width(&long) > room / 2.0 && width(&long) < room - width("Figma") - GAP);
        let line = sender_line(Some(&long), room, width("Figma"), width);
        assert_eq!(line.address.as_deref(), Some(long.as_str()));
        assert!(line.name_room >= width("Figma"));

        // An address wider than half the line, beside a long name, keeps its start and its
        // domain, and half the line.
        let line = sender_line(Some(&long), room, width(&name), width);
        let painted = line.address.expect("an address");
        assert_eq!(
            painted,
            "<billing@invoicesinvoices…ices.figma-payments.net>"
        );
        assert!(width(&painted) <= room / 2.0, "{}", width(&painted));
        assert!(
            width(&format!("{painted}i")) > room / 2.0,
            "as much as fits"
        );
        assert_eq!(line.name_room, room - width(&painted) - GAP);

        // With no address beside it the name has the line, and no room is no trouble.
        let line = sender_line(None, room, width(&name), width);
        assert_eq!((line.name_room, line.address), (room, None));
        let line = sender_line(Some(address), 0.0, width(&name), width);
        assert_eq!((line.name_room, line.address.as_deref()), (0.0, Some("…")));
    }

    #[test]
    fn a_text_too_wide_keeps_its_start_and_its_end() {
        let address = "lena@ortizproperty.com";
        assert_eq!(elide_middle(address, width(address), &width), address);
        assert_eq!(elide_middle(address, 1_000.0, &width), address);
        assert_eq!(elide_middle(address, 77.0, &width), "lena@…y.com");
        assert_eq!(elide_middle(address, 70.0, &width), "lena@….com");
        assert_eq!(elide_middle(address, 14.0, &width), "l…");
        assert_eq!(elide_middle(address, 7.0, &width), "…");
        assert_eq!(elide_middle(address, 0.0, &width), "…");
        assert_eq!(elide_middle("", 0.0, &width), "");
        // Characters of more than one byte are cut between, never inside.
        let hebrew = "\u{5dc}\u{5d9}\u{5e0}\u{5d4}@\u{5d0}\u{5d5}\u{5e8}\u{5d8}\u{5d9}\u{5d6}.com";
        assert_eq!(
            elide_middle(hebrew, 49.0, &width),
            "\u{5dc}\u{5d9}\u{5e0}…com"
        );
    }

    /// The walkthrough's card as the store gives it for the user's own event.
    fn walkthrough() -> EventCard {
        EventCard {
            key: "maya@brightmoor.co_4k2j9".to_owned(),
            day: jiff::civil::date(2026, 12, 8),
            title: "Lease walkthrough with Lena".to_owned(),
            when: "Tue, Dec 8, 10:00 AM – 11:00 AM".to_owned(),
            guests: 2,
            organizer: None,
            rsvp: None,
        }
    }

    #[test]
    fn an_event_card_says_whose_event_it_is_and_what_is_unanswered() {
        let room = 700.0;
        let own = walkthrough();
        assert_eq!(
            event_line(&own, room, width),
            "Tue, Dec 8, 10:00 AM – 11:00 AM · 2 guests"
        );
        assert_eq!(
            event_line(
                &EventCard {
                    guests: 0,
                    ..own.clone()
                },
                room,
                width
            ),
            "Tue, Dec 8, 10:00 AM – 11:00 AM"
        );
        // An invite nobody asked for, from an address made to look like the user's bank.
        let payroll = EventCard {
            title: "Payroll verification".to_owned(),
            guests: 1,
            organizer: Some("hr@brightmoor-payroll.net".to_owned()),
            rsvp: Some("Not answered"),
            ..own.clone()
        };
        assert_eq!(
            event_line(&payroll, room, width),
            "Tue, Dec 8, 10:00 AM – 11:00 AM · 1 guest · Not answered · From hr@brightmoor-payroll.net"
        );
        // One the user accepted says only whose it is, and one of their own that they declined
        // only that.
        assert_eq!(
            event_line(
                &EventCard {
                    rsvp: None,
                    ..payroll.clone()
                },
                room,
                width
            ),
            "Tue, Dec 8, 10:00 AM – 11:00 AM · 1 guest · From hr@brightmoor-payroll.net"
        );
        assert_eq!(
            event_line(
                &EventCard {
                    rsvp: Some("Declined"),
                    ..own
                },
                room,
                width
            ),
            "Tue, Dec 8, 10:00 AM – 11:00 AM · 2 guests · Declined"
        );
        // An address too long for the line keeps its domain, and what the user answered stays.
        let long = EventCard {
            organizer: Some(format!(
                "{}@brightmoor-payroll.net",
                "verification".repeat(8)
            )),
            ..payroll
        };
        let line = event_line(&long, room, width);
        assert!(
            line.starts_with(
                "Tue, Dec 8, 10:00 AM – 11:00 AM · 1 guest · Not answered · From verif"
            ),
            "{line}"
        );
        assert!(line.ends_with("payroll.net"), "{line}");
        assert!(line.contains('…'), "{line}");
        assert!(
            width(&line) <= room && width(&line) > room - 7.0,
            "{}",
            width(&line)
        );
    }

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
