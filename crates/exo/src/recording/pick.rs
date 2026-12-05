//! Which event a recording belongs to.

use jiff::{SignedDuration, Timestamp};

/// How long before an event starts a recording still belongs to it.
const LEAD: SignedDuration = SignedDuration::from_mins(10);

/// An event a recording might belong to, from one of the user's own calendars.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Candidate {
    /// The account whose calendar it's on.
    pub account: String,
    /// What names the event in that account.
    pub key: String,
    /// Its title.
    pub title: String,
    /// When it starts.
    pub start: Timestamp,
    /// When it ends.
    pub end: Timestamp,
    /// Whether it takes whole days.
    pub all_day: bool,
    /// Whether the user organises it.
    pub organizer: bool,
    /// The user's answer to the invitation, or `None` when they aren't invited.
    pub rsvp: Option<Rsvp>,
    /// Whether it has a link to a meeting.
    pub has_link: bool,
}

/// The user's answer to an invitation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Rsvp {
    /// They're going.
    Accepted,
    /// They might go.
    Tentative,
    /// They haven't answered.
    NeedsAction,
    /// They aren't going.
    Declined,
}

/// The index of the event a recording started at `now` belongs to.
///
/// An event counts when the user organises it or is invited, hasn't declined it, it isn't
/// all-day, and it's under way or starts within ten minutes. Of those, one with a meeting link
/// comes first, then one the user accepted, then the one whose start is closest to `now`, then
/// the earlier in `candidates`.
pub(crate) fn pick(candidates: &[Candidate], now: Timestamp) -> Option<usize> {
    let mut best: Option<(usize, Rank)> = None;
    for (index, candidate) in candidates.iter().enumerate() {
        if !counts(candidate, now) {
            continue;
        }
        let rank = Rank::of(candidate, now);
        // Only a strictly better one takes over, so the earlier wins a tie.
        if best.as_ref().is_none_or(|(_, held)| rank.beats(held)) {
            best = Some((index, rank));
        }
    }
    best.map(|(index, _)| index)
}

/// Whether a recording started at `now` could belong to this event.
fn counts(candidate: &Candidate, now: Timestamp) -> bool {
    if candidate.all_day || candidate.rsvp == Some(Rsvp::Declined) {
        return false;
    }
    if !candidate.organizer && candidate.rsvp.is_none() {
        return false;
    }
    if candidate.start <= now {
        now < candidate.end
    } else {
        candidate.start.duration_since(now) <= LEAD
    }
}

/// How much an event that counts is preferred.
struct Rank {
    /// Whether it has a link to a meeting.
    has_link: bool,
    /// Whether the user said they're going, or it's their own event with nobody to answer.
    accepted: bool,
    /// How far `now` is from its start, either way.
    distance: SignedDuration,
}

impl Rank {
    /// An event's rank for a recording started at `now`.
    fn of(candidate: &Candidate, now: Timestamp) -> Self {
        Self {
            has_link: candidate.has_link,
            accepted: match candidate.rsvp {
                Some(rsvp) => rsvp == Rsvp::Accepted,
                None => candidate.organizer,
            },
            distance: now.duration_since(candidate.start).abs(),
        }
    }

