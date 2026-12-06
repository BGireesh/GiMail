//! The calendar tools: `list_events`, `read_event` and `free_time`.
//!
//! Each reads the stored events of the calendars the user has shown and returns small JSON with
//! a ready `cite` for every event. An event's key is the one the calendar itself gives it
//! ([`crate::calendar::event_key`]), and its day is the day it starts on in the account's zone,
//! so a card and a link made from the cite find it again. Nothing is fetched: days the calendar
//! never loaded come back empty.
//!
//! [`busy_spans`] and [`free_slots`] are the arithmetic `free_time` answers with.

use std::collections::{BTreeMap, HashMap};

use exo_ai::agent::ToolSpec;
use exo_store::{
    AccessRole, Calendar, EventPerson, EventStatus, EventType, RsvpStatus, ShowAs, StoredEvent,
};
use jiff::civil::{Date, Time, time};
use jiff::tz::TimeZone;
use jiff::{Span, ToSpan, Unit, Zoned};
use serde_json::{Value, json};

use super::{
    Args, Found, MAX_BODY, Outcome, Toolbox, clean, count, cut, fit_list, one_line, rfc3339,
    schema, store_failed,
};
use crate::calendar::event::Event;

/// The most events `list_events` gives, guests `read_event` gives, and slots `free_time` gives.
const MOST: usize = 100;
/// What `read_event` says of a key the day doesn't have.
const NO_EVENT: &str = "No event with that key is stored on that day. List the day's events first.";
/// What a date too far off to read a day from is answered with.
const NO_SUCH_DAY: &str = "That date is too far off to read.";
/// The note on a calendar tool's result when no calendar is shown.
const NO_CALENDARS: &str = "No calendar is shown in Email, so there was nothing to read.";
/// What `free_time` says it counted as busy.
const COUNTED: &str = "your own calendars; declined and free events left out";

/// The calendar tools, as a run lists them.
pub(super) fn specs() -> Vec<ToolSpec> {
    vec![
        ToolSpec {
            name: "list_events",
            description: "Lists the events on the user's shown calendars from one day to another, the last day included and at most 31 days, in order of start, each with a `cite` to copy when naming it. \
Times are in the account's time zone (`timezone`). An all-day event gives dates, its last day included. `truncated` says there were more than 100. Only days the calendar has loaded are stored, so a far-off range may come back empty."
                .to_owned(),
            schema: schema(
                json!({
                    "from": { "type": "string", "description": "The first day, as YYYY-MM-DD." },
                    "to": { "type": "string", "description": "The last day, as YYYY-MM-DD." },
                    "query": { "type": "string", "description": "Only events whose title, location or guests hold every one of these words." },
                }),
                &["from", "to"],
            ),
        },
        ToolSpec {
            name: "read_event",
            description: "Reads one event by the `key` and the day list_events gave it (the date in its `cite`): its location, description as text, organizer, guests with their answers, meeting link and whether it repeats."
                .to_owned(),
            schema: schema(
                json!({
                    "key": { "type": "string", "description": "The event's `key`, exactly as list_events gave it." },
                    "day": { "type": "string", "description": "The day the event starts on, as YYYY-MM-DD." },
                }),
                &["key", "day"],
            ),
        },
        ToolSpec {
            name: "free_time",
            description: "Finds when the user is free from one day to another, the last day included and at most 14 days, within the working hours given, from the stored events of the user's own calendars. \
Events the user declined, cancelled events and events marked free don't count as busy. Time already past isn't offered. Each slot has its `start`, `end` and length in `minutes`."
                .to_owned(),
            schema: schema(
                json!({
                    "from": { "type": "string", "description": "The first day, as YYYY-MM-DD." },
                    "to": { "type": "string", "description": "The last day, as YYYY-MM-DD." },
                    "min_minutes": { "type": "integer", "minimum": 5, "maximum": 720, "description": "The shortest slot worth giving, in minutes. 30 when left out." },
                    "day_start": { "type": "string", "description": "When the day starts, as HH:MM. 09:00 when left out." },
                    "day_end": { "type": "string", "description": "When the day ends, as HH:MM. 18:00 when left out." },
                }),
                &["from", "to"],
            ),
        },
    ]
}

/// The account's calendars by id, as last listed. None when they were never listed.
async fn known_calendars(toolbox: &Toolbox) -> Result<HashMap<String, Calendar>, String> {
    Ok(toolbox
        .store()
        .calendars()
        .await
        .map_err(store_failed)?
        .into_iter()
        .map(|listed| (listed.calendar.id.clone(), listed.calendar))
        .collect())
}

