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
//!   what it was like when it was proposed ([`Seen`]: its title, times, guests and place).
//!   The press finds the event again and refuses when any of those has changed, so the user
//!   never says yes to one thing and gets another.
//! - What to do: the answer, the new event, the fields to change, or nothing more for a
//!   deletion.
//!
//! A card's words are Email's own or read from the payload. An event's title and place come
//! from whoever made the event, which may be a stranger who sent an invitation, so they are
//! shown as text on one line and never read as anything else.
//!
//! Nothing here is logged, and the types that hold a payload show only lengths when debugged.

use exo_ai::agent::ToolSpec;
use exo_store::{
    AccountCalendar, Act, ActState, CalendarProviderKind, EventPerson, OnlineMeetingKind,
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
use crate::agent::acts::{self, ActButton, ActCard, Kind, Press, Tone};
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
/// How many guests a card names before it says how many more there are.
const NAMED: usize = 5;
/// The longest title a later turn is told of, in characters.
const TOLD_TITLE: usize = 80;

/// What a card says of a proposal that was approved and never said how it ended.
const UNFINISHED: &str = "May not have been sent";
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
}

/// `day` as a payload and a result give a date.
fn ymd(day: Date) -> String {
    day.strftime("%Y-%m-%d").to_string()
}

/// The local date and time `text` starts with, when it is a time as [`rfc3339`] writes one.
fn local(text: &str) -> Option<DateTime> {
    text.get(..19)?.parse().ok()
}

/// When something from `start` to `end` is, as an event's card says it: `Thu, Nov 19, 2:00 PM
/// – 3:00 PM`. The two are as a payload keeps them: dates for an all-day event, else times
/// with their offset. `None` when they can't be read.
fn span(start: &str, end: &str, all_day: bool) -> Option<String> {
    if all_day {
        let day = parse_date(start)?;
        return Some(format!("{}, all day", day.strftime("%a, %b %-d")));
    }
    let (start, end) = (local(start)?, local(end)?);
    let day = |at: &DateTime| at.strftime("%a, %b %-d").to_string();
    let time = |at: &DateTime| at.strftime("%-I:%M %p").to_string();
    Some(if start.date() == end.date() {
        format!("{}, {} – {}", day(&start), time(&start), time(&end))
    } else {
        format!(
            "{}, {} – {}, {}",
            day(&start),
            time(&start),
            day(&end),
            time(&end)
        )
    })
}

/// When something that starts at `start` starts, for a line a later turn is given: `Thu, Nov
/// 19, 2:00 PM`, or the day alone for an all-day event.
fn starting(start: &str, all_day: bool) -> Option<String> {
    if all_day {
        return Some(parse_date(start)?.strftime("%a, %b %-d").to_string());
    }
    Some(local(start)?.strftime("%a, %b %-d, %-I:%M %p").to_string())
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
/// "start": …, "end": …, "all_day": false, "guests": [address, …], "location": … | null }`,
/// its times as the read tools give them.
#[derive(Clone)]
pub(crate) struct Seen {
    /// Its title, on one line.
    title: String,
    /// When it starts: a time with its offset, or a date for an all-day event.
    start: String,
    /// When it ends: a time with its offset, or an all-day event's last day.
    end: String,
    /// Whether it is an all-day event.
    all_day: bool,
    /// Its guests' addresses, in lower case and in order, the user's own among them.
    guests: Vec<String>,
    /// Where it is, on one line.
    location: Option<String>,
}

/// Shows how long each part is and none of its words.
impl std::fmt::Debug for Seen {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Seen")
            .field("title", &self.title.chars().count())
            .field("all_day", &self.all_day)
            .field("guests", &self.guests.len())
            .field(
                "location",
                &self.location.as_ref().map(|place| place.chars().count()),
            )
            .finish_non_exhaustive()
    }
}

