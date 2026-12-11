//! Calendar changes made from data, without the event form or an event's details being up.
//!
//! The agent proposes a change to the calendar on a card, and the change is made when the user
//! presses the card's button, which may be days later and after a relaunch. Nothing is on
//! screen to read the change from then, so it is made from what the proposal recorded and from
//! the store's events:
//!
//! - [`find`] finds a stored event again by its key among a day's events, and says what the
//!   user may do with it by the rules its details go by ([`Found`]).
//! - [`plan`] works out an edit from the fields to change ([`Changes`]), and refuses one the
//!   form would refuse.
//! - [`new_event_home`] picks the calendar a new event goes on, as a new event's form does.
//! - The `calendar_*_proposed` functions of [`crate::Mail`] queue the change with the
//!   account's calendar, building it with the same code as the form's Save, the details'
//!   answer bar and the details' Delete.
//!
//! A change made here goes at once, with no Undo and no toast: the user has already said yes
//! on the card. One the calendar's server refuses is reported as every refused change is.
//!
//! Nothing here is logged: a title, a guest and a description are the user's own.

use std::collections::BTreeMap;

use exo_store::{
    AccountCalendar, Calendar, CalendarChange, CalendarProviderKind, EventStatus,
    OnlineMeetingKind, RsvpStatus, StoredEvent,
};
use jiff::{Zoned, tz::TimeZone};

use super::{
    calendars::list_order,
    event::Event,
    form::{Field, Guest, Meeting, Values},
    patch::{about_of_text, values_of},
    save::{Scope, Target, delete_change, delete_has_guests, edit_has_guests, keeps_its_day},
};

/// The most guests an event made or changed from data may have.
pub(crate) const MAX_GUESTS: usize = 60;

/// Why an event that is still on its way to the calendar can't be changed from data.
pub(crate) const NOT_SAVED_YET: &str =
    "That event is still being saved to the calendar. Try again in a moment.";
/// Why an event the user doesn't organize, or on a calendar they can't write to, can't be
/// changed.
pub(crate) const NOT_THEIRS: &str =
    "The user can't change that event: someone else organizes it, or its calendar is read only.";
/// Why `all` is refused for an event that isn't one of a series.
pub(crate) const NOT_A_SERIES: &str =
    "That event doesn't repeat, so there is no series to change. Leave `all` out.";
/// Why an all-day event's time can't be changed from data.
pub(crate) const ALL_DAY: &str =
    "Changing when an all-day event is isn't available here; open it in the calendar.";
/// Why a guest who isn't on the event can't be taken off it.
pub(crate) const NOT_A_GUEST: &str =
    "One of `remove_guests` isn't a guest of that event. Read the event for its guests.";
/// Why an event can't be given more guests than [`MAX_GUESTS`].
pub(crate) const TOO_MANY_GUESTS: &str = "An event may have at most 60 guests here.";
/// Why an edit that would leave the event as it is is refused.
pub(crate) const NOTHING_CHANGES: &str =
    "The event is already like that, so there is nothing to change.";
/// Why an event on a calendar of another account than the chat's can't be changed from data.
pub(crate) const NOT_THIS_ACCOUNT: &str =
    "That event is on a calendar of another account, which can't be changed from this chat.";
/// Why a whole series can't be moved to another day.
pub(crate) const SERIES_DAY: &str =
    "Changing a whole series isn't available here; open it in the calendar.";

/// A stored event found again by its key: what the store has, how the calendar shows it, and
/// whose it is.
pub(crate) struct Found<'a> {
    /// The event as the store has it, an instance for one of a series, with its calendar.
    pub stored: &'a StoredEvent,
    /// The event as the calendar shows it: its title, its times in the zone it was asked for
    /// in, and what the user answered.
    pub event: Event,
    /// Who the user is on the event's calendar: the address of the account it is read through.
    pub me: String,
    /// The event's calendar, when the account's list has it.
    pub calendar: Option<&'a Calendar>,
    /// Whether the event's calendar is one of the mail account's own, and not one of another
    /// calendar account linked to it. A calendar no list has isn't known to be.
    pub own: bool,
}

