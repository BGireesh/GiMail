//! The tools that propose changes to the calendar, and the cards of what they proposed.
//!
//! One of the three domain modules the toolbox reads (`tools/mod.rs` says how they plug in;
//! `act_mail.rs` is the worked example). It has `propose_rsvp`, `propose_event`,
//! `propose_event_change` and `propose_event_delete`. None of them touches the calendar: each
//! checks what it was asked against the stored event and the calendar's own rules
//! (`calendar::proposed`), and records an act as [`ActState::Proposed`]. The change is made
//! when the user presses the card's button, in `agent/press/calendar.rs`, which may be after a
//! relaunch.
//!
//! So a proposal's payload holds everything its card shows and everything the press needs:
//!
//! - For a proposal about an event, where to find it again (its key and its day, [`At`]) and
//!   what it was like when it was proposed ([`Seen`]: its title, times, guests, place,
//!   description, organizer, calendar, series and meeting link). The press reads the event's
//!   day again from the calendar's server ([`Day::refreshed`]), finds the event again
//!   ([`Day::again`]) and refuses when any of those has changed, so the user never says yes
//!   to one thing and gets another. What the card says will happen (who is told, whose
//!   calendar it leaves) is worked out again too, and must still be what the card says.
//! - What to do: the answer, the new event, the fields to change, or nothing more for a
//!   deletion.
//!
//! A proposal for a whole series also holds how the series repeats ([`At::rule`]). A day's
//! event of a series carries no rule of its own, so the rule is read from the calendar's
//! server when the proposal is made and again at the press: a series that repeats otherwise
//! by then is not the one the user said yes to. One whose rule can't be compared is not
//! proposed for as a whole.
//!
//! A card's words are Email's own or read from the payload. An event's title and place come
//! from whoever made the event, which may be a stranger who sent an invitation, so they are
//! shown as text on one line and never read as anything else, and every line that holds any
//! starts with Email's own label for it (`Title: …`, `Guest: …`): no line of a card is
//! somebody else's words alone, which could read as a line of Email's. A card that asks shows
//! every value whole and every guest on a line of their own: the user decides on what it
//! shows. The line a later turn is given ([`told`]) has none of an event's words at all, only
//! its key, its day and where the proposal stands.
//!
//! Nothing here is logged, and the types that hold a payload show only lengths when debugged.

use exo_ai::agent::ToolSpec;
use exo_store::{
    AccountCalendar, Act, ActId, ActState, CalendarProviderKind, EventPerson, OnlineMeetingKind,
    RsvpStatus, Store, StoredEvent,
};
use jiff::civil::{Date, DateTime};
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp, Zoned};
use serde_json::{Value, json};

use super::{
    Args, Class, Found, Outcome, STORE_FAILED, Toolbox, clean, one_line, parse_date, parse_time,
    rfc3339, schema, with_outcome,
};
use crate::agent::acts::{self, ActButton, ActCard, Domain, Kind, Press, Tone};
use crate::calendar::proposed::{self, Changes, MAX_GUESTS, NewEvent};
use crate::compose::recipients;

/// This module's tools and their classes, in the order they are listed.
pub(super) const CLASSES: &[(&str, Class)] = &[
    ("propose_rsvp", Class::NeedsYes),
    ("propose_event", Class::NeedsYes),
    ("propose_event_change", Class::NeedsYes),
    ("propose_event_delete", Class::NeedsYes),
];

/// How every proposal's answer to the model ends.
const UNDECIDED: &str = "Nothing has happened yet: the user decides on the card.";
/// What a tool says of a key the day doesn't have, as `read_event` does.
const NO_EVENT: &str = "No event with that key is stored on that day. List the day's events first.";
/// What a date too far off to read a day from is answered with.
const NO_SUCH_DAY: &str = "That date is too far off to read.";
/// Why an answer to an event the user isn't invited to is refused.
const NOT_INVITED: &str = "The user isn't invited to that event, or its calendar is read only, so there is nothing to answer.";
/// Why a deletion from a calendar the user can't write to is refused.
const READ_ONLY: &str = "The user can't delete that event: its calendar is read only.";
/// Why a meeting link is refused on a calendar that makes none.
const NO_MEETING_LINKS: &str =
    "The user's calendar can't make meeting links. Leave `meeting_link` out.";
/// Why a change with nothing to change is refused.
const NO_CHANGE: &str = "Give at least one thing to change: `title`, `start`, `end`, `location`, `description`, `add_guests` or `remove_guests`.";
/// Why an event that ends before it starts is refused.
const ENDS_FIRST: &str = "\"end\" must be after \"start\".";
/// Why an event more than a year off is refused.
const TOO_FAR: &str = "An event can start at most a year from now.";
/// Why an event that started more than a day ago is refused.
const PASSED: &str = "That time has passed. Give a time from today on.";
/// The longest description a new or changed event may be given, in characters.
const MAX_DESCRIPTION: usize = 4_000;
/// The longest title, in characters.
const MAX_TITLE: usize = 300;
/// The longest place, in characters.
const MAX_PLACE: usize = 500;
/// The longest address. No address a server takes is longer.
const LONGEST_ADDRESS: usize = 254;
/// No cap on a line's length: a card that asks shows what the user decides on whole.
const WHOLE: usize = usize::MAX;

/// What a card says of an event that isn't on its day any more.
pub(crate) const GONE: &str =
    "The event is no longer on that day: it was deleted or moved. Ask again.";
/// What a card says of an event that isn't as its card shows it any more, or with which the
/// change would no longer do what its card says.
pub(crate) const CHANGED: &str = "The event changed after this was proposed. Ask again.";
/// What a card says of an event whose calendar the user has hidden since. The proposal keeps
/// its buttons ([`unchecked`]), so it says what makes a press work.
pub(crate) const HIDDEN: &str =
    "That calendar is hidden. Show it in the calendar's sidebar, then press again.";
/// What a card says when Email's time zone is not the one the proposal was made in. The
/// proposal has failed: its day and its times are kept as read in the zone it was made in,
/// so no later press could be let through while the Mac is in another.
pub(crate) const ZONE_CHANGED: &str = "Your time zone changed since this was proposed. Ask again.";
/// What a card says when the event couldn't be read again from the calendar's server. The
/// proposal keeps its buttons ([`unchecked`]).
pub(crate) const UNCHECKED: &str = "The calendar couldn't be reached to check the event, so nothing was changed. Press again later.";
/// What a card says of a new event whose calendar can no longer take it.
pub(crate) const NO_HOME: &str =
    "The calendar this event was to go on can no longer take it. Ask again.";
/// The note of a proposal that was carried out: the change was handed to the calendar, whose
/// server may still refuse it, and Email says so in a notice when it does.
pub(crate) const SENT: &str = "Sent to the calendar. If it is refused, Email says so in a notice.";
/// The note of a proposal the user has just approved, while its event is read again from the
/// calendar's server ([`checking`]). It is Email's own and says nothing of how the press
/// ended.
pub(crate) const CHECKING: &str = "Checking the calendar…";
/// The note of a proposal whose event was checked and whose change is about to be made, on
/// the next frame of the page that was pressed ([`sending`]). It is Email's own and says
/// nothing of how the press ended either.
pub(crate) const SENDING: &str = "Sending to the calendar…";
/// What a card says of a proposal whose press came to be carried out too long after the yes
/// ([`late`]). Nothing was changed, and the proposal has failed.
pub(crate) const TOO_LATE: &str = "Not done: Email took too long to start. Ask again.";
/// How long after the user's yes the press may still make the change. It mirrors
/// `YES_STARTS` of `agent/press/draft.rs`, the 90 seconds within which a send may start: a
/// page that isn't drawn takes no step, so a press may come to be carried out long after it
/// was made, when the user has seen nothing happen and asked again.
pub(crate) const YES_STARTS: SignedDuration = SignedDuration::from_secs(90);
/// How long after the user's yes a proposal still reads as one whose press is under way
/// ([`under_way`]), on its card and in what a later turn is told. It mirrors `YES_HOLDS` of
/// `agent/press/draft.rs`, and is longer than [`YES_STARTS`], within which a press makes its
/// change or fails, by the time the note of how it ended takes to be written. A proposal
/// still noted as under way after that is one nothing will carry out any more: Email quit or
/// its window was closed in the middle of the press, or the tab that was pressed is gone.
pub(crate) const YES_SHOWS: SignedDuration = SignedDuration::from_secs(120);

/// What a tool says when how a series repeats can't be read from the calendar's server.
const SERIES_UNREAD: &str = "The calendar couldn't be reached to read how that series repeats, so a change to all of it can't be proposed now. Try again later, or leave `all` out for this one event.";
/// What a tool says of a series whose rule can't be compared at the press.
const SERIES_UNCOMPARED: &str = "That series repeats in a way that can't be checked here, so a change to all of it isn't available: the user can make it in the calendar. Leave `all` out for this one event.";

/// What a card says of a proposal that was approved and whose record says neither that its
/// change was sent nor that its press is under way ([`under_way`]). Nothing sends it again,
/// since a change sent twice would be made twice, so the card says what the user can do. A
/// press that is under way is never shown so: its change may still be made, and a user sent
/// to ask again would get it twice. One noted as under way for longer than [`YES_SHOWS`] is
/// under way no more, and is shown so.
const UNFINISHED: &str = "May not have been sent. Check the calendar, and ask again if it wasn't.";
/// What a card says of a proposal the user said no to, when its note says no more.
const DECLINED: &str = "Not done";
/// The line that says a change is to a whole series.
const WHOLE_SERIES: &str = "All events in the series";

