//! Presses of the buttons on the cards of proposals to change the calendar.
//!
//! [`Mail::agent_press_calendar`] is called once a press has moved the act's state
//! (`press/mod.rs` says how) and ends, on every path, with [`Mail::agent_act_ended`]. It has:
//!
//! - `Decline` for every proposal, which the move of its state has already carried out;
//! - `Approve` for an `rsvp`, an `event_create`, an `event_change` and an `event_delete`.
//!
//! This is the only place the agent's work reaches the calendar, and it gets here only by the
//! user's press. What to do is read from the act's payload (`tools/act_calendar.rs`), never
//! from anything the model says at the time.
//!
//! A proposal about an event was made from the event as it was then, and the press may come
//! days later, after its organizer has changed it on another device. So before anything is
//! done the event's day is read again from the calendar's server, off the frame
//! ([`Day::refreshed`]), and the event is found again by its key and compared with what the
//! card shows ([`Day::again`]): its title, times, guests, place, description, organizer,
//! calendar, series and meeting link. One that is gone, or that differs in any of those, is
//! refused with a sentence, and nothing is changed. So is one whose day can't be read from
//! the server: what can't be checked isn't changed. A proposal for a whole series is refused
//! too when the series repeats otherwise than it did. The rules that let the proposal be made
//! (the user is invited, or organizes it, or can write to its calendar) are checked again
//! too, and so is what the card says will happen: who is told, and whose calendar the event
//! leaves. A new event is checked against the account's calendars: the one it was to go on
//! must still be the account's own and one the user can write to.
//!
//! A refusal ends the proposal, which has failed, unless it is only that the check couldn't
//! be made (`act_calendar::unchecked`: the server couldn't be reached, the calendar is
//! hidden). Then nothing is known to be wrong with the proposal, so the press puts it back as
//! it was, with the sentence on its card, which says what to do first, and its buttons there
//! to press again. A proposal made while the Mac was in another time zone has failed: its
//! day and times are kept as read in the zone it was made in, so every later press would be
//! refused the same.
//!
//! Before anything is read, the act is noted as being checked (`act_calendar::checking`).
//! The yes writes no note itself, so without this a proposal that was put back and is
//! pressed again would keep the sentence of the press before while this one is carried out,
//! and the account's other tab would show it as one that may not have been sent.
//!
//! The change itself is made on the frame, after the server has answered, and a page that
//! isn't drawn, as the account's other tab isn't, takes no frame. So the change may come to
//! be made long after the yes, when the user has seen nothing happen and asked for it again
//! where they could see. Three rules keep that from making a change twice:
//!
//! - A press whose proposal is no longer approved when it is noted as being checked stops
//!   there: nothing is read, nothing is changed and nothing is written on it.
//! - Once the server has answered, the proposal is read again from the store, and the press
//!   goes on only while it is still approved, with the note and the yes of this press. Then
//!   it is noted as about to be changed (`act_calendar::sending`).
//! - On the frame, the change is made only within `act_calendar::YES_STARTS` of the yes, by
//!   the page's clock ([`due`]). Later than that the proposal has failed, saying that Email
//!   took too long and that nothing was done.
//!
//! Meanwhile the card says only that the calendar is being checked, or the change sent, and
//! never to ask again (`act_calendar.rs`). If Email quits or its window closes in between,
//! the act stays approved with that note and nothing carries it out later: a change made
//! twice would be worse than one not made.
//!
//! Nothing ever ends such an act, so its note is believed only for
//! `act_calendar::YES_SHOWS` after the yes, which is longer than a press may take to make
//! its change. After that its card says that the change may not have been sent and to check
//! the calendar, and a later turn is told that it may not have finished, in place of that it
//! is being carried out. Nothing is written on the act for that: the card and the line are
//! read as of a time, the page's own for the card ([`Mail::agent_acts_now`]), which also
//! has the page drawn again when the time has come.
//!
//! The change is queued with the account's calendar by the same code as a change the user
//! makes in the calendar (`calendar/proposed.rs`), to go at once, and its guests are told as
//! they are then. The calendar's server may still refuse it. The queue reports a refusal as
//! it does for a change made in the calendar, in a notice, and has nothing by which a refusal
//! could be tied back to the act, so the act's note says only what is known: that the change
//! was sent, and where a refusal would show. Nothing of an event is logged from here.