    /// Whether this is strictly preferred to `other`.
    fn beats(&self, other: &Self) -> bool {
        (self.has_link, self.accepted, other.distance)
            > (other.has_link, other.accepted, self.distance)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A time on the morning of 17 November 2026, UTC.
    fn at(time: &str) -> Timestamp {
        format!("2026-11-17T{time}:00Z").parse().expect("a time")
    }

    /// The moment the recordings in these tests start.
    fn now() -> Timestamp {
        at("09:00")
    }

    /// An accepted invitation with no link, from `start` to `end`.
    fn event(start: &str, end: &str) -> Candidate {
        Candidate {
            account: "me@example.com".to_owned(),
            key: format!("{start}-{end}"),
            title: "Eng Review".to_owned(),
            start: at(start),
            end: at(end),
            all_day: false,
            organizer: false,
            rsvp: Some(Rsvp::Accepted),
            has_link: false,
        }
    }

    #[test]
    fn an_event_happening_now_counts() {
        assert_eq!(pick(&[event("08:30", "09:30")], now()), Some(0));
        // One that starts this minute.
        assert_eq!(pick(&[event("09:00", "09:30")], now()), Some(0));
    }

    #[test]
    fn an_event_starting_in_ten_minutes_counts_and_in_eleven_does_not() {
        assert_eq!(pick(&[event("09:10", "10:00")], now()), Some(0));
        assert_eq!(pick(&[event("09:11", "10:00")], now()), None);
        // A second past ten minutes.
        let mut late = event("09:10", "10:00");
        late.start = "2026-11-17T09:10:01Z".parse().expect("a time");
        assert_eq!(pick(&[late], now()), None);
    }

    #[test]
    fn an_event_that_ended_a_minute_ago_does_not_count() {
        assert_eq!(pick(&[event("08:00", "08:59")], now()), None);
        // One that ends this minute.
        assert_eq!(pick(&[event("08:00", "09:00")], now()), None);
    }

    #[test]
    fn an_all_day_event_never_counts() {
        let mut all_day = event("00:00", "23:59");
        all_day.all_day = true;
        all_day.has_link = true;
        assert_eq!(pick(&[all_day], now()), None);
    }

    #[test]
    fn a_declined_event_never_counts() {
        let mut declined = event("08:30", "09:30");
        declined.rsvp = Some(Rsvp::Declined);
        declined.has_link = true;
        assert_eq!(pick(&[declined.clone()], now()), None);
        // Even one the user organises.
        declined.organizer = true;
        assert_eq!(pick(&[declined], now()), None);
    }

    #[test]
    fn an_event_the_user_is_not_part_of_never_counts() {
        let mut theirs = event("08:30", "09:30");
        theirs.rsvp = None;
        theirs.has_link = true;
        assert_eq!(pick(&[theirs], now()), None);
    }

    #[test]
    fn an_organizer_with_no_attendees_counts() {
        let mut own = event("08:30", "09:30");
        own.rsvp = None;
        own.organizer = true;
        assert_eq!(pick(&[own], now()), Some(0));
    }

    #[test]
    fn an_unanswered_or_tentative_invitation_counts() {
        for rsvp in [Rsvp::NeedsAction, Rsvp::Tentative] {
            let mut invited = event("08:30", "09:30");
            invited.rsvp = Some(rsvp);
            assert_eq!(pick(&[invited], now()), Some(0), "{rsvp:?}");
        }
    }

    #[test]
    fn an_event_with_a_link_beats_one_without() {
        // The one without is accepted and closer to its start, and the link still wins.
        let without = event("09:00", "09:30");
        let mut with = event("08:00", "09:30");
        with.rsvp = Some(Rsvp::Tentative);
        with.has_link = true;
        assert_eq!(pick(&[without.clone(), with.clone()], now()), Some(1));
        assert_eq!(pick(&[with, without], now()), Some(0));
    }

    #[test]
    fn an_accepted_event_beats_a_tentative_one() {
        // The tentative one is closer to its start, and the accepted one still wins.
        let mut tentative = event("09:00", "09:30");
        tentative.rsvp = Some(Rsvp::Tentative);
        let accepted = event("08:00", "09:30");
        assert_eq!(pick(&[tentative.clone(), accepted.clone()], now()), Some(1));
        assert_eq!(pick(&[accepted, tentative.clone()], now()), Some(0));
        // The user's own event with nobody invited is as good as accepted.
        let mut own = event("08:00", "09:30");
        own.rsvp = None;
        own.organizer = true;
        assert_eq!(pick(&[tentative, own], now()), Some(1));
    }

    #[test]
    fn then_the_event_closest_to_its_start_wins() {
        let under_way = event("08:30", "09:30");
        let soon = event("09:05", "10:00");
        assert_eq!(pick(&[under_way.clone(), soon.clone()], now()), Some(1));
        assert_eq!(pick(&[soon, under_way], now()), Some(0));
    }

    #[test]
    fn the_earlier_of_two_equal_events_wins() {
        let before = event("08:55", "09:30");
        let after = event("09:05", "10:00");
        assert_eq!(pick(&[before.clone(), after.clone()], now()), Some(0));
        assert_eq!(pick(&[after, before], now()), Some(0));
    }

    #[test]
    fn an_event_that_does_not_count_never_beats_one_that_does() {
        let mut declined = event("09:00", "09:30");
        declined.rsvp = Some(Rsvp::Declined);
        declined.has_link = true;
        let plain = event("08:00", "09:30");
        assert_eq!(pick(&[declined, plain], now()), Some(1));
    }

    #[test]
    fn no_candidates_is_no_event() {
        assert_eq!(pick(&[], now()), None);
    }
}