/// This module's tools, as a run lists them. The toolbox drops the ones it doesn't offer.
pub(super) fn specs(_toolbox: &Toolbox) -> Vec<ToolSpec> {
    let key = json!({ "type": "string", "description": "The event's `key`, exactly as list_events gave it." });
    let day = json!({ "type": "string", "description": "The day the event starts on, as YYYY-MM-DD (the date in its `cite`)." });
    let all = json!({ "type": "boolean", "description": "True for every event of the series, for an event that repeats. Left out, only this one." });
    let addresses = |what: &str| {
        json!({
            "type": "array",
            "items": { "type": "string" },
            "description": format!("{what} Each is one bare email address, like priya@northwind-supply.com. At most 60."),
        })
    };
    let local = |what: &str| json!({ "type": "string", "description": format!("{what}, as a local date and time in the account's time zone: YYYY-MM-DDTHH:MM.") });
    vec![
        ToolSpec {
            name: "propose_rsvp",
            description: "Proposes answering an invitation yes, no or maybe. It changes nothing: the user is shown a card with the event and decides there, and only then is the answer sent to the organizer. Give the key and day list_events gave."
                .to_owned(),
            schema: schema(
                json!({
                    "event_key": key,
                    "day": day,
                    "response": { "type": "string", "enum": ["yes", "no", "maybe"], "description": "The answer to give." },
                    "all": all,
                }),
                &["event_key", "day", "response"],
            ),
        },
        ToolSpec {
            name: "propose_event",
            description: "Proposes a new event on the user's own calendar. It creates nothing: the user is shown a card with the event and decides there. Every guest is emailed an invitation once the user says yes, so name only guests the user asked for."
                .to_owned(),
            schema: schema(
                json!({
                    "title": { "type": "string", "description": "The event's title." },
                    "start": local("When it starts"),
                    "end": local("When it ends"),
                    "guests": addresses("The guests to invite."),
                    "location": { "type": "string", "description": "Where it is." },
                    "description": { "type": "string", "description": "What it is about, as plain text. At most 4,000 characters." },
                    "meeting_link": { "type": "boolean", "description": "True to make a video meeting link with it, where the calendar can." },
                }),
                &["title", "start", "end"],
            ),
        },
        ToolSpec {
            name: "propose_event_change",
            description: "Proposes changing an event the user organizes: its title, time, place, description or guests. It changes nothing: the user is shown a card with each change and decides there. Give only what should change. `start` alone moves the event and keeps its length. An event with guests tells them of the change."
                .to_owned(),
            schema: schema(
                json!({
                    "event_key": key,
                    "day": day,
                    "title": { "type": "string", "description": "Its new title." },
                    "start": local("When it newly starts"),
                    "end": local("When it newly ends"),
                    "location": { "type": "string", "description": "Where it newly is." },
                    "description": { "type": "string", "description": "What it is newly about, as plain text, in place of the old description. At most 4,000 characters." },
                    "add_guests": addresses("Guests to add."),
                    "remove_guests": addresses("Guests to take off."),
                    "all": all,
                }),
                &["event_key", "day"],
            ),
        },
        ToolSpec {
            name: "propose_event_delete",
            description: "Proposes deleting an event. It deletes nothing: the user is shown a card with the event and decides there. Deleting an event the user organizes cancels it for its guests, who are told. Deleting one they only attend takes it off their own calendar."
                .to_owned(),
            schema: schema(
                json!({
                    "event_key": key,
                    "day": day,
                    "all": all,
                }),
                &["event_key", "day"],
            ),
        },
    ]
}

/// Runs the tool named `name`, or is `None` when it isn't one of this module's.
pub(super) async fn run(toolbox: &Toolbox, name: &str, arguments: &Value) -> Option<Outcome> {
    Some(match name {
        "propose_rsvp" => propose_rsvp(toolbox, arguments).await,
        "propose_event" => propose_event(toolbox, arguments).await,
        "propose_event_change" => propose_event_change(toolbox, arguments).await,
        "propose_event_delete" => propose_event_delete(toolbox, arguments).await,
        _ => return None,
    })
}

/// The line of a call to `tool` among an answer's steps, or `None` when the tool isn't one of
/// this module's: `Proposed a new event`, and `Tried to propose a new event · failed` when the
/// call was refused. Nothing of the arguments is in it.
pub(super) fn line(
    tool: &str,
    _arguments: &Value,
    outcome: Option<(bool, &str)>,
) -> Option<String> {
    let what = match tool {
        "propose_rsvp" => "an answer to an invitation",
        "propose_event" => "a new event",
        "propose_event_change" => "a change to an event",
        "propose_event_delete" => "deleting an event",
        _ => return None,
    };
    let did = if matches!(outcome, Some((false, _))) {
        format!("Tried to propose {what}")
    } else {
        format!("Proposed {what}")
    };
    Some(with_outcome(did, outcome))
}

/// Whether `refusal`, a sentence a press was refused with, is of a check that couldn't be
/// made, and not of an event found to be gone or changed: the calendar's server couldn't be
/// reached, Email's store couldn't be read, the event's calendar is hidden, or the event is
/// still on its way to the calendar. Nothing was changed and nothing is known to be wrong
/// with the proposal, so it is put back for the user to press again
/// (`agent/press/calendar.rs`) with the sentence on its card. Each of them is of something
/// that passes or that the user can put right, after which a press can be carried out.
///
/// A zone that is another ([`ZONE_CHANGED`]) is not one of them. The check is not one that
/// couldn't be made: it was made, and it comes out the same at every press for as long as
/// the Mac stays in that zone, so a card put back would keep a button that refuses.
pub(crate) fn unchecked(refusal: &str) -> bool {
    [UNCHECKED, HIDDEN, STORE_FAILED, proposed::NOT_SAVED_YET].contains(&refusal)
}

/// Notes on the proposal `id`, which the user has just approved at `now`, that its event is
/// being checked ([`CHECKING`]), in place of whatever note it had: the yes itself writes no
/// note, so a proposal that was put back and is pressed again would otherwise keep the
/// sentence of the press before, and its card would read as one that was never carried out
/// while it is being. Only an approved act is noted, in one write. Whether it was.
///
/// # Errors
/// On database failures.
pub(crate) async fn checking(store: &Store, id: &ActId, now: Timestamp) -> exo_store::Result<bool> {
    store
        .move_act(
            id,
            &[ActState::Approved],
            ActState::Approved,
            Some(CHECKING),
            now,
        )
        .await
}

/// Whether a yes given at `yes` is too old at `now` for its change to be made
/// ([`YES_STARTS`]). The page that was pressed asks this on the frame that would make the
/// change, by its own clock.
pub(crate) fn late(yes: Timestamp, now: Timestamp) -> bool {
    now.duration_since(yes) >= YES_STARTS
}

/// Notes on the proposal `act`, whose event has been checked, that its change is about to be
/// made ([`SENDING`]), and says whether it did: only while the proposal is still this
/// press's. `act` is the proposal as the press was handed it, just approved.
///
/// The store is read again for that. The proposal must still be approved, with the note this
/// press wrote ([`checking`]) and the yes this press was made by: one that is gone, that
/// ended otherwise meanwhile, or that was put back and pressed again is another press's or
/// nobody's, and nothing is written on it. The note is written in one write that only an
/// approved act takes, and leaves the time of the yes as it was.
///
/// # Errors
/// On database failures.
pub(crate) async fn sending(store: &Store, act: &Act) -> exo_store::Result<bool> {
    let Some(yes) = act.decided else {
        return Ok(false);
    };
    let stands = store.act(&act.id).await?.is_some_and(|stored| {
        stored.state == ActState::Approved
            && stored.note.as_deref() == Some(CHECKING)
            && stored.decided == Some(yes)
    });
    if !stands {
        return Ok(false);
    }
    store
        .move_act(
            &act.id,
            &[ActState::Approved],
            ActState::Approved,
            Some(SENDING),
            yes,
        )
        .await
}

/// How the series `series` on `calendar` repeats now: its rule as the calendar's server gives
/// it, or `None` for a rule that can't be held as one here.
///
/// # Errors
/// When the server can't be reached or refuses.
async fn series_rule(
    store: &Store,
    calendar: &str,
    series: &str,
) -> exo_store::Result<Option<Value>> {
    let rule = store.series_recurrence(calendar, series).await?;
    Ok(rule.and_then(|rule| serde_json::to_value(rule).ok()))
}

/// A day's stored events with the account's list of calendars: what an event is found in by
/// its key, by a tool when it proposes and by the press when the user has said yes.
pub(crate) struct Day {
    /// The events stored for the day, of the calendars the user has shown.
    events: Vec<StoredEvent>,
    /// The account's calendars as last listed.
    calendars: Vec<AccountCalendar>,
}

impl Day {
    /// The events `store` has on `day` in `zone`, of the calendars `shown`. Nothing is
    /// fetched. Like every read of stored events, it keeps the day's events from eviction
    /// until Email quits.
    pub(crate) async fn read(
        store: &Store,
        shown: &[String],
        day: Date,
        zone: &TimeZone,
    ) -> Result<Self, String> {
        let end = day.tomorrow().map_err(|_| NO_SUCH_DAY.to_owned())?;
        // An error may quote what it was reading, so it is dropped.
        let events = store
            .events(shown, day..end, zone)
            .await
            .map_err(|_| STORE_FAILED.to_owned())?;
        let calendars = store
            .calendars()
            .await
            .map_err(|_| STORE_FAILED.to_owned())?;
        Ok(Self { events, calendars })
    }