use std::time::Duration;

use exo_store::{AccountCalendar, Act, ActId, ActState, Store};
use jiff::{Timestamp, tz::TimeZone};

use super::NOT_YET;
use crate::{
    Mail,
    agent::{
        acts::Press,
        tools::{
            STORE_FAILED,
            act_calendar::{self, CHANGED, Day, Proposal, SENT, TOO_LATE},
        },
    },
};

/// How long after a card stops saying that its press is under way the page is drawn again: a
/// frame drawn at that very moment would find it still saying so.
const REDRAW_AFTER: Duration = Duration::from_millis(50);

/// What an approved proposal is checked against, read off the frame.
enum Read {
    /// The account's calendars as last listed, for a new event.
    Calendars(Vec<AccountCalendar>),
    /// The day of the proposal's event, read again from the calendar's server.
    Day(Day),
}

/// How the part of an approval that runs off the frame ended ([`checked`]).
enum Checked {
    /// The proposal is no longer this press's: it is gone, or something else has ended it or
    /// written on it. This press changes nothing and writes nothing.
    Ended,
    /// The proposal couldn't be checked, or the store couldn't be written, with the sentence
    /// that says so. Nothing is changed.
    Refused(String),
    /// What the proposal is checked against. It is still this press's, and is noted as about
    /// to be changed.
    Ready(Read),
}

/// Reads what `proposal` is checked against: for a new event the account's calendars as the
/// store has them, and for a proposal about an event the event's day, from the calendar's
/// server. `shown` are the calendars shown in Email and `zone` is the zone Email is in.
async fn read(
    store: &Store,
    shown: &[String],
    zone: &TimeZone,
    proposal: &Proposal,
) -> Result<Read, String> {
    match proposal.at() {
        Some(at) => Day::refreshed(store, shown, zone, at).await.map(Read::Day),
        // An error may quote what it was reading, so it is dropped.
        None => store
            .calendars()
            .await
            .map(Read::Calendars)
            .map_err(|_| STORE_FAILED.to_owned()),
    }
}

/// Does the part of approving the proposal `act` that runs off the frame, for the press made
/// at `now`. `read` reads what the proposal is checked against ([`read`]), and isn't started
/// before the act is noted.
///
/// The act is first noted as being checked (`act_calendar::checking`), and the press stops
/// there, with nothing read, when it isn't approved any more. Then `read` is waited for.
/// Last, the act is read again and noted as about to be changed (`act_calendar::sending`),
/// which only a proposal that is still this press's takes.
async fn checked(
    store: &Store,
    act: &Act,
    now: Timestamp,
    read: impl Future<Output = Result<Read, String>>,
) -> Checked {
    // First, so that no note from an earlier press is read as this one's.
    match act_calendar::checking(store, &act.id, now).await {
        Ok(true) => {}
        Ok(false) => return Checked::Ended,
        Err(_) => {
            log::warn!("agent: a proposal couldn't be noted as being checked");
            return Checked::Refused(STORE_FAILED.to_owned());
        }
    }
    let read = match read.await {
        Ok(read) => read,
        Err(why) => return Checked::Refused(why),
    };
    // The server may have taken long to answer, and the act may have moved meanwhile.
    match act_calendar::sending(store, act).await {
        Ok(true) => Checked::Ready(read),
        Ok(false) => Checked::Ended,
        Err(_) => {
            log::warn!("agent: a proposal couldn't be noted as about to be changed");
            Checked::Refused(STORE_FAILED.to_owned())
        }
    }
}