impl Found<'_> {
    /// Whether the user can write to the event's calendar. A calendar no list has can't be
    /// told to be writable, so it isn't taken to be.
    fn writable(&self) -> bool {
        self.calendar.is_some_and(Calendar::is_writable)
    }

    /// Whether the user can answer the event, as its details' answer bar decides: they are
    /// invited to it, on a calendar they can write to.
    pub(crate) fn can_answer(&self) -> bool {
        self.writable() && self.event.rsvp.is_some() && self.event.id.is_some()
    }

    /// Whether the user can change the event, as its details' `Edit` decides: they organize
    /// it, on a calendar they can write to.
    pub(crate) fn can_change(&self) -> bool {
        self.event.editable && self.event.id.is_some()
    }

    /// Whether the user can delete the event, as its details' `Delete` decides: it is on a
    /// calendar they can write to.
    pub(crate) fn can_delete(&self) -> bool {
        self.writable() && self.event.id.is_some()
    }

    /// Whether the event is one of a series, so that a change can be to all of them.
    pub(crate) fn repeats(&self) -> bool {
        self.stored.event.recurring_event_id.is_some()
    }

    /// Whether the user organizes the event.
    pub(crate) fn mine(&self) -> bool {
        self.stored.event.is_me_organizer(&self.me)
    }

    /// The name the user knows the event's calendar by, or its id when no list has it.
    pub(crate) fn calendar_name(&self) -> &str {
        self.calendar
            .map_or(self.stored.calendar_id.as_str(), Calendar::display_name)
    }

    /// Whether deleting the event takes it from everyone who sees its calendar and not only
    /// from the user: they don't organize it, and it isn't on their own primary calendar,
    /// where an event someone else organizes is their own copy of it. On a shared or team
    /// calendar there is one event, and deleting it deletes it for all.
    pub(crate) fn delete_is_for_everyone(&self) -> bool {
        let own_primary = self.own && self.calendar.is_some_and(|calendar| calendar.primary);
        !self.mine() && !own_primary
    }

    /// Whether deleting the event tells its guests: the user organizes it and someone else is
    /// on it. Deleting an event the user only attends takes it off their own calendar.
    pub(crate) fn delete_tells_guests(&self) -> bool {
        delete_has_guests(&self.stored.event, &self.me, self.stored.unsynced)
    }
}

/// The event with the key `key` among `events`, which are a day's stored events, as the
/// calendar shows it in `zone`. `calendars` is the account's list of calendars and `mail` the
/// mail account's address, which is who the user is on a calendar no list has. A cancelled
/// event isn't found.
pub(crate) fn find<'a>(
    events: &'a [StoredEvent],
    calendars: &'a [AccountCalendar],
    mail: &str,
    zone: &TimeZone,
    key: &str,
) -> Option<Found<'a>> {
    events
        .iter()
        .filter(|stored| stored.event.status != EventStatus::Cancelled)
        .find_map(|stored| {
            let listed = calendars
                .iter()
                .find(|listed| listed.calendar.id == stored.calendar_id);
            let me = listed.map_or(mail, |listed| listed.email.as_str());
            let calendar = listed.map(|listed| &listed.calendar);
            let own = listed.is_some_and(|listed| is_account_of(listed, mail));
            let event = Event::new(stored, calendar, &BTreeMap::new(), me, zone)?;
            (event.key == key).then(|| Found {
                stored,
                event,
                me: me.to_owned(),
                calendar,
                own,
            })
        })
}

/// Whether the calendar `listed` is one of the account whose mail address is `mail`, and not
/// one of another calendar account linked to it. An address outside ASCII is nobody's here:
/// matching without regard to case takes some letters outside it for ASCII ones.
pub(crate) fn is_account_of(listed: &AccountCalendar, mail: &str) -> bool {
    listed.email.is_ascii() && mail.is_ascii() && listed.email.eq_ignore_ascii_case(mail)
}

/// Whether a new event can still go on the calendar `calendar`, which [`new_event_home`]
/// picked when the event was proposed: with no list of calendars it can, as it could then,
/// and with one the calendar must be on it, be one of the mail account's own (`mail`), and
/// be one the user can write to.
pub(crate) fn takes_new_events(calendars: &[AccountCalendar], mail: &str, calendar: &str) -> bool {
    calendars.is_empty()
        || calendars.iter().any(|listed| {
            listed.calendar.id == calendar
                && is_account_of(listed, mail)
                && listed.calendar.is_listable()
                && listed.calendar.is_writable()
        })
}

/// The calendar a new event goes on when nobody picks one, and the meeting link an event on it
/// can be given, if any: the first writable calendar of the mail account's own, as the week
/// view orders them, which is its primary one, as a new event's form starts with. A calendar
/// of another account linked to this one is never picked. With no list yet, or none of its
/// own to write to, it is the mail account's own calendar, as the form has it then. `mail` is
/// the mail account's address and `provider` what serves it.
pub(crate) fn new_event_home(
    calendars: &[AccountCalendar],
    mail: &str,
    provider: CalendarProviderKind,
) -> (String, Option<OnlineMeetingKind>) {
    let own = provider.account_key(mail);
    let first = calendars
        .iter()
        .filter(|listed| is_account_of(listed, mail))
        .filter(|listed| listed.calendar.is_listable() && listed.calendar.is_writable())
        .min_by_key(|listed| {
            list_order(
                &own,
                &listed.account,
                &listed.email,
                listed.calendar.primary,
                listed.calendar.display_name(),
            )
        });
    match first {
        Some(listed) => {
            let meeting = if listed.calendar.supports_meet() {
                Some(OnlineMeetingKind::GoogleMeet)
            } else if listed.calendar.supports_teams() {
                Some(OnlineMeetingKind::TeamsForBusiness)
            } else {
                None
            };
            (listed.calendar.id.clone(), meeting)
        }
        None => match provider {
            CalendarProviderKind::Microsoft => (
                "primary".to_owned(),
                Some(OnlineMeetingKind::TeamsForBusiness),
            ),
            CalendarProviderKind::Google => (mail.to_owned(), Some(OnlineMeetingKind::GoogleMeet)),
        },
    }
}