    /// The event with the key `key`, as the calendar shows it in `zone` to the account whose
    /// mail address is `mail`.
    pub(crate) fn find(
        &self,
        mail: &str,
        zone: &TimeZone,
        key: &str,
    ) -> Option<proposed::Found<'_>> {
        proposed::find(&self.events, &self.calendars, mail, zone, key)
    }

    /// The day of the event `at` names, read again from its calendar's server and then from
    /// `store`, for the press of a proposal's button: what the server has now is what the
    /// event is compared in, not what Email last happened to fetch. `shown` are the calendars
    /// the user has shown and `zone` Email's zone.
    ///
    /// Nothing is read, and the press is refused with a sentence, when Email's zone isn't the
    /// one the proposal was made in (its day and its times would be read as others, and the
    /// proposal has failed), when the user has hidden the event's calendar since, and when
    /// the server can't be reached or won't answer: an event that can't be checked is not
    /// changed.
    ///
    /// For a proposal for a whole series, how the series repeats is read from the server
    /// again too ([`At::series_holds`]), and the press is refused when it isn't as it was.
    pub(crate) async fn refreshed(
        store: &Store,
        shown: &[String],
        zone: &TimeZone,
        at: &At,
    ) -> Result<Self, String> {
        if at.seen.zone.as_deref() != zone.iana_name() {
            return Err(ZONE_CHANGED.to_owned());
        }
        if !shown.contains(&at.seen.calendar) {
            return Err(HIDDEN.to_owned());
        }
        let end = at.day.tomorrow().map_err(|_| NO_SUCH_DAY.to_owned())?;
        // An error may quote what it was reading, so it is dropped.
        store
            .sync_events(&at.seen.calendar, at.day..end, zone)
            .await
            .map_err(|_| UNCHECKED.to_owned())?;
        let day = Self::read(store, shown, at.day, zone).await?;
        // With no event of the series left on the day there is no series to ask after, and
        // finding the event again says that it is gone.
        let on_the_day = at.series().is_some_and(|series| {
            day.events
                .iter()
                .any(|stored| stored.event.recurring_event_id.as_deref() == Some(series))
        });
        if on_the_day {
            at.series_holds(store).await?;
        }
        Ok(day)
    }

    /// The event `at` names, found again in this day and still as its proposal's card shows
    /// it, or the sentence that says why the proposal can't be carried out: the event is gone
    /// from the day, it is still on its way to the calendar, its calendar is another
    /// account's, or it has changed. `mail` is the mail account's address and `zone` Email's
    /// zone.
    pub(crate) fn again(
        &self,
        mail: &str,
        zone: &TimeZone,
        at: &At,
    ) -> Result<proposed::Found<'_>, String> {
        let found = self
            .find(mail, zone, &at.key)
            .ok_or_else(|| GONE.to_owned())?;
        if found.stored.unsynced {
            return Err(proposed::NOT_SAVED_YET.to_owned());
        }
        if !found.own {
            return Err(proposed::NOT_THIS_ACCOUNT.to_owned());
        }
        if !at.still(&found) {
            return Err(CHANGED.to_owned());
        }
        Ok(found)
    }
}

/// `day` as a payload and a result give a date.
fn ymd(day: Date) -> String {
    day.strftime("%Y-%m-%d").to_string()
}

/// The local date and time `text` starts with, when it is a time as [`rfc3339`] writes one.
fn local(text: &str) -> Option<DateTime> {
    text.get(..19)?.parse().ok()
}

/// When something from `start` to `end` is, as an event's card says it, with its year: `Thu,
/// Nov 19, 2026, 2:00 PM – 3:00 PM`. The two are as a payload keeps them: for an all-day
/// event its first and last days, else times with their offset. An all-day event of several
/// days says both: `Thu, Nov 19 – Sat, Nov 21, 2026, all day`. `None` when they can't be read.
fn span(start: &str, end: &str, all_day: bool) -> Option<String> {
    let day = |day: Date| day.strftime("%a, %b %-d, %Y").to_string();
    if all_day {
        let (first, last) = (parse_date(start)?, parse_date(end)?);
        return Some(if last <= first {
            format!("{}, all day", day(first))
        } else if first.year() == last.year() {
            format!("{} – {}, all day", first.strftime("%a, %b %-d"), day(last))
        } else {
            format!("{} – {}, all day", day(first), day(last))
        });
    }
    let (start, end) = (local(start)?, local(end)?);
    let time = |at: &DateTime| at.strftime("%-I:%M %p").to_string();
    Some(if start.date() == end.date() {
        format!("{}, {} – {}", day(start.date()), time(&start), time(&end))
    } else {
        format!(
            "{}, {} – {}, {}",
            day(start.date()),
            time(&start),
            day(end.date()),
            time(&end)
        )
    })
}

/// The moment the time `text` names, which has its offset, in `zone`.
fn zoned(text: &str, zone: &TimeZone) -> Option<Zoned> {
    Some(text.parse::<Timestamp>().ok()?.to_zoned(zone.clone()))
}

/// The text at `key` in `value`.
fn text_at(value: &Value, key: &str) -> Option<String> {
    value.get(key)?.as_str().map(str::to_owned)
}

/// The text at `key` in `value`, or `None` in it for a `null` or nothing there. The outer
/// `None` is for anything else.
fn optional_at(value: &Value, key: &str) -> Option<Option<String>> {
    match value.get(key) {
        None | Some(Value::Null) => Some(None),
        Some(Value::String(text)) => Some(Some(text.clone())),
        Some(_) => None,
    }
}

/// The list of texts at `key` in `value`.
fn list_at(value: &Value, key: &str) -> Option<Vec<String>> {
    value
        .get(key)?
        .as_array()?
        .iter()
        .map(|entry| entry.as_str().map(str::to_owned))
        .collect()
}

/// What an event was like when a change to it was proposed: what its card shows of it, and
/// what the press compares the event with before it does anything. Stored as `{ "title": …,
/// "start": …, "end": …, "all_day": false, "guests": [address, …], "location": … | null,
/// "description": … | null, "organizer": … | null, "calendar": …, "calendar_name": …, "me": …,
/// "repeats": { "series": … | null, "rule": … | null, "raw": […] }, "link": … | null, "zone": …
/// | null }`, its times as the read tools give them.
#[derive(Clone)]
pub(crate) struct Seen {
    /// Its title, on one line and whole.
    title: String,
    /// When it starts: a time with its offset, or a date for an all-day event.
    start: String,
    /// When it ends: a time with its offset, or an all-day event's last day.
    end: String,
    /// Whether it is an all-day event.
    all_day: bool,
    /// Its guests' addresses, in ASCII lower case and in order, the user's own among them.
    guests: Vec<String>,
    /// Where it is, on one line and whole.
    location: Option<String>,
    /// What it is about, as the calendar has it. Kept to be compared, and shown on no card.
    description: Option<String>,
    /// Its organizer's address, in ASCII lower case.
    organizer: Option<String>,
    /// The id of the calendar it is on.
    calendar: String,
    /// The name the user knows that calendar by, on one line.
    calendar_name: String,
    /// The user's own address on that calendar, in ASCII lower case, which is not a guest a
    /// card names.
    me: String,
    /// Whether it is one of a series and how the series repeats: the series' id and its rule,
    /// as the calendar gives them.
    repeats: Value,
    /// The address of its meeting link.
    link: Option<String>,
    /// The name of the zone its day and times were read in.
    zone: Option<String>,
}

/// Shows how long each part is and none of its words.
impl std::fmt::Debug for Seen {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let length = |text: &Option<String>| text.as_ref().map(|text| text.chars().count());
        f.debug_struct("Seen")
            .field("title", &self.title.chars().count())
            .field("all_day", &self.all_day)
            .field("guests", &self.guests.len())
            .field("location", &length(&self.location))
            .field("description", &length(&self.description))
            .field("organizer", &self.organizer.is_some())
            .field("link", &self.link.is_some())
            .finish_non_exhaustive()
    }
}

/// `address` as two reads of it compare: on one line, whole, in ASCII lower case. Only ASCII
/// letters are folded, since folding the others takes some of them for ASCII ones.
fn folded(address: &str) -> String {
    one_line(address, WHOLE).to_ascii_lowercase()
}

impl Seen {
    /// What `found` is like now.
    fn of(found: &proposed::Found<'_>) -> Self {
        let event = &found.event;
        let source = &found.stored.event;
        let (start, end) = if event.all_day {
            // An all-day event ends at the start of the day after its last.
            let day = event.start.date();
            let last = event
                .end
                .date()
                .yesterday()
                .map_or(day, |last| last.max(day));
            (ymd(day), ymd(last))
        } else {
            (rfc3339(&event.start), rfc3339(&event.end))
        };
        let mut guests: Vec<String> = source
            .attendees
            .iter()
            .filter(|attendee| !attendee.resource)
            .filter_map(|attendee| attendee.email.as_deref())
            .map(folded)
            .collect();
        guests.sort();
        guests.dedup();
        Self {
            title: one_line(&event.title, WHOLE),
            start,
            end,
            all_day: event.all_day,
            guests,
            location: source
                .location
                .as_deref()
                .map(|place| one_line(place, WHOLE))
                .filter(|place| !place.is_empty()),
            description: source
                .description
                .clone()
                .filter(|about| !about.trim().is_empty()),
            organizer: source
                .organizer
                .as_ref()
                .and_then(|organizer| organizer.email.as_deref())
                .map(folded)
                .filter(|address| !address.is_empty()),
            calendar: found.stored.calendar_id.clone(),
            calendar_name: one_line(found.calendar_name(), WHOLE),
            me: folded(&found.me),
            repeats: json!({
                "series": source.recurring_event_id,
                "rule": serde_json::to_value(&source.recurrence).unwrap_or(Value::Null),
                "raw": source.raw_recurrence,
            }),
            link: source
                .conference
                .as_ref()
                .and_then(|conference| conference.join_url.clone()),
            zone: event.start.time_zone().iana_name().map(str::to_owned),
        }
    }