impl Seen {
    /// What `found` is like now.
    fn of(found: &proposed::Found<'_>) -> Self {
        let event = &found.event;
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
        let mut guests: Vec<String> = found
            .stored
            .event
            .attendees
            .iter()
            .filter(|attendee| !attendee.resource)
            .filter_map(|attendee| attendee.email.as_deref())
            .map(|email| one_line(email, LONGEST_ADDRESS).to_lowercase())
            .collect();
        guests.sort();
        guests.dedup();
        Self {
            title: one_line(&event.title, MAX_TITLE),
            start,
            end,
            all_day: event.all_day,
            guests,
            location: found
                .stored
                .event
                .location
                .as_deref()
                .map(|place| one_line(place, MAX_PLACE))
                .filter(|place| !place.is_empty()),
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
        };
        seen.when().map(|_| seen)
    }

    /// Whether `now`, what the event is like now, is what this was: the same title, the same
    /// start and end as moments (whatever zone each was written in), the same guests and the
    /// same place.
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
    }

    /// When it is, as its card says it.
    fn when(&self) -> Option<String> {
        span(&self.start, &self.end, self.all_day)
    }

    /// When it starts, as a later turn is told.
    fn starts(&self) -> Option<String> {
        starting(&self.start, self.all_day)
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
}