/// A new event, as data.
#[derive(Clone)]
pub(crate) struct NewEvent {
    /// The id of the calendar it goes on.
    pub calendar: String,
    /// Its title.
    pub title: String,
    /// When it starts.
    pub start: Zoned,
    /// When it ends.
    pub end: Zoned,
    /// Its guests' addresses, the user's own aside.
    pub guests: Vec<String>,
    /// Where it is. Empty for nowhere.
    pub location: String,
    /// What it is about, as plain text. Empty for nothing.
    pub description: String,
    /// The meeting link to make with it, if any.
    pub meeting: Option<OnlineMeetingKind>,
}

/// Shows how long each part is and none of its words.
impl std::fmt::Debug for NewEvent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NewEvent")
            .field("title", &self.title.chars().count())
            .field("guests", &self.guests.len())
            .field("location", &self.location.chars().count())
            .field("description", &self.description.chars().count())
            .field("meeting", &self.meeting.is_some())
            .finish_non_exhaustive()
    }
}

impl NewEvent {
    /// The event as a new event's form would hold it.
    fn values(&self) -> Values {
        Values {
            title: self.title.clone(),
            when: Some((self.start.clone(), self.end.clone())),
            all_day: false,
            guests: self.guests.iter().map(|email| guest(email)).collect(),
            location: self.location.clone(),
            about: about_of_text(&self.description),
            meeting: match self.meeting {
                Some(OnlineMeetingKind::GoogleMeet) => Meeting::NewMeet,
                Some(OnlineMeetingKind::TeamsForBusiness) => Meeting::NewTeams,
                Some(OnlineMeetingKind::SkypeForConsumer) | None => Meeting::None,
            },
            calendar: self.calendar.clone(),
            repeat: None,
        }
    }
}

/// A guest with the address `email`, as the form holds one just typed.
fn guest(email: &str) -> Guest {
    Guest {
        email: email.to_owned(),
        name: None,
        optional: false,
        response: None,
        me: false,
        organizer: false,
    }
}

/// The fields of an event to change, as data. A field that is `None`, and a list that is
/// empty, stays as it is.
#[derive(Clone, Default)]
pub(crate) struct Changes {
    /// Its new title.
    pub title: Option<String>,
    /// When it newly starts and ends.
    pub when: Option<(Zoned, Zoned)>,
    /// Where it newly is.
    pub location: Option<String>,
    /// What it is newly about, as plain text.
    pub description: Option<String>,
    /// The addresses of guests to add.
    pub add_guests: Vec<String>,
    /// The addresses of guests to take off.
    pub remove_guests: Vec<String>,
}

/// Shows which fields change and how long each is, and none of their words.
impl std::fmt::Debug for Changes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let length = |text: &Option<String>| text.as_ref().map(|text| text.chars().count());
        f.debug_struct("Changes")
            .field("title", &length(&self.title))
            .field("when", &self.when.is_some())
            .field("location", &length(&self.location))
            .field("description", &length(&self.description))
            .field("add_guests", &self.add_guests.len())
            .field("remove_guests", &self.remove_guests.len())
            .finish()
    }
}

/// An edit of an event, worked out and found to be one the form would save.
pub(crate) struct Plan {
    /// The event as the form would hold it once edited.
    values: Values,
    /// The fields that differ from the event's own.
    dirty: Vec<Field>,
    /// Whether the edit is to every event of the series.
    whole: bool,
    /// Whether the event's guests are told.
    notify: bool,
    /// The changes that change something: a field already as asked, and a guest to add who is
    /// already on it, are left out.
    pub kept: Changes,
}

impl Plan {
    /// Whether the edit tells the event's guests, which it does whenever it has any: on a
    /// Google calendar by the edit's own choice, on an Outlook one because it always does.
    pub(crate) fn tells_guests(&self) -> bool {
        self.notify
    }
}