    /// As a payload keeps it.
    fn json(&self) -> Value {
        json!({
            "title": self.title,
            "start": self.start,
            "end": self.end,
            "all_day": self.all_day,
            "guests": self.guests,
            "location": self.location,
            "description": self.description,
            "organizer": self.organizer,
            "calendar": self.calendar,
            "calendar_name": self.calendar_name,
            "me": self.me,
            "repeats": self.repeats,
            "link": self.link,
            "zone": self.zone,
        })
    }

    /// What `value` keeps, or `None` when it isn't of this shape or its times can't be read.
    fn read(value: &Value) -> Option<Self> {
        let seen = Self {
            title: text_at(value, "title")?,
            start: text_at(value, "start")?,
            end: text_at(value, "end")?,
            all_day: value.get("all_day")?.as_bool()?,
            guests: list_at(value, "guests")?,
            location: optional_at(value, "location")?,
            description: optional_at(value, "description")?,
            organizer: optional_at(value, "organizer")?,
            calendar: text_at(value, "calendar")?,
            calendar_name: text_at(value, "calendar_name")?,
            me: text_at(value, "me")?,
            repeats: value.get("repeats")?.clone(),
            link: optional_at(value, "link")?,
            zone: optional_at(value, "zone")?,
        };
        seen.when().map(|_| seen)
    }

    /// Whether `now`, what the event is like now, is what this was: the same title, the same
    /// start and end as moments (whatever zone each was written in), the same guests, place,
    /// description and organizer, on the same calendar, one of the same series with the same
    /// rule, with the same meeting link.
    fn same(&self, now: &Self) -> bool {
        let at_same = |was: &str, is: &str| {
            if self.all_day {
                return was == is;
            }
            match (was.parse::<Timestamp>(), is.parse::<Timestamp>()) {
                (Ok(was), Ok(is)) => was == is,
                _ => was == is,
            }
        };
        self.title == now.title
            && self.all_day == now.all_day
            && at_same(&self.start, &now.start)
            && at_same(&self.end, &now.end)
            && self.guests == now.guests
            && self.location == now.location
            && self.description == now.description
            && self.organizer == now.organizer
            && self.calendar == now.calendar
            && self.repeats == now.repeats
            && self.link == now.link
    }

    /// When it is, as its card says it.
    fn when(&self) -> Option<String> {
        span(&self.start, &self.end, self.all_day)
    }

    /// Its guests other than the user, who are the ones a change to it is told to.
    fn others(&self) -> Vec<String> {
        self.guests
            .iter()
            .filter(|guest| **guest != self.me)
            .cloned()
            .collect()
    }
}

/// The event a proposal is about: where to find it again, and what it was like.
#[derive(Clone)]
pub(crate) struct At {
    /// The event's key, as the calendar gives it.
    pub key: String,
    /// The day it starts on in the account's zone, which is the day it is found among.
    pub day: Date,
    /// What it was like when the change was proposed.
    seen: Seen,
    /// How its series repeated when a change to the whole series was proposed: the series'
    /// rule as the calendar's server gave it then. `None` for a proposal about the one event.
    /// Stored beside the event as `"series_rule"`.
    rule: Option<Value>,
}

/// Shows what [`Seen`] shows of the event, and not its key, which holds its calendar's
/// address.
impl std::fmt::Debug for At {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("At")
            .field("seen", &self.seen)
            .field("rule", &self.rule.is_some())
            .finish_non_exhaustive()
    }
}

impl At {
    /// `found`, which is on `day` and has the key `key`, as it is now.
    fn of(found: &proposed::Found<'_>, key: &str, day: Date) -> Self {
        Self {
            key: key.to_owned(),
            day,
            seen: Seen::of(found),
            rule: None,
        }
    }

    /// What the payload `payload` keeps of its event, under `key`, `day`, `event` and
    /// `series_rule`.
    fn read(payload: &Value) -> Option<Self> {
        Some(Self {
            key: text_at(payload, "key")?,
            day: parse_date(payload.get("day")?.as_str()?)?,
            seen: Seen::read(payload.get("event")?)?,
            rule: payload
                .get("series_rule")
                .filter(|rule| !rule.is_null())
                .cloned(),
        })
    }

    /// The id of the series the event is one of, if it is one of any.
    fn series(&self) -> Option<&str> {
        self.seen.repeats.get("series")?.as_str()
    }

    /// This, for a proposal for the event's whole series: with how the series repeats now,
    /// read from the calendar's server through `store`. Refused with a sentence for the model
    /// when the event is one of no series, when the server can't be asked, and when the
    /// series' rule can't be held to be compared at the press.
    async fn of_series(mut self, store: &Store) -> Result<Self, String> {
        let Some(series) = self.series() else {
            return Err(proposed::NOT_A_SERIES.to_owned());
        };
        // An error may quote what it was reading, so it is dropped.
        let rule = series_rule(store, &self.seen.calendar, series)
            .await
            .map_err(|_| SERIES_UNREAD.to_owned())?;
        self.rule = Some(rule.ok_or_else(|| SERIES_UNCOMPARED.to_owned())?);
        Ok(self)
    }

    /// Checks, for a proposal for the event's whole series, that the series still repeats as
    /// it did when that was proposed, by asking the calendar's server through `store`. A
    /// proposal about the one event has nothing to check. Refused with the sentence for a
    /// server that can't be asked, and with the one for an event that changed when the series
    /// repeats otherwise now.
    async fn series_holds(&self, store: &Store) -> Result<(), String> {
        let Some(was) = &self.rule else {
            return Ok(());
        };
        let Some(series) = self.series() else {
            return Err(CHANGED.to_owned());
        };
        // An error may quote what it was reading, so it is dropped.
        let now = series_rule(store, &self.seen.calendar, series)
            .await
            .map_err(|_| UNCHECKED.to_owned())?;
        if now.as_ref() == Some(was) {
            Ok(())
        } else {
            Err(CHANGED.to_owned())
        }
    }

    /// Whether a proposal for `found`, the event found again, may still be for its whole
    /// series when it is (`all`): the event is one of a series, and how that series repeated
    /// was kept to be compared. A proposal about the one event always may.
    fn covers(&self, found: &proposed::Found<'_>, all: bool) -> bool {
        !all || (found.repeats() && self.rule.is_some())
    }

    /// Whether `found`, the event as it is now, is still as the proposal's card shows it.
    fn still(&self, found: &proposed::Found<'_>) -> bool {
        self.seen.same(&Seen::of(found))
    }
}

/// Text of a payload, which shows as its length when debugged.
#[derive(Clone)]
struct Shown(String);

/// Shows how long the text is and none of it.
impl std::fmt::Debug for Shown {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} characters", self.0.chars().count())
    }
}

/// A proposal to answer an invitation. Stored as `{ "key": …, "day": …, "event": {…},
/// "series_rule": {…} | null, "organizer": … | null, "response": "yes" | "no" | "maybe", "all":
/// false }`.
#[derive(Clone, Debug)]
pub(crate) struct Answer {
    /// The event.
    pub at: At,
    /// Who organizes it, for the card: their address, and their name after it.
    organizer: Option<Shown>,
    /// The answer to give.
    pub status: RsvpStatus,
    /// Whether it is to every event of the series.
    pub all: bool,
}

/// The word for the answer `status`, as its button says it.
fn answer_word(status: RsvpStatus) -> &'static str {
    match status {
        RsvpStatus::Accepted => "Yes",
        RsvpStatus::Declined => "No",
        RsvpStatus::Tentative => "Maybe",
        RsvpStatus::NeedsAction => "Nothing",
    }
}

impl Answer {
    /// Whether the user may still give this answer to `found`, the event found again: they
    /// are invited to it, and it is one of a series, whose rule was kept, when the answer is
    /// to the series.
    pub(crate) fn still(&self, found: &proposed::Found<'_>) -> bool {
        found.can_answer() && self.at.covers(found, self.all)
    }

    /// As a payload keeps it.
    fn json(&self) -> Value {
        let response = match self.status {
            RsvpStatus::Accepted => "yes",
            RsvpStatus::Declined => "no",
            RsvpStatus::Tentative | RsvpStatus::NeedsAction => "maybe",
        };
        json!({
            "key": self.at.key,
            "day": ymd(self.at.day),
            "event": self.at.seen.json(),
            "series_rule": self.at.rule,
            "organizer": self.organizer.as_ref().map(|organizer| organizer.0.as_str()),
            "response": response,
            "all": self.all,
        })
    }

    /// What `payload` keeps, or `None` when it isn't of this shape.
    fn read(payload: &Value) -> Option<Self> {
        let status = match payload.get("response")?.as_str()? {
            "yes" => RsvpStatus::Accepted,
            "no" => RsvpStatus::Declined,
            "maybe" => RsvpStatus::Tentative,
            _ => return None,
        };
        Some(Self {
            at: At::read(payload)?,
            organizer: optional_at(payload, "organizer")?.map(Shown),
            status,
            all: payload.get("all")?.as_bool()?,
        })
    }
}

/// A proposal to make a new event. Stored as `{ "calendar": …, "calendar_name": …, "title":
/// …, "start": …, "end": …, "guests": [address, …], "location": … | null, "description": … |
/// null, "meeting": "meet" | "teams" | null }`, its times with their offsets.
#[derive(Clone)]
pub(crate) struct Creation {
    /// The id of the calendar it goes on.
    calendar: String,
    /// The name the user knows that calendar by, on one line.
    calendar_name: String,
    /// Its title.
    title: String,
    /// When it starts.
    start: String,
    /// When it ends.
    end: String,
    /// Its guests' addresses.
    guests: Vec<String>,
    /// Where it is.
    location: Option<String>,
    /// What it is about, as plain text.
    description: Option<String>,
    /// The meeting link to make with it.
    meeting: Option<OnlineMeetingKind>,
}