/// Shows what [`Seen`] shows of the event, and not its key, which holds its calendar's
/// address.
impl std::fmt::Debug for At {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("At")
            .field("seen", &self.seen)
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
        }
    }

    /// What the payload `payload` keeps of its event, under `key`, `day` and `event`.
    fn read(payload: &Value) -> Option<Self> {
        Some(Self {
            key: text_at(payload, "key")?,
            day: parse_date(payload.get("day")?.as_str()?)?,
            seen: Seen::read(payload.get("event")?)?,
        })
    }

    /// Whether `found`, the event as it is now, is still as the proposal's card shows it.
    pub(crate) fn still(&self, found: &proposed::Found<'_>) -> bool {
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
/// "organizer": … | null, "response": "yes" | "no" | "maybe", "all": false }`.
#[derive(Clone, Debug)]
pub(crate) struct Answer {
    /// The event.
    pub at: At,
    /// Who organizes it, as a header writes them, for the card.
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

/// A proposal to make a new event. Stored as `{ "calendar": …, "title": …, "start": …,
/// "end": …, "guests": [address, …], "location": … | null, "description": … | null,
/// "meeting": "meet" | "teams" | null }`, its times with their offsets.
#[derive(Clone)]
pub(crate) struct Creation {
    /// The id of the calendar it goes on.
    calendar: String,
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

    /// The event to make, its times in `zone`, or `None` when its times can't be read.
    pub(crate) fn event(&self, zone: &TimeZone) -> Option<NewEvent> {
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

/// A proposal to change an event. Stored as `{ "key": …, "day": …, "event": {…}, "all":
/// false, "changes": { "title": … | null, "start": … | null, "end": … | null, "location": … |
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

    /// The fields to change, the new times in `zone`, or `None` when they can't be read.
    pub(crate) fn changes(&self, zone: &TimeZone) -> Option<Changes> {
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

/// A proposal to delete an event. Stored as `{ "key": …, "day": …, "event": {…}, "all":
/// false, "mine": true, "notify": true }`.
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
}

impl Deletion {
    /// As a payload keeps it.
    fn json(&self) -> Value {
        json!({
            "key": self.at.key,
            "day": ymd(self.at.day),
            "event": self.at.seen.json(),
            "all": self.all,
            "mine": self.mine,
            "notify": self.notify,
        })
    }

    /// What `payload` keeps, or `None` when it isn't of this shape.
    fn read(payload: &Value) -> Option<Self> {
        Some(Self {
            at: At::read(payload)?,
            all: payload.get("all")?.as_bool()?,
            mine: payload.get("mine")?.as_bool()?,
            notify: payload.get("notify")?.as_bool()?,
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
    let at = At::of(&found, key, day);
    then(&found, at)
}

/// `person` as a header writes them: `Jordan Blake <jordan@calloway-freight.com>`, or
/// whichever of the two there is.
fn organizer(person: &EventPerson) -> Option<String> {
    let name = person
        .display_name
        .as_deref()
        .map(|name| one_line(name, 100))
        .filter(|name| !name.is_empty());
    let email = person
        .email
        .as_deref()
        .map(|email| one_line(email, LONGEST_ADDRESS))
        .filter(|email| !email.is_empty());
    match (name, email) {
        (Some(name), Some(email)) => Some(format!("{name} <{email}>")),
        (Some(one), None) | (None, Some(one)) => Some(one),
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
    let answer = with_event(toolbox, &args, |found, at| {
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

    let made = Creation {
        calendar,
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

    let edit = with_event(toolbox, &args, |found, at| {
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
    let act = acts::record(toolbox, Kind::EventChange, ActState::Proposed, edit.json()).await?;
    Ok(recorded(&act, "Proposed changing the event."))
}

/// `propose_event_delete`: proposes deleting an event.
async fn propose_event_delete(toolbox: &Toolbox, arguments: &Value) -> Outcome {
    let args = Args::read(arguments, &["event_key", "day", "all"])?;
    let all = args.flag("all", false)?;
    let deletion = with_event(toolbox, &args, |found, at| {
        if !found.can_delete() {
            return Err(READ_ONLY.to_owned());
        }
        if all && !found.repeats() {
            return Err(proposed::NOT_A_SERIES.to_owned());
        }
        Ok(Deletion {
            at,
            all,
            mine: found.mine(),
            notify: found.delete_tells_guests(),
        })
    })
    .await?;
    let act = acts::record(
        toolbox,
        Kind::EventDelete,
        ActState::Proposed,
        deletion.json(),
    )
    .await?;
    Ok(recorded(&act, "Proposed deleting the event."))
}

/// `addresses` as a card's line names them: the first [`NAMED`], then how many more.
fn named(addresses: &[String]) -> String {
    let shown: Vec<String> = addresses
        .iter()
        .take(NAMED)
        .map(|address| one_line(address, LONGEST_ADDRESS))
        .collect();
    let more = addresses.len().saturating_sub(NAMED);
    if more == 0 {
        shown.join(", ")
    } else {
        format!("{} and {more} more", shown.join(", "))
    }
}

/// `count` guests in words: `1 guest`, `4 guests`.
fn guests_counted(count: usize) -> String {
    if count == 1 {
        "1 guest".to_owned()
    } else {
        format!("{count} guests")
    }
}

/// Where a proposal stands, as its card says it, and whether it still has its buttons: only
/// one the user hasn't decided has them.
fn standing(act: &Act) -> (Option<String>, bool) {
    let note = act.note.clone().filter(|note| !note.trim().is_empty());
    match act.state {
        ActState::Proposed => (None, true),
        ActState::Approved => (Some(note.unwrap_or_else(|| UNFINISHED.to_owned())), false),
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

/// The card of `act`, when it is one of this module's and its payload can be read: what is
/// proposed as a question, the event and what would change, and the two buttons for as long as
/// the user hasn't decided. After that it says where the proposal stands and has no button.
pub(crate) fn card(act: &Act) -> Option<ActCard> {
    let (title, lines, body, approve, tone) = match proposal(act)? {
        Proposal::Answer(answer) => {
            let word = answer_word(answer.status);
            let seen = &answer.at.seen;
            let mut lines = vec![seen.title.clone(), seen.when()?];
            if let Some(organizer) = &answer.organizer {
                lines.push(format!("Organizer: {}", organizer.0));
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
                one_line(&made.title, MAX_TITLE),
                span(&made.start, &made.end, false)?,
            ];
            if !made.guests.is_empty() {
                lines.push(format!("Guests: {}", named(&made.guests)));
            }
            if let Some(place) = &made.location {
                lines.push(format!("Where: {}", one_line(place, MAX_PLACE)));
            }
            if made.meeting.is_some() {
                lines.push("With a meeting link".to_owned());
            }
            if !made.guests.is_empty() {
                lines.push("Guests will be emailed an invitation.".to_owned());
            }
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
            let title = match &edit.title {
                Some(title) => format!("Title: {} → {}", seen.title, one_line(title, MAX_TITLE)),
                None => seen.title.clone(),
            };
            let when = match &edit.when {
                Some((start, end)) => format!("When: {was} → {}", span(start, end, false)?),
                None => was,
            };
            let mut lines = vec![title, when];
            if let Some(place) = &edit.location {
                let place = one_line(place, MAX_PLACE);
                lines.push(match &seen.location {
                    Some(was) => format!("Where: {was} → {place}"),
                    None => format!("Where: {place}"),
                });
            }
            if edit.description.is_some() {
                lines.push("New description:".to_owned());
            }
            if !edit.add.is_empty() {
                lines.push(format!("Add guests: {}", named(&edit.add)));
            }
            if !edit.remove.is_empty() {
                lines.push(format!("Remove guests: {}", named(&edit.remove)));
            }
            if edit.all {
                lines.push(WHOLE_SERIES.to_owned());
            }
            if edit.notify {
                lines.push("Guests will be notified.".to_owned());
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
            let mut lines = vec![seen.title.clone(), seen.when()?];
            if !seen.guests.is_empty() {
                lines.push(guests_counted(seen.guests.len()));
            }
            if deletion.all {
                lines.push(WHOLE_SERIES.to_owned());
            }
            if deletion.notify {
                lines.push("Guests will be notified.".to_owned());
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
    let (status, undecided) = standing(act);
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

/// `title` between quotation marks for a line a later turn is given: on one line, cut short,
/// and without the marks that would end the quotation early. An event's title is whatever its
/// organizer wrote, so the line gives it as a title and nothing more.
fn quoted(title: &str) -> String {
    let inner: String = one_line(title, TOLD_TITLE)
        .chars()
        .map(|character| match character {
            '“' | '”' | '"' => '\'',
            other => other,
        })
        .collect();
    format!("“{inner}”")
}

/// The words that say a proposal is for a whole series, when it is (`all`).
fn and_series(all: bool) -> &'static str {
    if all {
        " and every event of its series"
    } else {
        ""
    }
}

/// The line a later turn is given about `act`, when it is one of this module's: what was
/// proposed and what became of it, like `Proposed: create the event “Lease walkthrough” on
/// Thu, Nov 19, 2:00 PM (waiting)`.
pub(crate) fn told(act: &Act) -> Option<String> {
    let what = match proposal(act)? {
        Proposal::Answer(answer) => {
            let seen = &answer.at.seen;
            format!(
                "answer {} to {} on {}{}",
                answer_word(answer.status),
                quoted(&seen.title),
                seen.starts()?,
                and_series(answer.all)
            )
        }
        Proposal::Create(made) => format!(
            "create the event {} on {}",
            quoted(&made.title),
            starting(&made.start, false)?
        ),
        Proposal::Change(edit) => {
            let seen = &edit.at.seen;
            format!(
                "change the event {} on {}{}",
                quoted(&seen.title),
                seen.starts()?,
                and_series(edit.all)
            )
        }
        Proposal::Delete(deletion) => {
            let seen = &deletion.at.seen;
            format!(
                "delete the event {} on {}{}",
                quoted(&seen.title),
                seen.starts()?,
                and_series(deletion.all)
            )
        }
    };
    let note = act.note.as_deref().filter(|note| !note.trim().is_empty());
    let became = match act.state {
        ActState::Proposed => "waiting".to_owned(),
        ActState::Approved if note.is_some() => "sent to the calendar".to_owned(),
        ActState::Approved => "may not have been sent".to_owned(),
        ActState::Declined => "declined".to_owned(),
        ActState::Failed => {
            note.map_or_else(|| "failed".to_owned(), |why| format!("failed: {why}"))
        }
        ActState::Doing | ActState::Done | ActState::Undone => "done".to_owned(),
    };
    Some(format!("Proposed: {what} ({became})"))
}