/// The stored events of `calendars` from `from` to `to`, the last day included.
async fn stored_events(
    toolbox: &Toolbox,
    calendars: &[String],
    from: Date,
    to: Date,
) -> Result<Vec<StoredEvent>, String> {
    let end = to.tomorrow().map_err(|_| NO_SUCH_DAY.to_owned())?;
    toolbox
        .store()
        .events(calendars, from..end, toolbox.zone())
        .await
        .map_err(store_failed)
}

/// `stored` as the calendar shows it, which is where its key and title come from.
fn shown(
    toolbox: &Toolbox,
    stored: &StoredEvent,
    known: &HashMap<String, Calendar>,
) -> Option<Event> {
    Event::new(
        stored,
        known.get(&stored.calendar_id),
        &BTreeMap::new(),
        toolbox.me(),
        toolbox.zone(),
    )
}

/// The guests of `stored`: its attendees that are people, not rooms.
fn guests(stored: &StoredEvent) -> impl Iterator<Item = &exo_store::EventAttendee> {
    stored
        .event
        .attendees
        .iter()
        .filter(|attendee| !attendee.resource)
}

/// An event as a result gives it: `stored`, which the calendar shows as `event`.
fn listed(
    toolbox: &Toolbox,
    stored: &StoredEvent,
    event: &Event,
    known: &HashMap<String, Calendar>,
) -> Value {
    let day = event.start.date();
    let (start, end) = if event.all_day {
        // An all-day event ends at the start of the day after its last.
        let last = event
            .end
            .date()
            .yesterday()
            .map_or(day, |last| last.max(day));
        (
            day.strftime("%Y-%m-%d").to_string(),
            last.strftime("%Y-%m-%d").to_string(),
        )
    } else {
        (rfc3339(&event.start), rfc3339(&event.end))
    };
    let calendar = known
        .get(&stored.calendar_id)
        .map_or(stored.calendar_id.as_str(), Calendar::display_name);
    json!({
        "key": event.key,
        "cite": format!("[[event:{}:{}]]", day.strftime("%Y-%m-%d"), event.key),
        "title": one_line(&event.title, 300),
        "start": start,
        "end": end,
        "all_day": event.all_day,
        "calendar": one_line(calendar, 200),
        "guests": guests(stored).count(),
        "my_rsvp": stored.event.my_rsvp(toolbox.me()).map(RsvpStatus::as_google),
        "has_meeting_link": meeting_link(stored).is_some(),
    })
}

/// The link to join `stored`'s meeting, when it has one.
fn meeting_link(stored: &StoredEvent) -> Option<&str> {
    stored
        .event
        .conference
        .as_ref()
        .and_then(|conference| conference.join_url.as_deref())
}

/// Whether `stored`, shown as `event`, holds every one of `words` (lower case) in its title,
/// its location or its guests.
fn holds(stored: &StoredEvent, event: &Event, words: &[String]) -> bool {
    let mut text = event.title.to_lowercase();
    for part in stored
        .event
        .location
        .iter()
        .chain(guests(stored).flat_map(|guest| guest.display_name.iter().chain(&guest.email)))
    {
        text.push('\n');
        text.push_str(&part.to_lowercase());
    }
    words.iter().all(|word| text.contains(word.as_str()))
}

/// `list_events`: the events of the shown calendars on a range of days.
pub(super) async fn list_events(toolbox: &Toolbox, arguments: &Value) -> Outcome {
    let args = Args::read(arguments, &["from", "to", "query"])?;
    let (from, to) = args.days(31)?;
    let words: Vec<String> = args
        .optional_text("query")?
        .map(|query| query.split_whitespace().map(str::to_lowercase).collect())
        .unwrap_or_default();
    let calendars = toolbox.calendars();
    let known = known_calendars(toolbox).await?;
    let stored = stored_events(toolbox, &calendars, from, to).await?;
    let mut events: Vec<Value> = stored
        .iter()
        .filter(|stored| stored.event.status != EventStatus::Cancelled)
        .filter_map(|stored| Some((stored, shown(toolbox, stored, &known)?)))
        .filter(|(stored, event)| holds(stored, event, &words))
        .map(|(stored, event)| listed(toolbox, stored, &event, &known))
        .collect();
    let mut truncated = events.len() > MOST;
    events.truncate(MOST);
    let mut data = json!({
        "events": events,
        "truncated": truncated,
        "timezone": zone_name(toolbox.zone()),
    });
    if calendars.is_empty() {
        data["note"] = json!(NO_CALENDARS);
    }
    if fit_list(&mut data, "events") {
        truncated = true;
        data["truncated"] = json!(true);
    }
    let found = data["events"].as_array().map_or(0, Vec::len);
    Ok(Found {
        data,
        summary: count(found, "event"),
        cut_short: truncated,
    })
}