/// Shows how long each part is and none of its words.
impl std::fmt::Debug for Creation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let length = |text: &Option<String>| text.as_ref().map(|text| text.chars().count());
        f.debug_struct("Creation")
            .field("title", &self.title.chars().count())
            .field("guests", &self.guests.len())
            .field("location", &length(&self.location))
            .field("description", &length(&self.description))
            .field("meeting", &self.meeting.is_some())
            .finish_non_exhaustive()
    }
}

impl Creation {
    /// As a payload keeps it.
    fn json(&self) -> Value {
        let meeting = match self.meeting {
            Some(OnlineMeetingKind::GoogleMeet) => Some("meet"),
            Some(OnlineMeetingKind::TeamsForBusiness) => Some("teams"),
            Some(OnlineMeetingKind::SkypeForConsumer) | None => None,
        };
        json!({
            "calendar": self.calendar,
            "calendar_name": self.calendar_name,
            "title": self.title,
            "start": self.start,
            "end": self.end,
            "guests": self.guests,
            "location": self.location,
            "description": self.description,
            "meeting": meeting,
        })
    }

    /// What `payload` keeps, or `None` when it isn't of this shape or its times can't be read.
    fn read(payload: &Value) -> Option<Self> {
        let meeting = match optional_at(payload, "meeting")?.as_deref() {
            None => None,
            Some("meet") => Some(OnlineMeetingKind::GoogleMeet),
            Some("teams") => Some(OnlineMeetingKind::TeamsForBusiness),
            Some(_) => return None,
        };
        let made = Self {
            calendar: text_at(payload, "calendar")?,
            calendar_name: text_at(payload, "calendar_name")?,
            title: text_at(payload, "title")?,
            start: text_at(payload, "start")?,
            end: text_at(payload, "end")?,
            guests: list_at(payload, "guests")?,
            location: optional_at(payload, "location")?,
            description: optional_at(payload, "description")?,
            meeting,
        };
        span(&made.start, &made.end, false)?;
        Some(made)
    }

    /// The event to make, its times in `zone`, when it can still be made as its card shows
    /// it: the calendar it goes on is still one of the account's own that the user can write
    /// to (`calendars` is the account's list of them and `mail` its address), and its times
    /// can still be read. Otherwise the sentence that says it can't.
    pub(crate) fn checked(
        &self,
        calendars: &[AccountCalendar],
        mail: &str,
        zone: &TimeZone,
    ) -> Result<NewEvent, String> {
        if !proposed::takes_new_events(calendars, mail, &self.calendar) {
            return Err(NO_HOME.to_owned());
        }
        self.event(zone).ok_or_else(|| NO_HOME.to_owned())
    }

    /// The event to make, its times in `zone`, or `None` when its times can't be read.
    fn event(&self, zone: &TimeZone) -> Option<NewEvent> {
        Some(NewEvent {
            calendar: self.calendar.clone(),
            title: self.title.clone(),
            start: zoned(&self.start, zone)?,
            end: zoned(&self.end, zone)?,
            guests: self.guests.clone(),
            location: self.location.clone().unwrap_or_default(),
            description: self.description.clone().unwrap_or_default(),
            meeting: self.meeting,
        })
    }
}

/// A proposal to change an event. Stored as `{ "key": …, "day": …, "event": {…},
/// "series_rule": {…} | null, "all": false, "changes": { "title": … | null, "start": … | null, "end": … | null, "location": … |
/// null, "description": … | null, "add_guests": […], "remove_guests": […] }, "notify": true
/// }`. Only what changes is in `changes`, and a new start comes with its end.
#[derive(Clone)]
pub(crate) struct Edit {
    /// The event.
    pub at: At,
    /// Whether it is to every event of the series.
    pub all: bool,
    /// Its new title.
    title: Option<String>,
    /// When it newly starts and ends, each a time with its offset.
    when: Option<(String, String)>,
    /// Where it newly is.
    location: Option<String>,
    /// What it is newly about, as plain text.
    description: Option<String>,
    /// The addresses of the guests it adds.
    add: Vec<String>,
    /// The addresses of the guests it takes off.
    remove: Vec<String>,
    /// Whether the event's guests are told.
    notify: bool,
}

/// Shows which fields change and how long each is, and none of their words.
impl std::fmt::Debug for Edit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let length = |text: &Option<String>| text.as_ref().map(|text| text.chars().count());
        f.debug_struct("Edit")
            .field("at", &self.at)
            .field("all", &self.all)
            .field("title", &length(&self.title))
            .field("when", &self.when.is_some())
            .field("location", &length(&self.location))
            .field("description", &length(&self.description))
            .field("add", &self.add.len())
            .field("remove", &self.remove.len())
            .field("notify", &self.notify)
            .finish()
    }
}

impl Edit {
    /// As a payload keeps it.
    fn json(&self) -> Value {
        let (start, end) = match &self.when {
            Some((start, end)) => (Some(start), Some(end)),
            None => (None, None),
        };
        json!({
            "key": self.at.key,
            "day": ymd(self.at.day),
            "event": self.at.seen.json(),
            "series_rule": self.at.rule,
            "all": self.all,
            "changes": {
                "title": self.title,
                "start": start,
                "end": end,
                "location": self.location,
                "description": self.description,
                "add_guests": self.add,
                "remove_guests": self.remove,
            },
            "notify": self.notify,
        })
    }

    /// What `payload` keeps, or `None` when it isn't of this shape or a time can't be read.
    fn read(payload: &Value) -> Option<Self> {
        let changes = payload.get("changes")?;
        let when = match (optional_at(changes, "start")?, optional_at(changes, "end")?) {
            (Some(start), Some(end)) => {
                span(&start, &end, false)?;
                Some((start, end))
            }
            (None, None) => None,
            _ => return None,
        };
        Some(Self {
            at: At::read(payload)?,
            all: payload.get("all")?.as_bool()?,
            title: optional_at(changes, "title")?,
            when,
            location: optional_at(changes, "location")?,
            description: optional_at(changes, "description")?,
            add: list_at(changes, "add_guests")?,
            remove: list_at(changes, "remove_guests")?,
            notify: payload.get("notify")?.as_bool()?,
        })
    }

    /// The edit of `found`, the event found again, that this proposes, worked out by the
    /// rules it was proposed under, its new times in `zone`. It is refused, as an event that
    /// changed, when the user may no longer make it, when it would no longer change anything,
    /// when whether the guests are told is no longer what the card says, and when it is for a
    /// whole series whose rule wasn't kept to be compared.
    pub(crate) fn plan(
        &self,
        found: &proposed::Found<'_>,
        zone: &TimeZone,
    ) -> Result<proposed::Plan, String> {
        if !self.at.covers(found, self.all) {
            return Err(CHANGED.to_owned());
        }
        let changes = self.changes(zone).ok_or_else(|| CHANGED.to_owned())?;
        let plan = proposed::plan(found, &changes, self.all).map_err(|_| CHANGED.to_owned())?;
        if plan.tells_guests() != self.notify {
            return Err(CHANGED.to_owned());
        }
        Ok(plan)
    }

    /// The fields to change, the new times in `zone`, or `None` when they can't be read.
    fn changes(&self, zone: &TimeZone) -> Option<Changes> {
        let when = match &self.when {
            Some((start, end)) => Some((zoned(start, zone)?, zoned(end, zone)?)),
            None => None,
        };
        Some(Changes {
            title: self.title.clone(),
            when,
            location: self.location.clone(),
            description: self.description.clone(),
            add_guests: self.add.clone(),
            remove_guests: self.remove.clone(),
        })
    }
}

/// A proposal to delete an event. Stored as `{ "key": …, "day": …, "event": {…},
/// "series_rule": {…} | null, "all": false, "mine": true, "notify": true, "everyone": false }`.
#[derive(Clone, Debug)]
pub(crate) struct Deletion {
    /// The event.
    pub at: At,
    /// Whether it is every event of the series.
    pub all: bool,
    /// Whether the user organizes the event. One they only attend leaves their own calendar.
    mine: bool,
    /// Whether the event's guests are told.
    notify: bool,
    /// Whether it goes for everyone who sees its calendar, though the user doesn't organize
    /// it: it is on a shared calendar, and not the user's own copy on their own.
    everyone: bool,
}

impl Deletion {
    /// The deletion of `found` (of its whole series with `all`), with what it does to others
    /// as it is now.
    fn of(found: &proposed::Found<'_>, at: At, all: bool) -> Self {
        Self {
            at,
            all,
            mine: found.mine(),
            notify: found.delete_tells_guests(),
            everyone: found.delete_is_for_everyone(),
        }
    }

    /// Whether deleting `found`, the event found again, is still what the card says: the user
    /// may delete it, it is one of a series, whose rule was kept, when the series is to go,
    /// and who organizes it, whether its guests are told and whether it goes for everyone are
    /// as they were.
    pub(crate) fn still(&self, found: &proposed::Found<'_>) -> bool {
        found.can_delete()
            && self.at.covers(found, self.all)
            && found.mine() == self.mine
            && found.delete_tells_guests() == self.notify
            && found.delete_is_for_everyone() == self.everyone
    }

    /// As a payload keeps it.
    fn json(&self) -> Value {
        json!({
            "key": self.at.key,
            "day": ymd(self.at.day),
            "event": self.at.seen.json(),
            "series_rule": self.at.rule,
            "all": self.all,
            "mine": self.mine,
            "notify": self.notify,
            "everyone": self.everyone,
        })
    }

    /// What `payload` keeps, or `None` when it isn't of this shape.
    fn read(payload: &Value) -> Option<Self> {
        Some(Self {
            at: At::read(payload)?,
            all: payload.get("all")?.as_bool()?,
            mine: payload.get("mine")?.as_bool()?,
            notify: payload.get("notify")?.as_bool()?,
            everyone: payload.get("everyone")?.as_bool()?,
        })
    }
}