/// The edit of `found` that makes `changes` to it, to its whole series with `whole`, or the
/// sentence that says why it can't be made: the user may not change the event, it isn't one of
/// a series, a guest to take off isn't on it, it would have too many guests, nothing would
/// change, or a series would move to another day (which the form doesn't offer either).
pub(crate) fn plan(
    found: &Found<'_>,
    changes: &Changes,
    whole: bool,
) -> Result<Plan, &'static str> {
    let source = &found.stored.event;
    if found.stored.unsynced {
        return Err(NOT_SAVED_YET);
    }
    if !found.can_change() {
        return Err(NOT_THEIRS);
    }
    if whole && !found.repeats() {
        return Err(NOT_A_SERIES);
    }
    let original = values_of(&found.event, source, &found.me);
    let mut values = original.clone();
    let mut kept = Changes::default();
    let mut dirty = Vec::new();

    if let Some(title) = changes.title.as_deref().map(str::trim)
        && !title.is_empty()
        && title != original.title.trim()
    {
        values.title = title.to_owned();
        kept.title = Some(title.to_owned());
        dirty.push(Field::Title);
    }
    if let Some((start, end)) = &changes.when {
        if original.all_day {
            return Err(ALL_DAY);
        }
        let same = original.when.as_ref().is_some_and(|(from, to)| {
            from.timestamp() == start.timestamp() && to.timestamp() == end.timestamp()
        });
        if !same {
            values.when = Some((start.clone(), end.clone()));
            kept.when = Some((start.clone(), end.clone()));
            dirty.push(Field::When);
        }
    }

    let is_me = |email: &str| email.eq_ignore_ascii_case(&found.me);
    for address in &changes.remove_guests {
        let at = values.guests.iter().position(|guest| {
            !guest.me && !is_me(&guest.email) && guest.email.eq_ignore_ascii_case(address)
        });
        let Some(at) = at else {
            return Err(NOT_A_GUEST);
        };
        kept.remove_guests.push(values.guests.remove(at).email);
    }
    for address in &changes.add_guests {
        let on_it = is_me(address)
            || values
                .guests
                .iter()
                .any(|guest| guest.email.eq_ignore_ascii_case(address));
        if !on_it {
            values.guests.push(guest(address));
            kept.add_guests.push(address.clone());
        }
    }
    let others = values
        .guests
        .iter()
        .filter(|guest| !guest.me && !is_me(&guest.email))
        .count();
    if others > MAX_GUESTS && !kept.add_guests.is_empty() {
        return Err(TOO_MANY_GUESTS);
    }
    if !kept.remove_guests.is_empty() || !kept.add_guests.is_empty() {
        dirty.push(Field::Guests);
    }

    if let Some(location) = changes.location.as_deref().map(str::trim)
        && !location.is_empty()
        && location != original.location.trim()
    {
        values.location = location.to_owned();
        kept.location = Some(location.to_owned());
        dirty.push(Field::Location);
    }
    if let Some(description) = changes.description.as_deref().map(str::trim)
        && !description.is_empty()
    {
        let about = about_of_text(description);
        if about != original.about {
            values.about = about;
            kept.description = Some(description.to_owned());
            dirty.push(Field::About);
        }
    }

    if dirty.is_empty() {
        return Err(NOTHING_CHANGES);
    }
    if whole && dirty.contains(&Field::When) && !keeps_its_day(&values, source) {
        return Err(SERIES_DAY);
    }
    let notify = edit_has_guests(&values, &dirty, source, &found.me);
    Ok(Plan {
        values,
        dirty,
        whole,
        notify,
        kept,
    })
}

impl crate::Mail {
    /// Queues the user's answer `status` to `found` (to every event of its series with `all`),
    /// as the answer bar of its details does.
    pub(crate) fn calendar_answer_proposed(
        &mut self,
        found: &Found<'_>,
        status: RsvpStatus,
        all: bool,
    ) {
        self.calendar_queue_answer(
            found.stored.calendar_id.clone(),
            found.stored.event.clone(),
            status,
            all,
        );
    }

    /// Queues the new event `new`, as a new event's form does when it is saved. Its guests
    /// are sent their invitations, as they are for any new event.
    pub(crate) fn calendar_create_proposed(&mut self, new: &NewEvent) {
        let values = new.values();
        let Some(event) = self.calendar_build_event(&values) else {
            return;
        };
        self.account.calendar().queue(CalendarChange::Create {
            calendar: values.calendar,
            event,
        });
    }

    /// Queues the edit `plan` of `found`, which it was worked out for, as the form's Save
    /// does.
    pub(crate) fn calendar_change_proposed(&mut self, found: &Found<'_>, plan: &Plan) {
        let change = self.calendar_edit_change(
            &plan.values,
            &plan.dirty,
            &found.stored.event,
            plan.whole,
            plan.notify,
        );
        self.account.calendar().queue(change);
    }

    /// Queues the deletion of `found` (of its whole series with `all`), as its details'
    /// `Delete` does. The guests of an event the user organizes are told. On an Outlook
    /// calendar that is a cancellation with no note.
    pub(crate) fn calendar_delete_proposed(&mut self, found: &Found<'_>, all: bool) {
        let target = Target {
            calendar: found.stored.calendar_id.clone(),
            event: found.stored.event.clone(),
            start: found.event.start.clone(),
        };
        let notify = found.delete_tells_guests();
        let outlook = found.stored.event.provider == CalendarProviderKind::Microsoft;
        let comment = (notify && outlook).then(String::new);
        let scope = if all { Scope::All } else { Scope::Only };
        self.account
            .calendar()
            .queue(delete_change(&target, scope, notify, comment));
    }
}

#[cfg(test)]
mod tests {
    use exo_store::{AccessRole, CalendarEvent, EventAttendee, EventPerson, EventTime};
    use jiff::civil::date;

    use super::*;

    /// The mock account's address.
    const MAYA: &str = "maya@brightmoor.co";

    /// New York's zone.
    fn new_york() -> TimeZone {
        TimeZone::get("America/New_York").expect("a zone")
    }

    /// `hour:minute` on Thursday 2026-11-19 in New York.
    fn thursday(hour: i8, minute: i8) -> Zoned {
        date(2026, 11, 19)
            .at(hour, minute, 0, 0)
            .to_zoned(new_york())
            .expect("a time")
    }