/// What the frame that would make a proposal's change does with `checked`, at `now` by the
/// page's clock, for a yes given at `yes`: `None` when the press only ends, the sentence of a
/// refusal, or what to check the proposal against and make its change by. A yes that is too
/// old by then (`act_calendar::late`) is refused, saying that nothing was done: the page
/// wasn't drawn for so long that the user may have asked for the change again elsewhere.
fn due(checked: Checked, yes: Timestamp, now: Timestamp) -> Option<Result<Read, String>> {
    match checked {
        Checked::Ended => None,
        Checked::Refused(why) => Some(Err(why)),
        Checked::Ready(_) if act_calendar::late(yes, now) => Some(Err(TOO_LATE.to_owned())),
        Checked::Ready(read) => Some(Ok(read)),
    }
}

impl Mail {
    /// The time the cards of `acts`, the acts of the chat that shows, are drawn as of: now,
    /// by the page's clock, which is the clock a press is timed by.
    ///
    /// The card of a proposal whose press is under way says so only for a while after the
    /// yes (`act_calendar::shows_for`), and nothing else may happen at that moment to have
    /// the page drawn. So when one of `acts` reads as under way, the page is asked to be
    /// drawn again when the first of them stops, and its card then says what is so.
    pub(in crate::agent) fn agent_acts_now(&self, acts: &[Act]) -> Timestamp {
        let now = self.clock.now().timestamp();
        let soonest = acts
            .iter()
            .filter_map(|act| act_calendar::shows_for(act, now))
            .min();
        if let Some(left) = soonest {
            // Never negative, and a time that can't be told is drawn again at once.
            let left = Duration::try_from(left).unwrap_or_default();
            self.ctx.request_repaint_after(left + REDRAW_AFTER);
        }
        now
    }

    /// Carries out `press` on `act`, a proposal to change the calendar, whose state the press
    /// has already moved.
    pub(in crate::agent) fn agent_press_calendar(
        &mut self,
        act: Act,
        press: Press,
        now: Timestamp,
    ) {
        match (act_calendar::proposal(&act), press) {
            // Saying no changes nothing but the act's state, which is moved already.
            (_, Press::Decline) => self.agent_act_ended(&act.id, Ok(None)),
            (Some(proposal), Press::Approve) => self.agent_approve_proposal(act, proposal, now),
            _ => self.agent_act_ended(&act.id, Err(NOT_YET.to_owned())),
        }
    }

    /// Carries out `proposal`, which is what `act` proposes and which the user has just
    /// approved, at `now`. Off the frame, the act is noted as being checked and what it is
    /// checked against is read ([`checked`]). Then, on one of the page's frames, which may
    /// come long after, the change is made if the yes is still young enough ([`due`]) and the
    /// proposal is still what the card shows, and the press is ended
    /// ([`Mail::agent_proposal_ended`]). A press whose proposal is no longer its own ends
    /// with nothing changed and nothing written.
    fn agent_approve_proposal(&mut self, act: Act, proposal: Proposal, now: Timestamp) {
        let shown = self
            .account
            .settings()
            .calendars_where(|calendar| calendar.show);
        let zone = self.now.time_zone().clone();
        let (store, ui) = (self.account.loader().store, self.ui_sender());
        self.account.runtime().spawn(async move {
            let reading = read(&store, &shown, &zone, &proposal);
            let found = checked(&store, &act, now, reading).await;
            ui.send(move |mail| {
                let at = mail.clock.now().timestamp();
                match due(found, now, at) {
                    None => mail.agent_act_ended(&act.id, Ok(None)),
                    Some(read) => {
                        let result = read.and_then(|read| mail.agent_carry_out(&read, &proposal));
                        mail.agent_proposal_ended(act.id, result, now);
                    }
                }
            });
        });
    }

    /// Ends the press, made at `now`, that approved the proposal `id`, with how carrying it
    /// out went. A change that was queued is noted on the act. A refusal fails the act, with
    /// the sentence as its note, unless it is of a check that couldn't be made
    /// (`act_calendar::unchecked`): then the proposal is put back
    /// ([`Mail::agent_put_back`]).
    fn agent_proposal_ended(&mut self, id: ActId, result: Result<(), String>, now: Timestamp) {
        match result {
            Ok(()) => self.agent_act_ended(&id, Ok(Some(SENT.to_owned()))),
            Err(why) if act_calendar::unchecked(&why) => self.agent_put_back(id, why, now),
            Err(why) => self.agent_act_ended(&id, Err(why)),
        }
    }