/// What an act of this module's proposes, read from its payload.
#[derive(Clone, Debug)]
pub(crate) enum Proposal {
    /// An answer to an invitation.
    Answer(Answer),
    /// A new event.
    Create(Creation),
    /// A change to an event.
    Change(Edit),
    /// The deletion of an event.
    Delete(Deletion),
}

impl Proposal {
    /// The event the proposal is about, or `None` for a new event, which is about none.
    pub(crate) fn at(&self) -> Option<&At> {
        match self {
            Self::Answer(answer) => Some(&answer.at),
            Self::Change(edit) => Some(&edit.at),
            Self::Delete(deletion) => Some(&deletion.at),
            Self::Create(_) => None,
        }
    }
}

/// What `act` proposes, when it is one of this module's and its payload can be read.
pub(crate) fn proposal(act: &Act) -> Option<Proposal> {
    Some(match Kind::parse(&act.kind)? {
        Kind::Rsvp => Proposal::Answer(Answer::read(&act.payload)?),
        Kind::EventCreate => Proposal::Create(Creation::read(&act.payload)?),
        Kind::EventChange => Proposal::Change(Edit::read(&act.payload)?),
        Kind::EventDelete => Proposal::Delete(Deletion::read(&act.payload)?),
        _ => return None,
    })
}

/// The local date and time `name` of `args`, as `YYYY-MM-DDTHH:MM` in `zone`, when it was
/// given. Seconds after it are let through and dropped, since a model often writes them.
fn moment(args: &Args, name: &str, zone: &TimeZone) -> Result<Option<Zoned>, String> {
    let Some(value) = args.get(name) else {
        return Ok(None);
    };
    let wrong = || format!("\"{name}\" must be a local date and time like 2026-12-07T14:30.");
    let text = value.as_str().map(str::trim).ok_or_else(wrong)?;
    let (day, time) = text.split_once('T').ok_or_else(wrong)?;
    let time = match (time.get(..5), time.get(5..6), time.get(6..)) {
        (Some(short), Some(":"), Some(seconds))
            if seconds.len() == 2 && seconds.bytes().all(|byte| byte.is_ascii_digit()) =>
        {
            short
        }
        _ => time,
    };
    let (day, time) = parse_date(day).zip(parse_time(time)).ok_or_else(wrong)?;
    day.to_datetime(time)
        .to_zoned(zone.clone())
        .map(Some)
        .map_err(|_| wrong())
}

/// Refuses an event from `start` to `end` that ends before it starts, starts more than a year
/// from `now`, or started more than a day before it.
fn in_range(start: &Zoned, end: &Zoned, now: Timestamp) -> Result<(), String> {
    if end.timestamp() <= start.timestamp() {
        return Err(ENDS_FIRST.to_owned());
    }
    let since = start.timestamp().duration_since(now);
    if since > SignedDuration::from_hours(366 * 24) {
        return Err(TOO_FAR.to_owned());
    }
    if since < SignedDuration::from_hours(-24) {
        return Err(PASSED.to_owned());
    }
    Ok(())
}

/// Whether `address` is one bare email address. Anything outside ASCII is refused before the
/// address is matched, since matching without regard to case takes some letters outside it
/// for ASCII ones.
fn is_bare_address(address: &str) -> bool {
    address.is_ascii()
        && address.len() <= LONGEST_ADDRESS
        && !address.chars().any(|character| character.is_whitespace())
        && recipients::is_valid(address)
}

/// The addresses in the list `name` of `args`, when it was given: at most [`MAX_GUESTS`] of
/// them, each one bare address. One given twice counts once, whatever its case.
fn addresses(args: &Args, name: &str) -> Result<Vec<String>, String> {
    let wrong = || {
        format!(
            "\"{name}\" must be a list of at most {MAX_GUESTS} email addresses, each just the address, like priya@northwind-supply.com."
        )
    };
    let given = match args.get(name) {
        None => return Ok(Vec::new()),
        Some(Value::Array(given)) => given,
        Some(_) => return Err(wrong()),
    };
    if given.len() > MAX_GUESTS {
        return Err(wrong());
    }
    let mut addresses: Vec<String> = Vec::new();
    for entry in given {
        let address = entry.as_str().map(str::trim).ok_or_else(wrong)?;
        if !is_bare_address(address) {
            return Err(wrong());
        }
        if !addresses
            .iter()
            .any(|known| known.eq_ignore_ascii_case(address))
        {
            addresses.push(address.to_owned());
        }
    }
    Ok(addresses)
}

/// The description `name` of `args`, when it was given: plain text of at most
/// [`MAX_DESCRIPTION`] characters, without what hides or reorders text.
fn described(args: &Args, name: &str) -> Result<Option<String>, String> {
    let Some(text) = args.optional_text(name)? else {
        return Ok(None);
    };
    if text.chars().count() > MAX_DESCRIPTION {
        return Err(format!("\"{name}\" may be at most 4,000 characters."));
    }
    Ok(Some(clean(text).trim().to_owned()).filter(|text| !text.is_empty()))
}

/// The place `name` of `args`, when it was given, on one line.
fn place(args: &Args, name: &str) -> Result<Option<String>, String> {
    Ok(args
        .optional_text(name)?
        .map(|place| one_line(place, MAX_PLACE))
        .filter(|place| !place.is_empty()))
}

/// The meeting link a new event is given: none when none is wanted (`wanted`), the kind its
/// calendar makes (`makes`) when one is, and a refusal when the calendar makes none.
pub(super) fn meeting_link(
    wanted: bool,
    makes: Option<OnlineMeetingKind>,
) -> Result<Option<OnlineMeetingKind>, String> {
    match (wanted, makes) {
        (false, _) => Ok(None),
        (true, Some(kind)) => Ok(Some(kind)),
        (true, None) => Err(NO_MEETING_LINKS.to_owned()),
    }
}

/// What a tool answers once it has recorded the proposal `act`: the act and `what` it
/// proposed, which is Email's own sentence.
fn recorded(act: &Act, what: &str) -> Found {
    Found {
        data: json!({ "act": act.id.0, "proposed": format!("{what} {UNDECIDED}") }),
        summary: String::new(),
        cut_short: false,
    }
}