    /// The calendar `id` of the Google account `email`, with `role` on it.
    fn listed(id: &str, email: &str, role: AccessRole, primary: bool) -> AccountCalendar {
        AccountCalendar {
            account: email.to_owned(),
            email: email.to_owned(),
            provider: CalendarProviderKind::Google,
            calendar: Calendar {
                id: id.to_owned(),
                summary: id.to_owned(),
                primary,
                access_role: role,
                allowed_online_meetings: vec![OnlineMeetingKind::GoogleMeet],
                ..Calendar::default()
            },
        }
    }

    /// A guest of an event.
    fn attendee(email: &str, organizer: bool) -> EventAttendee {
        EventAttendee {
            email: Some(email.to_owned()),
            organizer,
            ..EventAttendee::default()
        }
    }

    /// A budget review on Maya's calendar on Thursday at 2, organized by `organizer`, with
    /// `guests`.
    fn review(organizer: &str, guests: &[&str]) -> StoredEvent {
        let mut attendees = vec![attendee(organizer, true)];
        attendees.extend(guests.iter().map(|guest| attendee(guest, false)));
        StoredEvent {
            calendar_id: MAYA.to_owned(),
            event: CalendarEvent {
                id: Some("4f8a1c2b9d3e7a604f8a1c2b9d3e7a60".to_owned()),
                summary: Some("Q4 budget review".to_owned()),
                location: Some("Hudson Room".to_owned()),
                description: Some("Bring the vendor quotes.".to_owned()),
                start: Some(EventTime::from_zoned(&thursday(14, 0), false)),
                end: Some(EventTime::from_zoned(&thursday(15, 0), false)),
                organizer: Some(EventPerson {
                    email: Some(organizer.to_owned()),
                    display_name: None,
                    is_self: organizer == MAYA,
                }),
                attendees,
                ..CalendarEvent::default()
            },
            unsynced: false,
        }
    }

    /// The key the calendar gives `stored`.
    fn key_of(stored: &StoredEvent) -> String {
        format!(
            "{}_{}",
            stored.calendar_id,
            stored.event.id.as_deref().expect("an id")
        )
    }

    #[test]
    fn an_event_is_found_by_its_key_with_what_the_user_may_do() {
        let calendars = [listed(MAYA, MAYA, AccessRole::Owner, true)];
        let mine = review(MAYA, &["priya@brightmoor.co", "tom@brightmoor.co"]);
        let theirs = {
            let mut event = review("jordan@calloway-freight.com", &[MAYA]);
            event.event.id = Some("0b3d77e418c2a91f0b3d77e418c2a91f".to_owned());
            event
        };
        let events = [mine.clone(), theirs.clone()];

        let found = find(&events, &calendars, MAYA, &new_york(), &key_of(&mine)).expect("found");
        assert_eq!(found.me, MAYA);
        assert!(found.mine() && found.can_change() && found.can_delete() && found.can_answer());
        assert!(found.own, "her own account's calendar");
        assert_eq!(found.calendar_name(), MAYA);
        assert!(found.delete_tells_guests());
        assert!(!found.repeats());

        let found = find(&events, &calendars, MAYA, &new_york(), &key_of(&theirs)).expect("found");
        assert!(!found.mine() && !found.can_change());
        assert!(found.can_answer() && found.can_delete());
        assert!(!found.delete_tells_guests(), "it only leaves my calendar");
        assert!(
            !found.delete_is_for_everyone(),
            "on her own primary calendar it is her copy"
        );

        // A key no event has, and an event that was cancelled.
        assert!(
            find(
                &events,
                &calendars,
                MAYA,
                &new_york(),
                "maya@brightmoor.co_"
            )
            .is_none()
        );
        let mut cancelled = mine.clone();
        cancelled.event.status = EventStatus::Cancelled;
        let key = key_of(&cancelled);
        assert!(find(&[cancelled], &calendars, MAYA, &new_york(), &key).is_none());

        // On a calendar nobody listed, nothing says the user may write to it.
        let found = find(&events, &[], MAYA, &new_york(), &key_of(&mine)).expect("found");
        assert!(!found.can_change() && !found.can_delete() && !found.can_answer());
        // And on one they can only read.
        let read_only = [listed(MAYA, MAYA, AccessRole::Reader, true)];
        let found = find(&events, &read_only, MAYA, &new_york(), &key_of(&theirs)).expect("found");
        assert!(!found.can_answer() && !found.can_delete());
    }