    /// Puts the proposal `id` back as it was before the press made at `now`, which couldn't
    /// check its event: the act is moved from approved to proposed with `why`, Email's own
    /// sentence, as its note, and then the press ends with nothing more to write, so the card
    /// has its buttons again under the sentence. The move is one write that only an approved
    /// act takes, so nothing else that happened to the act meanwhile is undone. If the store
    /// can't be written, the act has failed like any other that was refused.
    fn agent_put_back(&mut self, id: ActId, why: String, now: Timestamp) {
        let (store, ui) = (self.account.loader().store, self.ui_sender());
        self.account.runtime().spawn(async move {
            let back = store
                .move_act(
                    &id,
                    &[ActState::Approved],
                    ActState::Proposed,
                    Some(why.as_str()),
                    now,
                )
                .await
                .is_ok();
            if !back {
                log::warn!("agent: a proposal couldn't be put back in the store");
            }
            ui.send(move |mail| {
                let ended = if back { Ok(None) } else { Err(why) };
                mail.agent_act_ended(&id, ended);
            });
        });
    }

    /// Makes the change `proposal` proposes, checked against `read`, or says why it can't be
    /// made: its event is gone or isn't as the proposal's card shows it, the user may no
    /// longer do this with it, it would no longer do what the card says, or a new event's
    /// calendar can no longer take it.
    fn agent_carry_out(&mut self, read: &Read, proposal: &Proposal) -> Result<(), String> {
        let zone = self.now.time_zone().clone();
        let mail = self.account.email().to_owned();
        match (proposal, read) {
            (Proposal::Create(made), Read::Calendars(calendars)) => {
                let new = made.checked(calendars, &mail, &zone)?;
                self.calendar_create_proposed(&new);
            }
            (Proposal::Answer(answer), Read::Day(day)) => {
                let found = day.again(&mail, &zone, &answer.at)?;
                if !answer.still(&found) {
                    return Err(CHANGED.to_owned());
                }
                self.calendar_answer_proposed(&found, answer.status, answer.all);
            }
            (Proposal::Change(edit), Read::Day(day)) => {
                let found = day.again(&mail, &zone, &edit.at)?;
                // What the user may do with it, whether the edit is still one, and whether
                // it tells whom the card says, by the rules it was proposed under.
                let plan = edit.plan(&found, &zone)?;
                self.calendar_change_proposed(&found, &plan);
            }
            (Proposal::Delete(deletion), Read::Day(day)) => {
                let found = day.again(&mail, &zone, &deletion.at)?;
                if !deletion.still(&found) {
                    return Err(CHANGED.to_owned());
                }
                self.calendar_delete_proposed(&found, deletion.all);
            }
            // A proposal is never read against what another kind is checked with.
            _ => return Err(NOT_YET.to_owned()),
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use exo_store::{ChatRole, ChatState, NewAct, NewChatMessage};
    use jiff::SignedDuration;

    use super::super::{end, moves};
    use super::*;
    use crate::agent::acts::Domain;

    /// A store of maya's with nothing in it, on a mail server that is never asked, and the
    /// folder to remove at the end.
    async fn store(tag: &str) -> (Store, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "exo-agent-press-calendar-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("a folder");
        let endpoints =
            gmail::Endpoints::mock(&"http://127.0.0.1:9/".parse().expect("mock origin"));
        let store = Store::open_with(
            &dir,
            "maya@brightmoor.co",
            exo_store::Remote::gmail(endpoints, gmail::StaticToken("dev".into())),
            exo_store::Options::default(),
        )
        .await
        .expect("the store opens");
        (store, dir)
    }

    /// A proposal to accept Thursday's call, in a chat of its own. Its payload is only what
    /// names the event: these tests are of where the act stands, which nothing here reads a
    /// payload for.
    async fn proposed(store: &Store) -> ActId {
        let now = at(0);
        let chat = store
            .create_chat("accept the Calloway call on Thursday", now)
            .await
            .expect("the chat is written")
            .id;
        let mut answer = String::new();
        for (role, text, state) in [
            (
                ChatRole::User,
                "accept the Calloway call on Thursday",
                ChatState::Done,
            ),
            (ChatRole::Assistant, "", ChatState::Running),
        ] {
            let new = NewChatMessage {
                role,
                text: text.to_owned(),
                context: Vec::new(),
                state,
            };
            answer = store
                .add_chat_message(&chat, new, now)
                .await
                .expect("the message is written")
                .expect("the chat is there")
                .id;
        }
        let new = NewAct {
            chat,
            message: answer,
            kind: "rsvp".to_owned(),
            state: ActState::Proposed,
            payload: serde_json::json!({
                "key": "maya@brightmoor.co/6f2c9a41d0b7e385a1c4",
                "day": "2026-11-19",
                "status": "accepted",
            }),
        };
        store
            .add_act(new, now)
            .await
            .expect("the act is written")
            .expect("the chat and the answer are there")
            .id
    }

    /// A time `seconds` after the proposal was made.
    fn at(seconds: i64) -> Timestamp {
        let made: Timestamp = "2026-12-08T09:30:00Z".parse().expect("a time");
        made + SignedDuration::from_secs(seconds)
    }

    /// The act `id` as the store has it.
    async fn stored(store: &Store, id: &ActId) -> Act {
        store
            .act(id)
            .await
            .expect("the act is read")
            .expect("the act is there")
    }

    /// Presses `Yes` on the proposal `id` at `now`, as the page does: the one write that only
    /// a proposal the user hasn't decided takes. The act as the press's domain is handed it.
    async fn approved(store: &Store, id: &ActId, now: Timestamp) -> Act {
        let (from, to, note) =
            moves(Press::Approve, Some(Domain::Calendar), false).expect("a press that moves");
        assert!(
            store
                .move_act(id, from, to, note, now)
                .await
                .expect("the act is moved")
        );
        stored(store, id).await
    }

    /// A read of the account's calendars that counts in `reads` that it was made.
    async fn counted(reads: &AtomicUsize) -> Result<Read, String> {
        reads.fetch_add(1, Ordering::SeqCst);
        Ok(Read::Calendars(Vec::new()))
    }

    #[tokio::test]
    async fn a_press_whose_proposal_is_no_longer_approved_stops_before_anything_is_read() {
        let (store, dir) = store("ended").await;
        let id = proposed(&store).await;
        let reads = AtomicUsize::new(0);
        let act = approved(&store, &id, at(5)).await;
        // Before this press gets to it, the proposal ends otherwise: here it has failed.
        assert!(
            store
                .move_act(
                    &id,
                    &[ActState::Approved],
                    ActState::Failed,
                    Some(CHANGED),
                    at(6)
                )
                .await
                .expect("the act is moved")
        );
        let found = checked(&store, &act, at(5), counted(&reads)).await;
        assert!(matches!(found, Checked::Ended));
        assert_eq!(reads.load(Ordering::SeqCst), 0, "nothing is read for it");
        // On the frame the press only ends: nothing to check against, so nothing is changed.
        assert!(due(found, at(5), at(7)).is_none());
        // And nothing was written on it.
        let after = stored(&store, &id).await;
        assert_eq!(after.state, ActState::Failed);
        assert_eq!(after.note.as_deref(), Some(CHANGED));
        assert_eq!(after.decided, Some(at(6)));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn a_proposal_that_moved_while_the_calendar_was_asked_is_not_carried_out() {
        let (store, dir) = store("moved").await;
        let id = proposed(&store).await;
        let act = approved(&store, &id, at(5)).await;
        // While the server is asked, the check of an earlier Email's press puts it back, and
        // the user presses it again in the account's other tab: approved once more, by a yes
        // that isn't this press's.
        let meanwhile = async {
            let back = store
                .move_act(
                    &id,
                    &[ActState::Approved],
                    ActState::Proposed,
                    Some(act_calendar::UNCHECKED),
                    at(20),
                )
                .await
                .expect("the act is moved");
            assert!(back);
            approved(&store, &id, at(30)).await;
            assert!(
                act_calendar::checking(&store, &id, at(30))
                    .await
                    .expect("the note is written")
            );
            Ok(Read::Calendars(Vec::new()))
        };
        let found = checked(&store, &act, at(5), meanwhile).await;
        assert!(matches!(found, Checked::Ended), "it is another press's now");
        let after = stored(&store, &id).await;
        assert_eq!(after.state, ActState::Approved);
        assert_eq!(
            after.note.as_deref(),
            Some(act_calendar::CHECKING),
            "the other press's note stands"
        );
        assert_eq!(after.decided, Some(at(30)));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn a_refusal_of_the_check_is_passed_on_and_the_proposal_not_noted_as_sending() {
        let (store, dir) = store("refused").await;
        let id = proposed(&store).await;
        let act = approved(&store, &id, at(5)).await;
        let unreachable = async { Err(act_calendar::UNCHECKED.to_owned()) };
        let found = checked(&store, &act, at(5), unreachable).await;
        let Some(Err(why)) = due(found, at(5), at(6)) else {
            panic!("a refusal is passed on");
        };
        assert_eq!(why, act_calendar::UNCHECKED);
        let after = stored(&store, &id).await;
        assert_eq!(after.note.as_deref(), Some(act_calendar::CHECKING));
        // However late the frame comes, a check that couldn't be made stays that: the
        // proposal is put back to press again, where one that is too late has failed.
        let found = Checked::Refused(act_calendar::UNCHECKED.to_owned());
        let Some(Err(why)) = due(found, at(5), at(600)) else {
            panic!("a refusal is passed on");
        };
        assert!(act_calendar::unchecked(&why));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn a_yes_is_carried_out_within_ninety_seconds_and_fails_after() {
        let (store, dir) = store("late").await;
        let id = proposed(&store).await;
        let reads = AtomicUsize::new(0);
        let yes = at(5);
        let act = approved(&store, &id, yes).await;
        let found = checked(&store, &act, yes, counted(&reads)).await;
        assert!(matches!(found, Checked::Ready(Read::Calendars(_))));
        assert_eq!(reads.load(Ordering::SeqCst), 1);
        // It is noted as about to be changed, and its yes is as old as it was.
        let noted = stored(&store, &id).await;
        assert_eq!(noted.state, ActState::Approved);
        assert_eq!(noted.note.as_deref(), Some(act_calendar::SENDING));
        assert_eq!(noted.decided, Some(yes));

        // A frame that comes while the yes is young makes the change.
        let ready = || Checked::Ready(Read::Calendars(Vec::new()));
        assert!(matches!(due(ready(), yes, at(5)), Some(Ok(_))));
        assert!(matches!(due(ready(), yes, at(94)), Some(Ok(_))));
        // The page wasn't drawn for ninety seconds, or for an hour: by then the user may
        // have asked again in the tab they were looking at, so nothing is changed.
        for frame in [at(95), at(125), at(3605)] {
            let Some(Err(why)) = due(ready(), yes, frame) else {
                panic!("a yes that old is not carried out");
            };
            assert_eq!(why, "Not done: Email took too long to start. Ask again.");
            // It is not a check that couldn't be made, so the proposal isn't put back.
            assert!(!act_calendar::unchecked(&why));
        }
        // The press that was too late ends as any refused approval does, and the act has
        // failed with that sentence.
        let Some(Err(why)) = due(found, yes, at(125)) else {
            panic!("a yes that old is not carried out");
        };
        let was = Some(ActState::Proposed);
        end(&store, &id, Some(Press::Approve), was, Err(why), at(125))
            .await
            .expect("the end is written");
        let failed = stored(&store, &id).await;
        assert_eq!(failed.state, ActState::Failed);
        assert_eq!(
            failed.note.as_deref(),
            Some("Not done: Email took too long to start. Ask again.")
        );
        let _ = std::fs::remove_dir_all(dir);
    }
}