/// What the results call `zone`.
fn zone_name(zone: &TimeZone) -> &str {
    zone.iana_name().unwrap_or("the account's time zone")
}

/// `person` as a header writes them: `Priya Nair <priya@northwind-supply.com>`, or whichever
/// of the two there is.
fn organizer(person: &EventPerson) -> Option<String> {
    let name = person
        .display_name
        .as_deref()
        .filter(|name| !name.trim().is_empty())
        .map(|name| one_line(name, 100));
    match (name, person.email.as_deref()) {
        (Some(name), Some(email)) => Some(format!("{name} <{email}>")),
        (Some(name), None) => Some(name),
        (None, Some(email)) => Some(email.to_owned()),
        (None, None) => None,
    }
}

/// `read_event`: one event with its details, found by its key among its day's events.
pub(super) async fn read_event(toolbox: &Toolbox, arguments: &Value) -> Outcome {
    let args = Args::read(arguments, &["key", "day"])?;
    let key = args.text("key")?;
    let day = args.date("day")?;
    let known = known_calendars(toolbox).await?;
    let stored = stored_events(toolbox, &toolbox.calendars(), day, day).await?;
    let Some((stored, event)) = stored
        .iter()
        .filter(|stored| stored.event.status != EventStatus::Cancelled)
        .filter_map(|stored| Some((stored, shown(toolbox, stored, &known)?)))
        .find(|(_, event)| event.key == key)
    else {
        return Err(NO_EVENT.to_owned());
    };

    let mut data = listed(toolbox, stored, &event, &known);
    // The description as the event's details show it, a line of text for each of its lines.
    let description = stored.event.description.as_deref().map(|description| {
        crate::calendar::description::lines(description)
            .iter()
            .map(|line| {
                line.runs
                    .iter()
                    .map(|run| run.text.as_str())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    });
    let description = clean(description.as_deref().unwrap_or_default());
    let (description, description_truncated) = cut(description.trim(), MAX_BODY);
    let everyone: Vec<Value> = guests(stored)
        .map(|guest| {
            json!({
                "name": guest.display_name.as_deref().map(|name| one_line(name, 100)),
                "email": guest.email,
                "rsvp": guest.response_status.as_google(),
            })
        })
        .collect();
    let guests_omitted = everyone.len().saturating_sub(MOST);
    let everyone: Vec<Value> = everyone.into_iter().take(MOST).collect();
    data["location"] = json!(
        stored
            .event
            .location
            .as_deref()
            .map(|location| one_line(location, 500))
    );
    data["description"] = json!(description);
    data["description_truncated"] = json!(description_truncated);
    data["organizer"] = json!(stored.event.organizer.as_ref().and_then(organizer));
    data["guests"] = json!(everyone);
    data["guests_omitted"] = json!(guests_omitted);
    data["meeting_link"] = json!(meeting_link(stored).map(|link| one_line(link, 500)));
    data["repeats"] = json!(stored.event.is_recurring());
    let guests_cut = fit_list(&mut data, "guests");
    Ok(Found {
        data,
        summary: count(1, "event"),
        cut_short: description_truncated || guests_omitted > 0 || guests_cut,
    })
}

/// When the user is busy with `events`, as they see the events in `zone`. An event the user
/// (`me`) declined isn't busy time, and neither is a cancelled one, one marked free, a working
/// location or a birthday.
pub(super) fn busy_spans(events: &[StoredEvent], me: &str, zone: &TimeZone) -> Vec<(Zoned, Zoned)> {
    events
        .iter()
        .filter(|stored| {
            let event = &stored.event;
            event.status != EventStatus::Cancelled
                && event.show_as != ShowAs::Free
                && event.my_rsvp(me) != Some(RsvpStatus::Declined)
                && !matches!(
                    event.event_type,
                    EventType::WorkingLocation | EventType::Birthday
                )
        })
        .filter_map(|stored| {
            let start = stored.event.start.as_ref()?.zoned(zone)?;
            let end = stored.event.end.as_ref()?.zoned(zone)?;
            (end > start).then_some((start, end))
        })
        .collect()
}

/// The free time on each day from `from` to `to`, the last included, between the times `day`
/// starts and ends at in `zone`, with `busy` taken out. A slot shorter than `min` isn't given.
pub(crate) fn free_slots(
    busy: &[(Zoned, Zoned)],
    from: Date,
    to: Date,
    day: (Time, Time),
    min: Span,
    zone: &TimeZone,
) -> Vec<(Zoned, Zoned)> {
    let least = min
        .total(Unit::Minute)
        .map_or(0, |minutes| minutes.ceil() as i64);
    let mut busy: Vec<&(Zoned, Zoned)> = busy.iter().collect();
    busy.sort_by_key(|(start, _)| start.timestamp());
    let mut free = Vec::new();
    let mut keep = |start: &Zoned, end: &Zoned| {
        let minutes = end.timestamp().duration_since(start.timestamp()).as_secs() / 60;
        if minutes >= least && end > start {
            free.push((start.clone(), end.clone()));
        }
    };
    let mut date = from;
    while date <= to {
        let hours = (
            date.to_datetime(day.0).to_zoned(zone.clone()),
            date.to_datetime(day.1).to_zoned(zone.clone()),
        );
        if let (Ok(opens), Ok(closes)) = hours
            && opens < closes
        {
            // What is free so far starts here, and each meeting moves it on.
            let mut from_here = opens;
            for (start, end) in &busy {
                if *end <= from_here {
                    continue;
                }
                if *start >= closes {
                    break;
                }
                if *start > from_here {
                    keep(&from_here, start);
                }
                from_here = end.clone();
                if from_here >= closes {
                    break;
                }
            }
            if from_here < closes {
                keep(&from_here, &closes);
            }
        }
        let Ok(next) = date.tomorrow() else {
            break;
        };
        date = next;
    }
    free
}

/// `free_time`: when the user is free on a range of days, from their own calendars.
pub(super) async fn free_time(toolbox: &Toolbox, arguments: &Value) -> Outcome {
    let args = Args::read(
        arguments,
        &["from", "to", "min_minutes", "day_start", "day_end"],
    )?;
    let (from, to) = args.days(14)?;
    let least = i64::try_from(args.number("min_minutes", 5..=720, 30)?).unwrap_or(30);
    let day_start = args.time("day_start", time(9, 0, 0, 0))?;
    let day_end = args.time("day_end", time(18, 0, 0, 0))?;
    if day_start >= day_end {
        return Err("\"day_start\" must be before \"day_end\".".to_owned());
    }

    // The user's own calendars among the ones shown. When the calendars were never listed,
    // nothing says whose each is, and all that are shown count.
    let shown = toolbox.calendars();
    let known = known_calendars(toolbox).await?;
    let own: Vec<String> = shown
        .iter()
        .filter(|id| {
            known
                .get(*id)
                .is_some_and(|calendar| calendar.access_role == AccessRole::Owner)
        })
        .cloned()
        .collect();
    let read = if own.is_empty() { shown } else { own };
    let stored = stored_events(toolbox, &read, from, to).await?;
    let zone = toolbox.zone();
    let mut busy = busy_spans(&stored, toolbox.me(), zone);
    // What has gone by isn't free.
    let now = toolbox.now().to_zoned(zone.clone());
    if let Ok(start) = from.to_zoned(zone.clone())
        && now > start
    {
        busy.push((start, now));
    }
    let free = free_slots(&busy, from, to, (day_start, day_end), least.minutes(), zone);
    let mut more = free.len() > MOST;
    let slots: Vec<Value> = free
        .iter()
        .take(MOST)
        .map(|(start, end)| {
            json!({
                "start": rfc3339(start),
                "end": rfc3339(end),
                "minutes": end.timestamp().duration_since(start.timestamp()).as_secs() / 60,
            })
        })
        .collect();
    let mut data = json!({
        "free": slots,
        "more": more,
        "timezone": zone_name(zone),
        "counted": COUNTED,
    });
    if read.is_empty() {
        data["note"] = json!(NO_CALENDARS);
    }
    if fit_list(&mut data, "free") {
        more = true;
        data["more"] = json!(true);
    }
    let found = data["free"].as_array().map_or(0, Vec::len);
    Ok(Found {
        data,
        summary: count(found, "free slot"),
        cut_short: more,
    })
}