    #[test]
    fn an_event_of_another_linked_account_is_not_this_account_s() {
        // Maya's personal Google account is linked to her work one. Its events show in the
        // same week, and there she is whoever that account is.
        let personal = "maya.okafor@gmail.com";
        let calendars = [
            listed(MAYA, MAYA, AccessRole::Owner, true),
            listed(personal, personal, AccessRole::Owner, true),
        ];
        let mut dentist = review(personal, &["frontdesk@parkslope-dental.com"]);
        dentist.calendar_id = personal.to_owned();
        dentist.event.id = Some("9c1e55d0a7b34f629c1e55d0a7b34f62".to_owned());
        let events = [review(MAYA, &["priya@brightmoor.co"]), dentist];
        let work =
            find(&events, &calendars, MAYA, &new_york(), &key_of(&events[0])).expect("found");
        assert!(work.own);
        let other =
            find(&events, &calendars, MAYA, &new_york(), &key_of(&events[1])).expect("found");
        assert_eq!(other.me, personal);
        assert!(
            other.mine() && other.can_change() && other.can_delete(),
            "the calendar alone would let her"
        );
        assert!(!other.own, "but it is not this account's");
        // In whatever case the list writes the address.
        let shouted = [listed(MAYA, "Maya@Brightmoor.co", AccessRole::Owner, true)];
        let found = find(&events, &shouted, MAYA, &new_york(), &key_of(&events[0])).expect("found");
        assert!(found.own);
        // An address that only looks like hers is not hers: a longer one that starts or ends
        // with hers, one on a subdomain, and one with a Cyrillic letter in it.
        for lookalike in [
            "maya@brightmoor.co.evil.example",
            "x.maya@brightmoor.co",
            "maya@brightmoor.co@evil.example",
            "maya@mail.brightmoor.co",
            "maya@brightmoor.c\u{43e}",
        ] {
            let theirs = [listed(MAYA, lookalike, AccessRole::Owner, true)];
            let found =
                find(&events, &theirs, MAYA, &new_york(), &key_of(&events[0])).expect("found");
            assert!(!found.own, "{lookalike}");
            assert!(!is_account_of(&theirs[0], MAYA), "{lookalike}");
        }
        // The Kelvin sign and the long s fold to `k` and `s` when case is ignored, so an
        // address written with one is not the address written with the other.
        for (listed_as, mail) in [
            ("\u{212a}im@brightmoor.co", "kim@brightmoor.co"),
            ("\u{17f}am@brightmoor.co", "sam@brightmoor.co"),
            ("\u{17f}am@brightmoor.co", "SAM@brightmoor.co"),
        ] {
            let theirs = listed(mail, listed_as, AccessRole::Owner, true);
            assert!(!is_account_of(&theirs, mail), "{listed_as}");
            let own = listed(mail, mail, AccessRole::Owner, true);
            assert!(is_account_of(&own, mail), "{mail}");
        }
        // A calendar no list has is nobody's.
        let found = find(&events, &[], MAYA, &new_york(), &key_of(&events[0])).expect("found");
        assert!(!found.own);
    }

    #[test]
    fn deleting_on_a_shared_calendar_deletes_for_everyone() {
        let team = "c_8f3b2a1d9e7c4b6a5f01@group.calendar.google.com";
        let mut shared = listed(team, MAYA, AccessRole::Writer, false);
        shared.calendar.summary = "Brightmoor launches".to_owned();
        let calendars = [listed(MAYA, MAYA, AccessRole::Owner, true), shared];
        // Tom put the launch review on the team's calendar. Maya can write to that calendar,
        // so she can delete it, and then it is gone for the whole team.
        let mut launch = review("tom@brightmoor.co", &["priya@brightmoor.co"]);
        launch.calendar_id = team.to_owned();
        launch.event.id = Some("5d2f80c6e1a94b735d2f80c6e1a94b73".to_owned());
        // Jordan invited her to his call, which is on her own calendar as her copy.
        let invited = review("jordan@calloway-freight.com", &[MAYA]);
        // Her own event on the team's calendar.
        let mut hers = review(MAYA, &[]);
        hers.calendar_id = team.to_owned();
        hers.event.id = Some("0b3d77e418c2a91f0b3d77e418c2a91f".to_owned());
        let events = [launch, invited, hers];
        let found = |at: usize| {
            find(&events, &calendars, MAYA, &new_york(), &key_of(&events[at])).expect("found")
        };

        let launch = found(0);
        assert!(launch.own && !launch.mine() && launch.can_delete());
        assert!(!launch.delete_tells_guests(), "she is not its organizer");
        assert!(launch.delete_is_for_everyone());
        assert_eq!(launch.calendar_name(), "Brightmoor launches");
        assert!(!found(1).delete_is_for_everyone(), "her own copy");
        assert!(
            !found(2).delete_is_for_everyone(),
            "an event she organizes is hers to delete, as anywhere"
        );
    }

    #[test]
    fn a_new_event_never_goes_on_another_account_s_calendar() {
        let personal = "maya.okafor@gmail.com";
        // Her work account lists nothing she can write to, and her personal one does.
        let calendars = [
            listed(personal, personal, AccessRole::Owner, true),
            listed(
                "en.usa#holiday@group.v.calendar.google.com",
                MAYA,
                AccessRole::Reader,
                false,
            ),
        ];
        let (calendar, _) = new_event_home(&calendars, MAYA, CalendarProviderKind::Google);
        assert_eq!(calendar, MAYA, "not her personal account's calendar");
        // A proposal made for a calendar is carried out only while that calendar still takes
        // new events from this account.
        assert!(!takes_new_events(&calendars, MAYA, personal));
        assert!(!takes_new_events(
            &calendars,
            MAYA,
            "en.usa#holiday@group.v.calendar.google.com"
        ));
        assert!(
            !takes_new_events(&calendars, MAYA, MAYA),
            "it is not listed"
        );
        let mine = [listed(MAYA, MAYA, AccessRole::Owner, true)];
        assert!(takes_new_events(&mine, MAYA, MAYA));
        let read_only = [listed(MAYA, MAYA, AccessRole::Reader, true)];
        assert!(!takes_new_events(&read_only, MAYA, MAYA));
        let mut deleted = listed(MAYA, MAYA, AccessRole::Owner, true);
        deleted.calendar.deleted = true;
        assert!(!takes_new_events(&[deleted], MAYA, MAYA));
        // Before any list has come, as when it was proposed.
        assert!(takes_new_events(&[], MAYA, MAYA));
    }

