//! Where the recorder finds the meeting under way: each signed-in account's own calendars, read
//! from its store when a recording starts.

use std::collections::BTreeMap;
use std::sync::Arc;

use exo_store::{AccountCalendar, Store, StoredEvent};
use jiff::{Timestamp, ToSpan, tz::TimeZone};
use tokio::runtime::Runtime;

use super::{Source, pick};
use crate::account::{Account, block_on_runtime};
use crate::calendar::event::{Event, conference_of, video_uri_of};

/// `account`'s events, for the recorder. It keeps a handle on the account's store and nothing of
/// its page, so it can be asked with Exo's window hidden. The account is named by its address,
/// which is what an event's details look its recordings up by.
pub(crate) fn of(account: &Account) -> Source {
    let store = account.loader().store;
    let runtime = Arc::clone(account.runtime());
    let email = account.email().to_owned();
    Source {
        account: email.clone(),
        events: Arc::new(move |now| events(&store, &runtime, &email, now)),
    }
}

/// The events on the account's own calendars from the day before `now` to the day after it, in
/// the system's time zone. Events that can't be read are none, and the recording isn't linked.
fn events(store: &Store, runtime: &Runtime, email: &str, now: Timestamp) -> Vec<pick::Candidate> {
    let tz = TimeZone::system();
    let today = now.to_zoned(tz.clone()).date();
    let days = today.saturating_sub(1.day())..today.saturating_add(2.days());
    let read = block_on_runtime(runtime, async {
        let own: Vec<AccountCalendar> = store
            .calendars()
            .await?
            .into_iter()
            .filter(|listed| listed.calendar.primary)
            .collect();
        let ids: Vec<String> = own
            .iter()
            .map(|listed| listed.calendar.id.clone())
            .collect();
        let events = store.events(&ids, days, &tz).await?;
        Ok::<_, exo_store::Error>((own, events))
    });
    let (own, events) = match read {
        Ok(read) => read,
        Err(error) => {
            log::warn!("reading the events a recording might belong to: {error}");
            return Vec::new();
        }
    };
    let lists: BTreeMap<&str, &AccountCalendar> = own
        .iter()
        .map(|listed| (listed.calendar.id.as_str(), listed))
        .collect();
    events
        .iter()
        .filter_map(|stored| {
            // Me on another account's calendar is that account, as the calendar has it.
            let list = lists.get(stored.calendar_id.as_str()).copied();
            let me = list.map_or(email, |listed| listed.email.as_str());
            candidate(stored, list, email, me, &tz)
        })
        .collect()
}

/// `stored` as an event a recording might belong to. Its key is the one the calendar's own
/// [`Event`] has, which is what the event's details look its recordings up by.
fn candidate(
    stored: &StoredEvent,
    list: Option<&AccountCalendar>,
    account: &str,
    me: &str,
    tz: &TimeZone,
) -> Option<pick::Candidate> {
    // The colours don't matter here, so none are given.
    let shown = Event::new(
        stored,
        list.map(|listed| &listed.calendar),
        &BTreeMap::new(),
        me,
        tz,
    )?;
    let event = &stored.event;
    // An event on my own calendar that names no organiser and no guests is mine.
    let organizer =
        event.is_me_organizer(me) || (event.organizer.is_none() && event.attendees.is_empty());
    Some(pick::Candidate {
        account: account.to_owned(),
        key: shown.key,
        // The summary itself: a recording of an untitled event is called `Recording`.
        title: event.summary.clone().unwrap_or_default().trim().to_owned(),
        start: shown.start.timestamp(),
        end: shown.end.timestamp(),
        all_day: shown.all_day,
        organizer,
        rsvp: shown.rsvp.map(|rsvp| match rsvp {
            crate::calendar::Rsvp::Accepted => pick::Rsvp::Accepted,
            crate::calendar::Rsvp::Tentative => pick::Rsvp::Tentative,
            crate::calendar::Rsvp::NeedsAction => pick::Rsvp::NeedsAction,
            crate::calendar::Rsvp::Declined => pick::Rsvp::Declined,
        }),
        has_link: video_uri_of(event).is_some() || conference_of(event, me).is_some(),
    })
}