/// The event the call's `event_key` and `day` name, read by `then` from the day it is on.
/// Returns what `then` makes of it, or the sentence for a key the day doesn't have.
async fn with_event<T>(
    toolbox: &Toolbox,
    args: &Args,
    then: impl FnOnce(&proposed::Found<'_>, At) -> Result<T, String>,
) -> Result<T, String> {
    let key = args.text("event_key")?;
    let day = args.date("day")?;
    let stored = Day::read(toolbox.store(), &toolbox.calendars(), day, toolbox.zone()).await?;
    let Some(found) = stored.find(toolbox.me(), toolbox.zone(), key) else {
        return Err(NO_EVENT.to_owned());
    };
    if found.stored.unsynced {
        return Err(proposed::NOT_SAVED_YET.to_owned());
    }
    // A run proposes for the account its chat is in, and for no other account linked to it.
    if !found.own {
        return Err(proposed::NOT_THIS_ACCOUNT.to_owned());
    }
    let at = At::of(&found, key, day);
    then(&found, at)
}

/// `at` for a proposal that is for the event's whole series when `all`, which then holds how
/// the series repeats now ([`At::of_series`]), or the sentence that says why the whole series
/// can't be proposed for. Called once a tool has found that the user may do what it proposes,
/// so that nothing is asked of the calendar's server for a proposal that is refused anyway.
async fn scoped(toolbox: &Toolbox, at: At, all: bool) -> Result<At, String> {
    if all {
        at.of_series(toolbox.store()).await
    } else {
        Ok(at)
    }
}

/// `person` as an invitation's card names its organizer: the address first and whole, then
/// the name in brackets, like `jordan@calloway-freight.com (Jordan Blake)`. The name is
/// whatever the organizer chose to call themselves, which may be someone else's name or
/// address, so it never stands where the address does. One with no address says so.
fn organizer(person: &EventPerson) -> Option<String> {
    let name = person
        .display_name
        .as_deref()
        .map(|name| one_line(name, WHOLE))
        .filter(|name| !name.is_empty());
    let email = person
        .email
        .as_deref()
        .map(|email| one_line(email, WHOLE))
        .filter(|email| !email.is_empty());
    match (email, name) {
        (Some(email), Some(name)) if name != email => Some(format!("{email} ({name})")),
        (Some(email), _) => Some(email),
        (None, Some(name)) => Some(format!("no address ({name})")),
        (None, None) => None,
    }
}

/// `propose_rsvp`: proposes answering the invitation to an event.
async fn propose_rsvp(toolbox: &Toolbox, arguments: &Value) -> Outcome {
    let args = Args::read(arguments, &["event_key", "day", "response", "all"])?;
    let status = match args.get("response").and_then(Value::as_str).map(str::trim) {
        Some("yes") => RsvpStatus::Accepted,
        Some("no") => RsvpStatus::Declined,
        Some("maybe") => RsvpStatus::Tentative,
        _ => {
            return Err(
                "\"response\" is required and must be \"yes\", \"no\" or \"maybe\".".to_owned(),
            );
        }
    };
    let all = args.flag("all", false)?;
    let mut answer = with_event(toolbox, &args, |found, at| {
        if !found.can_answer() {
            return Err(NOT_INVITED.to_owned());
        }
        if all && !found.repeats() {
            return Err(proposed::NOT_A_SERIES.to_owned());
        }
        if !all && found.stored.event.my_rsvp(&found.me) == Some(status) {
            return Err(format!(
                "The user has already answered {} to that event, so there is nothing to change.",
                answer_word(status)
            ));
        }
        Ok(Answer {
            at,
            organizer: found
                .stored
                .event
                .organizer
                .as_ref()
                .filter(|_| !found.mine())
                .and_then(organizer)
                .map(Shown),
            status,
            all,
        })
    })
    .await?;
    answer.at = scoped(toolbox, answer.at, all).await?;
    let act = acts::record(toolbox, Kind::Rsvp, ActState::Proposed, answer.json()).await?;
    Ok(recorded(
        &act,
        &format!(
            "Proposed answering {} to the invitation.",
            answer_word(status)
        ),
    ))
}

/// `propose_event`: proposes a new event on the user's own calendar.
async fn propose_event(toolbox: &Toolbox, arguments: &Value) -> Outcome {
    let args = Args::read(
        arguments,
        &[
            "title",
            "start",
            "end",
            "guests",
            "location",
            "description",
            "meeting_link",
        ],
    )?;
    let title = one_line(args.text("title")?, MAX_TITLE);
    if title.is_empty() {
        return Err("\"title\" is required and must be text.".to_owned());
    }
    let zone = toolbox.zone();
    let required = |name: &str| {
        format!("\"{name}\" is required: a local date and time like 2026-12-07T14:30.")
    };
    let start = moment(&args, "start", zone)?.ok_or_else(|| required("start"))?;
    let end = moment(&args, "end", zone)?.ok_or_else(|| required("end"))?;
    in_range(&start, &end, toolbox.now())?;
    let mut guests = addresses(&args, "guests")?;
    let location = place(&args, "location")?;
    let description = described(&args, "description")?;
    let wants_link = args.flag("meeting_link", false)?;

    let calendars = toolbox
        .store()
        .calendars()
        .await
        .map_err(|_| STORE_FAILED.to_owned())?;
    let provider = if toolbox.inner.sources.gmail {
        CalendarProviderKind::Google
    } else {
        CalendarProviderKind::Microsoft
    };
    let (calendar, can_link) = proposed::new_event_home(&calendars, toolbox.me(), provider);
    let meeting = meeting_link(wants_link, can_link)?;
    // The user is on their own event without being invited to it.
    let own = calendars
        .iter()
        .find(|listed| listed.calendar.id == calendar)
        .map_or(toolbox.me(), |listed| listed.email.as_str());
    guests.retain(|guest| {
        !guest.eq_ignore_ascii_case(own) && !guest.eq_ignore_ascii_case(toolbox.me())
    });

    let calendar_name = calendars
        .iter()
        .find(|listed| listed.calendar.id == calendar)
        .map_or_else(
            || one_line(&calendar, WHOLE),
            |listed| one_line(listed.calendar.display_name(), WHOLE),
        );
    let made = Creation {
        calendar,
        calendar_name,
        title,
        start: rfc3339(&start),
        end: rfc3339(&end),
        guests,
        location,
        description,
        meeting,
    };
    let act = acts::record(toolbox, Kind::EventCreate, ActState::Proposed, made.json()).await?;
    Ok(recorded(&act, "Proposed creating the event."))
}

/// `propose_event_change`: proposes changing an event the user organizes.
async fn propose_event_change(toolbox: &Toolbox, arguments: &Value) -> Outcome {
    let args = Args::read(
        arguments,
        &[
            "event_key",
            "day",
            "title",
            "start",
            "end",
            "location",
            "description",
            "add_guests",
            "remove_guests",
            "all",
        ],
    )?;
    let zone = toolbox.zone();
    let title = args
        .optional_text("title")?
        .map(|title| one_line(title, MAX_TITLE))
        .filter(|title| !title.is_empty());
    let (start, end) = (moment(&args, "start", zone)?, moment(&args, "end", zone)?);
    let location = place(&args, "location")?;
    let description = described(&args, "description")?;
    let add_guests = addresses(&args, "add_guests")?;
    let remove_guests = addresses(&args, "remove_guests")?;
    let all = args.flag("all", false)?;
    let nothing = title.is_none()
        && start.is_none()
        && end.is_none()
        && location.is_none()
        && description.is_none()
        && add_guests.is_empty()
        && remove_guests.is_empty();
    if nothing {
        return Err(NO_CHANGE.to_owned());
    }
    let now = toolbox.now();

    let mut edit = with_event(toolbox, &args, |found, at| {
        // A new start alone moves the event and keeps its length. A new end alone leaves
        // where it starts.
        let (was_start, was_end) = (&found.event.start, &found.event.end);
        let when = match (start, end) {
            (None, None) => None,
            (Some(start), Some(end)) => Some((start, end)),
            (Some(start), None) => {
                let length = was_end.timestamp().duration_since(was_start.timestamp());
                let end = start.checked_add(length).map_err(|_| TOO_FAR.to_owned())?;
                Some((start, end))
            }
            (None, Some(end)) => Some((was_start.clone(), end)),
        };
        if let Some((start, end)) = &when {
            in_range(start, end, now)?;
        }
        let changes = Changes {
            title,
            when,
            location,
            description,
            add_guests,
            remove_guests,
        };
        let planned = proposed::plan(found, &changes, all).map_err(str::to_owned)?;
        let kept = &planned.kept;
        Ok(Edit {
            at,
            all,
            title: kept.title.clone(),
            when: kept
                .when
                .as_ref()
                .map(|(start, end)| (rfc3339(start), rfc3339(end))),
            location: kept.location.clone(),
            description: kept.description.clone(),
            add: kept.add_guests.clone(),
            remove: kept.remove_guests.clone(),
            notify: planned.tells_guests(),
        })
    })
    .await?;
    edit.at = scoped(toolbox, edit.at, all).await?;
    let act = acts::record(toolbox, Kind::EventChange, ActState::Proposed, edit.json()).await?;
    Ok(recorded(&act, "Proposed changing the event."))
}

/// `propose_event_delete`: proposes deleting an event.
async fn propose_event_delete(toolbox: &Toolbox, arguments: &Value) -> Outcome {
    let args = Args::read(arguments, &["event_key", "day", "all"])?;
    let all = args.flag("all", false)?;
    let mut deletion = with_event(toolbox, &args, |found, at| {
        if !found.can_delete() {
            return Err(READ_ONLY.to_owned());
        }
        if all && !found.repeats() {
            return Err(proposed::NOT_A_SERIES.to_owned());
        }
        Ok(Deletion::of(found, at, all))
    })
    .await?;
    deletion.at = scoped(toolbox, deletion.at, all).await?;
    let act = acts::record(
        toolbox,
        Kind::EventDelete,
        ActState::Proposed,
        deletion.json(),
    )
    .await?;
    Ok(recorded(&act, "Proposed deleting the event."))
}

/// A card's line for `text`, which someone else may have written (an event's title, its
/// place, a calendar's name, an address): Email's own `label`, then the text on one line,
/// whole and without what hides or reorders text. The label is what tells the line from one
/// of Email's own, so no such text is ever a line by itself.
fn labelled(label: &str, text: &str) -> String {
    format!("{label}: {}", one_line(text, WHOLE))
}

/// Adds to `lines` the line `heading` and then each of `addresses` on a line of its own,
/// whole, as `Guest: …`. With no address nothing is added. A card never counts guests in
/// place of naming them: who is emailed is what the user says yes to.
fn each(lines: &mut Vec<String>, heading: &str, addresses: &[String]) {
    if addresses.is_empty() {
        return;
    }
    lines.push(heading.to_owned());
    lines.extend(addresses.iter().map(|address| labelled("Guest", address)));
}

/// `count` guests in words: `no guests`, `1 guest`, `4 guests`.
fn guests_counted(count: usize) -> String {
    match count {
        0 => "no guests".to_owned(),
        1 => "1 guest".to_owned(),
        count => format!("{count} guests"),
    }
}

/// Whether the record of `act`, a proposal the user approved, says its change was handed to
/// the calendar: its note is the one the press writes once the change is queued. Any other
/// note is from before the change (that of a press that couldn't check, which the yes after
/// it leaves in place, [`CHECKING`] or [`SENDING`]), and says nothing of the change.
fn handed_over(act: &Act) -> bool {
    act.note.as_deref() == Some(SENT)
}

/// The note of `act`, a proposal the user approved, when its press is under way at `now`: the
/// note says its event is being checked ([`checking`]) or its change is about to be made
/// ([`sending`]), and the yes is no older than [`YES_SHOWS`].
///
/// A press ends within [`YES_STARTS`] of the yes or makes no change at all
/// (`agent/press/calendar.rs`), and then writes how it ended. So a note that still says under
/// way once [`YES_SHOWS`] has passed is of a press that will never end: Email quit or its
/// window was closed in the middle of it, or the tab that was pressed is gone. That one is
/// not under way, and neither is one with no time of its yes, of which nothing says it is
/// young. Both notes keep the time of the yes ([`sending`] writes it again as it was), so the
/// time is counted from the yes and not from the last step. A clock set back since the yes
/// makes the yes no older.
fn under_way(act: &Act, now: Timestamp) -> Option<&'static str> {
    let yes = act.decided?;
    if now.duration_since(yes) > YES_SHOWS {
        return None;
    }
    [CHECKING, SENDING]
        .into_iter()
        .find(|note| act.note.as_deref() == Some(*note))
}

/// How long from `now` the card of `act` goes on saying that its press is under way, when it
/// says so at `now`: what is left of [`YES_SHOWS`] since the yes. `None` for an act that
/// isn't a proposal to change the calendar, that isn't approved, or whose press isn't under
/// way ([`under_way`]).
///
/// The page that shows the card draws it again once this has passed
/// (`agent/press/calendar.rs`): nothing else may happen then to have it drawn, and the card
/// would go on saying what is no longer so.
pub(crate) fn shows_for(act: &Act, now: Timestamp) -> Option<SignedDuration> {
    let calendar = Kind::parse(&act.kind).map(Kind::domain) == Some(Domain::Calendar);
    if !calendar || act.state != ActState::Approved {
        return None;
    }
    under_way(act, now)?;
    let since = now.duration_since(act.decided?);
    Some((YES_SHOWS - since).min(YES_SHOWS))
}