    #[test]
    fn an_edit_is_planned_from_the_fields_that_change() {
        let calendars = [listed(MAYA, MAYA, AccessRole::Owner, true)];
        let events = [review(MAYA, &["priya@brightmoor.co", "tom@brightmoor.co"])];
        let key = key_of(&events[0]);
        let found = find(&events, &calendars, MAYA, &new_york(), &key).expect("found");

        let changes = Changes {
            title: Some("Q4 budget review (final)".to_owned()),
            when: Some((thursday(15, 30), thursday(16, 30))),
            // Already where it is, and Priya is already on it: neither is a change.
            location: Some("Hudson Room".to_owned()),
            add_guests: vec![
                "PRIYA@brightmoor.co".to_owned(),
                "lena@ortizproperty.com".to_owned(),
            ],
            remove_guests: vec!["Tom@Brightmoor.co".to_owned()],
            ..Changes::default()
        };
        let planned = plan(&found, &changes, false).expect("planned");
        assert_eq!(
            planned.dirty,
            [Field::Title, Field::When, Field::Guests],
            "what the form would call changed"
        );
        assert!(planned.tells_guests());
        assert_eq!(
            planned.kept.title.as_deref(),
            Some("Q4 budget review (final)")
        );
        assert!(planned.kept.when.is_some() && planned.kept.location.is_none());
        assert_eq!(planned.kept.add_guests, ["lena@ortizproperty.com"]);
        assert_eq!(planned.kept.remove_guests, ["tom@brightmoor.co"]);
        let guests: Vec<&str> = planned
            .values
            .guests
            .iter()
            .map(|guest| guest.email.as_str())
            .collect();
        assert_eq!(
            guests,
            [MAYA, "priya@brightmoor.co", "lena@ortizproperty.com"]
        );

        // Taking the last guest off still tells them.
        let alone = [review(MAYA, &["priya@brightmoor.co"])];
        let found_alone = find(&alone, &calendars, MAYA, &new_york(), &key).expect("found");
        let off = Changes {
            remove_guests: vec!["priya@brightmoor.co".to_owned()],
            ..Changes::default()
        };
        assert!(
            plan(&found_alone, &off, false)
                .expect("planned")
                .tells_guests()
        );
    }

    #[test]
    fn an_edit_the_form_would_not_save_is_refused() {
        let calendars = [listed(MAYA, MAYA, AccessRole::Owner, true)];
        let events = [review(MAYA, &["priya@brightmoor.co"]), {
            let mut theirs = review("jordan@calloway-freight.com", &[MAYA]);
            theirs.event.id = Some("0b3d77e418c2a91f0b3d77e418c2a91f".to_owned());
            theirs
        }];
        let mine = find(&events, &calendars, MAYA, &new_york(), &key_of(&events[0])).expect("mine");
        let theirs =
            find(&events, &calendars, MAYA, &new_york(), &key_of(&events[1])).expect("theirs");
        let retitled = Changes {
            title: Some("Budget".to_owned()),
            ..Changes::default()
        };
        let refusal =
            |found: &Found<'_>, changes: &Changes, whole: bool| plan(found, changes, whole).err();

        assert_eq!(refusal(&theirs, &retitled, false), Some(NOT_THEIRS));
        assert_eq!(refusal(&mine, &retitled, true), Some(NOT_A_SERIES));
        assert_eq!(
            refusal(&mine, &Changes::default(), false),
            Some(NOTHING_CHANGES)
        );
        let same = Changes {
            title: Some(" Q4 budget review ".to_owned()),
            when: Some((thursday(14, 0), thursday(15, 0))),
            description: Some("Bring the vendor quotes.".to_owned()),
            add_guests: vec![MAYA.to_owned(), "priya@brightmoor.co".to_owned()],
            ..Changes::default()
        };
        assert_eq!(refusal(&mine, &same, false), Some(NOTHING_CHANGES));
        let stranger = Changes {
            remove_guests: vec!["x@ok.com".to_owned()],
            ..Changes::default()
        };
        assert_eq!(refusal(&mine, &stranger, false), Some(NOT_A_GUEST));
        // The user is not a guest to take off their own event.
        let myself = Changes {
            remove_guests: vec![MAYA.to_owned()],
            ..Changes::default()
        };
        assert_eq!(refusal(&mine, &myself, false), Some(NOT_A_GUEST));
        let crowd = Changes {
            add_guests: (0..MAX_GUESTS)
                .map(|number| format!("guest{number}@northwind-supply.com"))
                .collect(),
            ..Changes::default()
        };
        assert_eq!(refusal(&mine, &crowd, false), Some(TOO_MANY_GUESTS));

        // One still on its way to the calendar.
        let mut unsynced = events[0].clone();
        unsynced.unsynced = true;
        let unsynced = [unsynced];
        let found = find(
            &unsynced,
            &calendars,
            MAYA,
            &new_york(),
            &key_of(&events[0]),
        )
        .expect("the new one");
        assert_eq!(refusal(&found, &retitled, false), Some(NOT_SAVED_YET));

        // An all-day event's time.
        let mut holiday = events[0].clone();
        holiday.event.start = Some(EventTime::all_day(date(2026, 11, 19)));
        holiday.event.end = Some(EventTime::all_day(date(2026, 11, 20)));
        let holiday = [holiday];
        let found =
            find(&holiday, &calendars, MAYA, &new_york(), &key_of(&events[0])).expect("all day");
        let moved = Changes {
            when: Some((thursday(9, 0), thursday(10, 0))),
            ..Changes::default()
        };
        assert_eq!(refusal(&found, &moved, false), Some(ALL_DAY));
    }