/// Where a proposal stands, as its card says it, and whether it still has its buttons: only
/// one the user hasn't decided has them. One that waits says nothing, unless a press of it
/// couldn't check its event ([`unchecked`]) and put it back: then it says why and what to do
/// before pressing again, over its buttons. No other note is shown on a card that asks.
///
/// One that was approved says that its change was sent only when its record says so. While
/// its press is under way at `now` ([`under_way`]) it says just that, in the note's own
/// words, and never to ask again: the change may still be made, and asked for again it would
/// be made twice. Otherwise it says that it may not have been sent and to check the calendar
/// ([`UNFINISHED`]). That is what one whose press Email quit in the middle of says too, once
/// [`YES_SHOWS`] has passed since the yes: nothing will carry it out any more. Nothing is
/// written on the act for that. Only what its card says changes.
fn standing(act: &Act, now: Timestamp) -> (Option<String>, bool) {
    let note = act.note.clone().filter(|note| !note.trim().is_empty());
    match act.state {
        ActState::Proposed => (note.filter(|note| unchecked(note)), true),
        ActState::Approved if handed_over(act) => (Some(SENT.to_owned()), false),
        ActState::Approved => (
            Some(under_way(act, now).unwrap_or(UNFINISHED).to_owned()),
            false,
        ),
        ActState::Declined => (Some(note.unwrap_or_else(|| DECLINED.to_owned())), false),
        ActState::Failed => (
            Some(note.map_or_else(|| "Failed".to_owned(), |why| format!("Failed: {why}"))),
            false,
        ),
        // The states of a change that was made at once, which a proposal never has.
        ActState::Doing | ActState::Done | ActState::Undone => (note, false),
    }
}

/// A proposal's two buttons: the one that carries it out, which says `approve` and is drawn
/// as `tone`, and `Don't`.
fn buttons(approve: &str, tone: Tone) -> Vec<ActButton> {
    vec![
        ActButton {
            press: Press::Approve,
            label: approve.to_owned(),
            tone,
        },
        ActButton {
            press: Press::Decline,
            label: "Don't".to_owned(),
            tone: Tone::Plain,
        },
    ]
}

/// The card of `act` as it reads at `now`, when it is one of this module's and its payload can
/// be read: what is proposed as a question, the event and what would change, and the two
/// buttons for as long as the user hasn't decided. After that it says where the proposal
/// stands and has no button. The time is read only for how long a press reads as under way
/// ([`standing`]).
pub(crate) fn card(act: &Act, now: Timestamp) -> Option<ActCard> {
    let (title, lines, body, approve, tone) = match proposal(act)? {
        Proposal::Answer(answer) => {
            let word = answer_word(answer.status);
            let seen = &answer.at.seen;
            let mut lines = vec![
                labelled("Title", &seen.title),
                seen.when()?,
                labelled("Calendar", &seen.calendar_name),
            ];
            if let Some(organizer) = &answer.organizer {
                lines.push(labelled("Organizer", &organizer.0));
            }
            if answer.all {
                lines.push(WHOLE_SERIES.to_owned());
            }
            (
                format!("Answer {word} to this invitation?"),
                lines,
                None,
                word,
                Tone::Primary,
            )
        }
        Proposal::Create(made) => {
            let mut lines = vec![
                labelled("Title", &made.title),
                span(&made.start, &made.end, false)?,
                labelled("Calendar", &made.calendar_name),
            ];
            if let Some(place) = &made.location {
                lines.push(labelled("Where", place));
            }
            if made.meeting.is_some() {
                lines.push("With a meeting link".to_owned());
            }
            each(
                &mut lines,
                "Guests, who will each be emailed an invitation:",
                &made.guests,
            );
            (
                "Create this event?".to_owned(),
                lines,
                made.description.clone(),
                "Create",
                Tone::Primary,
            )
        }
        Proposal::Change(edit) => {
            let seen = &edit.at.seen;
            let was = seen.when()?;
            // What changes is two lines: as it is, then as it would be.
            let mut lines = Vec::new();
            lines.push(labelled("Title", &seen.title));
            if let Some(title) = &edit.title {
                lines.push(labelled("New title", title));
            }
            match &edit.when {
                Some((start, end)) => {
                    lines.push(format!("When: {was}"));
                    lines.push(format!("New time: {}", span(start, end, false)?));
                }
                None => lines.push(was),
            }
            lines.push(labelled("Calendar", &seen.calendar_name));
            if let Some(place) = &edit.location {
                if let Some(was) = &seen.location {
                    lines.push(labelled("Where", was));
                }
                lines.push(labelled("New place", place));
            }
            if edit.description.is_some() {
                lines.push("New description:".to_owned());
            }
            each(
                &mut lines,
                "Guests to add, who will each be emailed an invitation:",
                &edit.add,
            );
            each(&mut lines, "Guests to remove:", &edit.remove);
            if edit.all {
                lines.push(WHOLE_SERIES.to_owned());
            }
            if edit.notify {
                let others = seen.others();
                if others.is_empty() {
                    lines.push("Guests will be notified.".to_owned());
                }
                each(
                    &mut lines,
                    "Guests now on it, who will each be emailed about the change:",
                    &others,
                );
            }
            (
                "Change this event?".to_owned(),
                lines,
                edit.description.clone(),
                "Change",
                Tone::Primary,
            )
        }
        Proposal::Delete(deletion) => {
            let seen = &deletion.at.seen;
            let mut lines = vec![
                labelled("Title", &seen.title),
                seen.when()?,
                labelled("Calendar", &seen.calendar_name),
            ];
            if deletion.all {
                lines.push(WHOLE_SERIES.to_owned());
            }
            if deletion.notify {
                let others = seen.others();
                if others.is_empty() {
                    lines.push("Guests will be notified.".to_owned());
                }
                each(
                    &mut lines,
                    "Guests, who will each be emailed that it is cancelled:",
                    &others,
                );
            } else if deletion.everyone {
                // The calendar is named on its own line above, and not in Email's sentence.
                lines.push(
                    "You don't organize this event. It will be removed for everyone on that calendar."
                        .to_owned(),
                );
            } else if !deletion.mine {
                lines.push("It will be removed from your calendar.".to_owned());
            }
            (
                "Delete this event?".to_owned(),
                lines,
                None,
                "Delete",
                Tone::Danger,
            )
        }
    };
    let (status, undecided) = standing(act, now);
    Some(ActCard {
        id: act.id.clone(),
        title,
        lines,
        body,
        status,
        buttons: if undecided {
            buttons(approve, tone)
        } else {
            Vec::new()
        },
    })
}

/// `key` as a line a later turn is given writes it. A key is made of the ids the calendar's
/// server gave the event and its calendar, and is given only when it is nothing else: ASCII
/// with no space in it. Anything else could read as words, and is not passed on.
fn key_word(key: &str) -> &str {
    if !key.is_empty() && key.chars().all(|character| character.is_ascii_graphic()) {
        key
    } else {
        "(not shown)"
    }
}

/// The words that say a proposal is for a whole series, when it is (`all`).
fn and_series(all: bool) -> &'static str {
    if all {
        " and every event of its series"
    } else {
        ""
    }
}

/// The line a turn that starts at `now` is given about `act`, when it is one of this
/// module's: what kind of proposal it was, the key and day of its event, and where it stands,
/// like `Proposed: delete the event with key … on 2026-11-19 (waiting)`.
///
/// It is fed to the model as Email's own record, so it holds nothing anyone else wrote: no
/// title, no place, no description, no name, no address of a guest, and not the note of an
/// act that failed. The event is named by its key and its day, which the read tools take. It
/// says `sent to the calendar` only of an act whose record says it was handed over
/// ([`handed_over`]). Of one whose press is under way at `now` ([`under_way`]) it says that
/// it is being carried out and that how it ends isn't known yet, so that a later turn neither
/// reports it done nor proposes it again. Of any other that was approved and never said how
/// it ended, it says that it may not have finished: so of one still noted as under way when
/// [`YES_SHOWS`] has passed since its yes, which nothing will carry out any more.
pub(crate) fn told(act: &Act, now: Timestamp) -> Option<String> {
    let event = |at: &At, all: bool| {
        format!(
            "the event with key {} on {}{}",
            key_word(&at.key),
            ymd(at.day),
            and_series(all)
        )
    };
    let what = match proposal(act)? {
        Proposal::Answer(answer) => format!(
            "answer {} to {}",
            answer_word(answer.status),
            event(&answer.at, answer.all)
        ),
        Proposal::Create(made) => format!(
            "create an event starting {} with {}",
            local(&made.start)?.strftime("%Y-%m-%dT%H:%M"),
            guests_counted(made.guests.len())
        ),
        Proposal::Change(edit) => format!("change {}", event(&edit.at, edit.all)),
        Proposal::Delete(deletion) => format!("delete {}", event(&deletion.at, deletion.all)),
    };
    let became = match act.state {
        ActState::Proposed => "waiting",
        ActState::Approved if handed_over(act) => "sent to the calendar",
        ActState::Approved if under_way(act, now).is_some() => {
            "being carried out, its outcome isn't known yet"
        }
        ActState::Approved | ActState::Doing => "may not have finished",
        ActState::Declined => "declined",
        ActState::Failed => "failed, nothing was changed",
        ActState::Done => "done",
        ActState::Undone => "undone",
    };
    Some(format!("Proposed: {what} ({became})"))
}