    #[test]
    fn a_series_changes_as_a_whole_only_on_its_own_day() {
        let calendars = [listed(MAYA, MAYA, AccessRole::Owner, true)];
        let mut instance = review(MAYA, &["priya@brightmoor.co"]);
        instance.event.recurring_event_id = Some("7a604f8a1c2b9d3e7a604f8a1c2b9d3e".to_owned());
        instance.event.original_start = instance.event.start.clone();
        let events = [instance];
        let start = thursday(14, 0);
        let key = crate::calendar::event_key(&events[0], &events[0].event, &start);
        let found = find(&events, &calendars, MAYA, &new_york(), &key).expect("the instance");
        assert!(found.repeats());

        let later = Changes {
            when: Some((thursday(16, 0), thursday(17, 0))),
            ..Changes::default()
        };
        let planned = plan(&found, &later, true).expect("the same day");
        assert!(planned.whole && planned.dirty == [Field::When]);

        let friday = |hour| {
            date(2026, 11, 20)
                .at(hour, 0, 0, 0)
                .to_zoned(new_york())
                .expect("a time")
        };
        let next_day = Changes {
            when: Some((friday(14), friday(15))),
            ..Changes::default()
        };
        assert_eq!(plan(&found, &next_day, true).err(), Some(SERIES_DAY));
        // The one event may move to another day.
        assert!(plan(&found, &next_day, false).is_ok());
    }

    #[test]
    fn a_new_event_goes_on_the_mail_account_s_primary_calendar() {
        let team = "c_8f3b2a1d9e7c4b6a5f01@group.calendar.google.com";
        let mut no_meet = listed(team, MAYA, AccessRole::Writer, false);
        no_meet.calendar.allowed_online_meetings.clear();
        let calendars = [
            listed(
                "maya.okafor@gmail.com",
                "maya.okafor@gmail.com",
                AccessRole::Owner,
                true,
            ),
            no_meet.clone(),
            listed(
                "en.usa#holiday@group.v.calendar.google.com",
                MAYA,
                AccessRole::Reader,
                false,
            ),
            listed(MAYA, MAYA, AccessRole::Owner, true),
        ];
        assert_eq!(
            new_event_home(&calendars, MAYA, CalendarProviderKind::Google),
            (MAYA.to_owned(), Some(OnlineMeetingKind::GoogleMeet))
        );
        // Its only writable calendar makes no meeting links.
        assert_eq!(
            new_event_home(&[no_meet], MAYA, CalendarProviderKind::Google),
            (team.to_owned(), None)
        );
        // Before any list has come, it is the account's own calendar, as the form has it.
        assert_eq!(
            new_event_home(&[], MAYA, CalendarProviderKind::Google),
            (MAYA.to_owned(), Some(OnlineMeetingKind::GoogleMeet))
        );
        assert_eq!(
            new_event_home(&[], MAYA, CalendarProviderKind::Microsoft),
            (
                "primary".to_owned(),
                Some(OnlineMeetingKind::TeamsForBusiness)
            )
        );
    }

    #[test]
    fn debug_shows_lengths_and_none_of_the_words() {
        let new = NewEvent {
            calendar: MAYA.to_owned(),
            title: "Q4 budget review".to_owned(),
            start: thursday(14, 0),
            end: thursday(15, 0),
            guests: vec!["priya@brightmoor.co".to_owned()],
            location: "Hudson Room".to_owned(),
            description: "Bring the vendor quotes.".to_owned(),
            meeting: None,
        };
        let changes = Changes {
            title: Some("Q4 budget review".to_owned()),
            location: Some("Hudson Room".to_owned()),
            add_guests: vec!["priya@brightmoor.co".to_owned()],
            ..Changes::default()
        };
        let shown = format!("{new:?} {changes:?}");
        for word in ["budget", "priya", "Hudson", "vendor", "maya"] {
            assert!(!shown.contains(word), "{word} in {shown}");
        }
    }
}
