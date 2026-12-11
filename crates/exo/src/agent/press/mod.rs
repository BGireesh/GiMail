//! The page's side of acts: reading the acts of the chat that shows, and carrying out a press
//! of a button on an act's card.
//!
//! An act's card is drawn from its row in the account's store ([`Acts`] holds the rows of the
//! chat that shows, read off the frame as the chat's messages are). A button on it is a
//! [`Press`], which [`Mail::agent_press`] carries out in two steps:
//!
//! 1. The store moves the act's state, and only from a state the press applies to: `Undo` from
//!    done to undone, `Approve` from proposed to approved, `Decline` from proposed to declined.
//!    The check and the move are one write. So a button pressed twice, or in two tabs at once,
//!    or after the act has moved on, is carried out once or not at all, and what a press does
//!    never depends on what the page happened to show. An approved change to mail is taken
//!    back only once its record says the change was made (`act_mail::applied`): before that
//!    there is nothing to take back, and a change made after the `Undo` would stand.
//! 2. Only when the act moved, the press is carried out by the act's domain: `mail`, `draft` or
//!    `calendar` here, each an `impl Mail` with one entry,
//!    `agent_press_<domain>(act, press, now)`. That function does the work (with the account's
//!    own mutations, the composer, the calendar) and must end, on every path, by calling
//!    [`Mail::agent_act_ended`] with how it went: `Ok(None)` when there is nothing to add,
//!    `Ok(Some(note))` for a line on the card, `Err(sentence)` when it couldn't be done. That
//!    call is what lets the card's buttons show again, so a path that forgets it leaves the
//!    card without buttons until the chat is shown again.
//!
//! While a press is in flight the card has no buttons ([`Acts::pressing`]). Every way a press
//! can go ends by taking the act out of those in flight: an act the store doesn't have or
//! couldn't be read for is never moved, and one that was moved and then couldn't be read is
//! put back, so that no state is left with its work undone. Nothing of an act is logged from
//! here.

mod calendar;
mod draft;
mod mail;

use std::{
    collections::{HashMap, HashSet},
    time::Instant,
};

use exo_store::{Act, ActId, ActState, ChatId, Store};
use jiff::Timestamp;

use super::{
    POLL,
    acts::{Domain, Kind, Press},
    tools::{self, act_mail},
};
use crate::Mail;

/// What a card says of a press that this Email can't carry out yet.
pub(super) const NOT_YET: &str = "Not available yet.";

/// The note of an act that was taken back.
const UNDONE: &str = "Undone";
/// The note of a proposal the user said no to.
const DECLINED: &str = "Not done";

/// The states of a change that stands, which `Undo` takes back. One that may not have finished
/// is taken back as far as it got.
const STANDING: &[ActState] = &[ActState::Done, ActState::Doing];
/// The states `Undo` takes a change to mail back from once the act's record says the change
/// was made: those of a change that stands, and that of a proposal that was approved, whose
/// change to threads (a move to the trash, or one to more threads than are changed without
/// asking) can be taken back as any other. What an approved draft or calendar proposal did (a
/// mail sent, a change sent to the calendar) can't.
const STANDING_MAIL: &[ActState] = &[ActState::Done, ActState::Doing, ActState::Approved];
/// The state of a proposal the user hasn't decided, which `Approve` and `Decline` decide.
const PROPOSED: &[ActState] = &[ActState::Proposed];

/// What the page knows of the acts of the chat that shows.
#[derive(Default)]
pub(super) struct Acts {
    /// The acts of the chat `of` names, in the order they were made.
    held: Vec<Act>,
    /// The chat `held` is of. Not the chat that shows while that one's acts are being read.
    of: Option<ChatId>,
    /// Raised whenever the acts of the chat that shows may have changed.
    version: u64,
    /// The chat and the version the store was last asked for.
    asked: Option<(ChatId, u64)>,
    /// The chat and the version the store last answered for, with the acts or with an error.
    read: Option<(ChatId, u64)>,
    /// When the store may be asked again, after it couldn't be read.
    retry: Option<Instant>,
    /// The acts with a press in flight: which press it is, and the state the act was in before
    /// it, once that is known. Their cards have no buttons until the press has ended.
    pressing: HashMap<ActId, (Press, Option<ActState>)>,
    /// The proposals to send whose send is being watched, so that none is watched twice.
    watched: HashSet<ActId>,
}

impl Acts {
    /// Says that the acts of the chat that shows may have changed, so that they are read
    /// again: a run did something, the chat was read again, another chat shows, or a press
    /// ended.
    pub(super) fn changed(&mut self) {
        self.version += 1;
    }

    /// The acts of `chat` as far as they have been read: none for a new chat, and none while
    /// another chat's are still the ones held.
    pub(super) fn of(&self, chat: Option<&ChatId>) -> &[Act] {
        if chat.is_some() && self.of.as_ref() == chat {
            &self.held
        } else {
            &[]
        }
    }

    /// Whether a press of a button of act `id` is in flight.
    pub(super) fn pressing(&self, id: &ActId) -> bool {
        self.pressing.contains_key(id)
    }

    /// Whether a press is in flight for any act.
    pub(super) fn pressed(&self) -> bool {
        !self.pressing.is_empty()
    }

    /// Whether a read of the acts of `chat`, the chat that shows, is due or not yet answered.
    pub(super) fn unread(&self, chat: Option<&ChatId>) -> bool {
        match (chat, &self.read) {
            (Some(chat), Some((read, version))) => read != chat || *version != self.version,
            (Some(_), None) => true,
            (None, _) => false,
        }
    }
}

/// The states `press` moves an act of `domain` from, the state it moves it to and the note that
/// goes with that. `None` for a press that leaves the act's state as it is.
///
/// `applied` is whether the act's record says its change to mail was made
/// (`act_mail::applied`). Only then is an approved one taken back: an approval that is still
/// being carried out, or that never was, has made no change yet, and one taken back at that
/// moment would say `Undone` over a change that is then made all the same.
fn moves(
    press: Press,
    domain: Option<Domain>,
    applied: bool,
) -> Option<(&'static [ActState], ActState, Option<&'static str>)> {
    match press {
        Press::Undo if domain == Some(Domain::Mail) && applied => {
            Some((STANDING_MAIL, ActState::Undone, Some(UNDONE)))
        }
        Press::Undo => Some((STANDING, ActState::Undone, Some(UNDONE))),
        Press::Approve => Some((PROPOSED, ActState::Approved, None)),
        Press::Decline => Some((PROPOSED, ActState::Declined, Some(DECLINED))),
        Press::Edit | Press::Open | Press::Discard => None,
    }
}

/// The state an act is in while the press `press` of it is being carried out: the one the press
/// moved it to, or, for a press that moves nothing, the one it was in before (`was`). `None`
/// when that isn't known: no press is in flight, or the act's state before one that moves
/// nothing was never read.
fn held(press: Option<Press>, was: Option<ActState>) -> Option<ActState> {
    // Where a press moves an act to doesn't depend on the act's domain or on what was applied.
    match moves(press?, None, false) {
        Some((_, to, _)) => Some(to),
        None => was,
    }
}

/// Writes how the press `press` of act `id` ended.
///
/// With a note and no error, the note is put on the act only while it is still in the state
/// the press left it in ([`held`]). An act that has moved on since, taken back in the account's
/// other tab while the approval was being carried out, keeps what that wrote: `Undone` is not
/// written over by what the approval had to say. With an error, an act that was approved has
/// failed, and one whose change couldn't be taken back is again what it was before the press
/// (`was`; done, when that isn't known), so that its `Undo` is there to try once more, and the
/// sentence is its note. An act that isn't where the press left it keeps its note then too.
///
/// Only when nothing is known of where the press left the act is the note put on it as it
/// stands.
async fn end(
    store: &Store,
    id: &ActId,
    press: Option<Press>,
    was: Option<ActState>,
    result: Result<Option<String>, String>,
    now: Timestamp,
) -> exo_store::Result<()> {
    let note = match result {
        Ok(None) => return Ok(()),
        Ok(Some(note)) => note,
        Err(why) => {
            let back = match press {
                Some(Press::Approve) => Some((ActState::Approved, ActState::Failed)),
                Some(Press::Undo) => Some((ActState::Undone, was.unwrap_or(ActState::Done))),
                _ => None,
            };
            if let Some((from, to)) = back
                && store
                    .move_act(id, &[from], to, Some(why.as_str()), now)
                    .await?
            {
                return Ok(());
            }
            why
        }
    };
    let state = match held(press, was) {
        Some(state) => Some(state),
        None => store.act(id).await?.map(|act| act.state),
    };
    // A move to the state it is in changes its note and nothing else, and the store makes it
    // only if the act is in that state as it writes.
    if let Some(state) = state {
        store
            .move_act(id, &[state], state, Some(note.as_str()), now)
            .await?;
    }
    Ok(())
}

impl Mail {
    /// Asks the store for the acts of the chat that shows when they haven't been read, or may
    /// have changed since they were. After the store couldn't be read, it is asked again a
    /// [`POLL`] later.
    pub(super) fn agent_read_acts(&mut self) {
        let Some(chat) = self.agent.chat.clone() else {
            return;
        };
        if self.agent.acts.retry.is_some_and(|at| Instant::now() < at) {
            self.ctx.request_repaint_after(POLL);
            return;
        }
        let wanted = (chat, self.agent.acts.version);
        if self.agent.acts.asked.as_ref() == Some(&wanted) {
            return;
        }
        self.agent.acts.asked = Some(wanted.clone());
        let (chat, version) = wanted;
        let (store, ui) = (self.account.loader().store, self.ui_sender());
        self.account.runtime().spawn(async move {
            let found = store.chat_acts(&chat).await.ok();
            if found.is_none() {
                log::warn!("agent: a chat's acts couldn't be read from the store");
            }
            ui.send(move |mail| mail.agent_acts_read(chat, version, found));
        });
    }

    /// Takes in the acts the store has for `chat`, or that it couldn't be read (`None`),
    /// unless that read is no longer the one wanted.
    fn agent_acts_read(&mut self, chat: ChatId, version: u64, found: Option<Vec<Act>>) {
        let mut resume = Vec::new();
        let acts = &mut self.agent.acts;
        let wanted = acts
            .asked
            .as_ref()
            .is_some_and(|(asked, at)| *asked == chat && *at == version);
        if !wanted {
            return;
        }
        match found {
            Some(found) => {
                // A send that an Email that has since quit left under way is watched again.
                resume = found.clone();
                acts.held = found;
                acts.of = Some(chat.clone());
                acts.retry = None;
            }
            None => {
                acts.asked = None;
                acts.retry = Some(Instant::now() + POLL);
            }
        }
        // The read is over, whether or not it has anything to show.
        acts.read = Some((chat, version));
        self.agent.stamp += 1;
        self.agent_resume_sends(&resume);
    }

    /// Carries out a press of the button `press` on the card of act `id`: moves the act's
    /// state in the store, if the press applies to the state it is in, and then has the act's
    /// domain do the work. A press that doesn't apply any more (the act was undone in another
    /// tab, or decided, or its chat deleted) does nothing but read the chat's acts again. One
    /// while another press of the same act is in flight is dropped.
    pub(in crate::agent) fn agent_press(&mut self, id: ActId, press: Press, now: Timestamp) {
        if self.agent.acts.pressing(&id) {
            return;
        }
        self.agent.acts.pressing.insert(id.clone(), (press, None));
        self.agent.stamp += 1;
        let (store, ui) = (self.account.loader().store, self.ui_sender());
        self.account.runtime().spawn(async move {
            // Read before the move, for what kind of act it is, the state it is in and whether
            // its change was made. An act that is gone, or that couldn't be read, isn't moved:
            // nothing is known of what the press would do to it.
            let Ok(Some(before)) = store.act(&id).await else {
                ui.send(move |mail| mail.agent_pressed(&id, press, now, None, None));
                return;
            };
            let domain = Kind::parse(&before.kind).map(Kind::domain);
            let applied = domain == Some(Domain::Mail) && act_mail::applied(&before);
            let was = Some(before.state);
            let step = moves(press, domain, applied);
            let stepped = step.is_some();
            let moved = match step {
                Some((from, to, note)) => match store.move_act(&id, from, to, note, now).await {
                    Ok(moved) => moved,
                    Err(_) => {
                        log::warn!("agent: an act couldn't be moved in the store");
                        false
                    }
                },
                None => true,
            };
            // Read after the move, so the domain is given the act as it now stands.
            let act = if moved {
                match store.act(&id).await {
                    Ok(act) => act,
                    Err(_) => {
                        // It moved and can't be handed to its domain, so nothing is carried
                        // out: an approval has failed, and an act taken back is again what it
                        // was. A proposal the user said no to stays declined.
                        let carried = matches!(press, Press::Approve | Press::Undo);
                        let unread = Err(tools::STORE_FAILED.to_owned());
                        if stepped
                            && carried
                            && end(&store, &id, Some(press), was, unread, now)
                                .await
                                .is_err()
                        {
                            log::warn!("agent: an act couldn't be put back in the store");
                        }
                        None
                    }
                }
            } else {
                None
            };
            ui.send(move |mail| mail.agent_pressed(&id, press, now, was, act));
        });
    }

    /// Takes in that the press `press` of act `id` moved the act, which is now `act`, or that
    /// it didn't, or that the act couldn't be read (`None`). An act that moved goes to its
    /// domain, which ends the press ([`Mail::agent_act_ended`]). For one that didn't, the press
    /// is over and the acts are read again, which shows what the act had become.
    fn agent_pressed(
        &mut self,
        id: &ActId,
        press: Press,
        now: Timestamp,
        was: Option<ActState>,
        act: Option<Act>,
    ) {
        if let Some(pressed) = self.agent.acts.pressing.get_mut(id) {
            pressed.1 = was;
        }
        let Some(act) = act else {
            self.agent.acts.pressing.remove(id);
            self.agent.acts.changed();
            self.agent.stamp += 1;
            return;
        };
        match Kind::parse(&act.kind).map(Kind::domain) {
            Some(Domain::Mail) => self.agent_press_mail(act, press, now),
            Some(Domain::Draft) => self.agent_press_draft(act, press, now),
            Some(Domain::Calendar) => self.agent_press_calendar(act, press, now),
            // An act of a kind this Email doesn't know has no card to press.
            None => self.agent_act_ended(&act.id, Err(NOT_YET.to_owned())),
        }
    }

    /// Ends the press in flight for act `id`, with how it went: `Ok(None)` when it was carried
    /// out and there is nothing to add, `Ok(Some(note))` when the card should say something of
    /// it (`Took back 2 of 3`), and `Err(sentence)` when it couldn't be carried out. An error
    /// moves an approved act to failed, and one that was being undone back to done, and the
    /// sentence becomes its note. Then the chat's acts are read again and the card has its
    /// buttons back.
    ///
    /// Every `agent_press_<domain>` ends by calling this, on every path.
    pub(in crate::agent) fn agent_act_ended(
        &mut self,
        id: &ActId,
        result: Result<Option<String>, String>,
    ) {
        let (press, was) = self.agent.acts.pressing.get(id).copied().unzip();
        let was = was.flatten();
        let now = self.clock.now().timestamp();
        let (store, ui) = (self.account.loader().store, self.ui_sender());
        let id = id.clone();
        self.account.runtime().spawn(async move {
            if end(&store, &id, press, was, result, now).await.is_err() {
                log::warn!("agent: how an act ended couldn't be written to the store");
            }
            ui.send(move |mail| {
                mail.agent.acts.pressing.remove(&id);
                mail.agent.acts.changed();
                mail.agent.stamp += 1;
            });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The states `press` moves an act of `domain` from, with its change to mail `applied` or
    /// not.
    fn from(press: Press, domain: Domain, applied: bool) -> Vec<ActState> {
        let (from, _, _) = moves(press, Some(domain), applied).expect("a press that moves");
        from.to_vec()
    }

    #[test]
    fn an_approved_change_to_mail_is_taken_back_only_once_it_was_made() {
        // Approved and not yet carried out, or never: `Undo` has nothing to take back, and
        // must not say it did.
        let pending = from(Press::Undo, Domain::Mail, false);
        assert!(!pending.contains(&ActState::Approved), "{pending:?}");
        assert_eq!(pending, [ActState::Done, ActState::Doing]);
        // Carried out, as its record says: it is taken back as any other change.
        let made = from(Press::Undo, Domain::Mail, true);
        assert_eq!(made, [ActState::Done, ActState::Doing, ActState::Approved]);
        // What an approved draft or calendar proposal did can't be taken back, whatever a
        // record of theirs says.
        for domain in [Domain::Draft, Domain::Calendar] {
            for applied in [false, true] {
                let standing = from(Press::Undo, domain, applied);
                assert_eq!(standing, [ActState::Done, ActState::Doing], "{domain:?}");
            }
        }
        // An act of a kind this Email doesn't know is no change to mail.
        let (unknown, to, note) = moves(Press::Undo, None, true).expect("a press that moves");
        assert_eq!(unknown, [ActState::Done, ActState::Doing]);
        assert_eq!((to, note), (ActState::Undone, Some(UNDONE)));
    }

    /// A store of maya's with nothing in it, on a mail server that is never asked, and the
    /// folder to remove at the end.
    async fn store(tag: &str) -> (Store, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "exo-agent-press-{tag}-{}-{:?}",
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

    /// A proposal to move Figma's and Lena's renewals to the trash, in a chat of its own.
    async fn proposed(store: &Store) -> ActId {
        use exo_store::{ChatRole, ChatState, NewAct, NewChatMessage};
        let now = at(0);
        let chat = store
            .create_chat("trash the two renewals", now)
            .await
            .expect("the chat is written")
            .id;
        let mut answer = String::new();
        for (role, text, state) in [
            (ChatRole::User, "trash the two renewals", ChatState::Done),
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
            kind: "trash".to_owned(),
            state: ActState::Proposed,
            payload: serde_json::json!({
                "threads": [{ "id": "18c2a91f0b3d77e4" }, { "id": "18c3b07d5e1a9c42" }],
            }),
        };
        store
            .add_act(new, now)
            .await
            .expect("the act is written")
            .expect("the chat and the answer are there")
            .id
    }

    /// A time `minutes` after the proposal was made.
    fn at(minutes: i64) -> Timestamp {
        let made: Timestamp = "2026-12-06T09:30:00Z".parse().expect("a time");
        made + jiff::SignedDuration::from_mins(minutes)
    }

    /// Where act `id` stands and what its card says of it.
    async fn stands(store: &Store, id: &ActId) -> (ActState, Option<String>) {
        let act = store
            .act(id)
            .await
            .expect("the act is read")
            .expect("the act is there");
        (act.state, act.note)
    }

    #[test]
    fn a_press_leaves_an_act_where_it_moved_it_or_where_it_was() {
        assert_eq!(held(Some(Press::Approve), None), Some(ActState::Approved));
        assert_eq!(
            held(Some(Press::Approve), Some(ActState::Proposed)),
            Some(ActState::Approved)
        );
        assert_eq!(
            held(Some(Press::Undo), Some(ActState::Done)),
            Some(ActState::Undone)
        );
        assert_eq!(
            held(Some(Press::Decline), Some(ActState::Proposed)),
            Some(ActState::Declined)
        );
        // A press that moves nothing leaves it where it was, when that is known.
        for press in [Press::Edit, Press::Open, Press::Discard] {
            assert_eq!(
                held(Some(press), Some(ActState::Done)),
                Some(ActState::Done)
            );
            assert_eq!(held(Some(press), None), None);
        }
        assert_eq!(held(None, Some(ActState::Done)), None);
    }

    #[tokio::test]
    async fn what_an_approval_says_is_not_written_over_an_act_taken_back_meanwhile() {
        let (store, dir) = store("approve-undone").await;
        let id = proposed(&store).await;
        // The user approves it, and the press moves it.
        let (from, to, note) =
            moves(Press::Approve, Some(Domain::Mail), false).expect("a press that moves");
        assert!(
            store
                .move_act(&id, from, to, note, at(1))
                .await
                .expect("the act is moved")
        );
        // While the move to the trash is carried out, its record says it was made, and the
        // account's other tab takes it back.
        let (from, to, note) =
            moves(Press::Undo, Some(Domain::Mail), true).expect("a press that moves");
        assert!(
            store
                .move_act(&id, from, to, note, at(2))
                .await
                .expect("the act is moved")
        );
        assert_eq!(
            stands(&store, &id).await,
            (ActState::Undone, Some(UNDONE.to_owned()))
        );

        // The approval ends with something to say. The act isn't approved any more, so the
        // card goes on saying it was taken back.
        let said = Ok(Some("Moved 2 threads to Trash".to_owned()));
        end(
            &store,
            &id,
            Some(Press::Approve),
            Some(ActState::Proposed),
            said,
            at(3),
        )
        .await
        .expect("the store is written");
        assert_eq!(
            stands(&store, &id).await,
            (ActState::Undone, Some(UNDONE.to_owned()))
        );
        // And one that ends with an error doesn't make it failed, or say why over `Undone`.
        let failed = Err("Couldn't reach the mail server.".to_owned());
        end(
            &store,
            &id,
            Some(Press::Approve),
            Some(ActState::Proposed),
            failed,
            at(4),
        )
        .await
        .expect("the store is written");
        assert_eq!(
            stands(&store, &id).await,
            (ActState::Undone, Some(UNDONE.to_owned()))
        );
        drop(store);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn what_a_press_says_is_written_on_an_act_that_is_where_the_press_left_it() {
        let (store, dir) = store("approve-noted").await;
        let id = proposed(&store).await;
        let (from, to, note) =
            moves(Press::Approve, Some(Domain::Mail), false).expect("a press that moves");
        assert!(
            store
                .move_act(&id, from, to, note, at(1))
                .await
                .expect("the act is moved")
        );
        let said = Ok(Some("Moved 2 threads to Trash".to_owned()));
        end(
            &store,
            &id,
            Some(Press::Approve),
            Some(ActState::Proposed),
            said,
            at(2),
        )
        .await
        .expect("the store is written");
        assert_eq!(
            stands(&store, &id).await,
            (
                ActState::Approved,
                Some("Moved 2 threads to Trash".to_owned())
            )
        );
        // Nothing to say changes nothing.
        end(&store, &id, Some(Press::Approve), None, Ok(None), at(3))
            .await
            .expect("the store is written");
        assert_eq!(stands(&store, &id).await.0, ActState::Approved);
        // With no press known to be in flight, a note goes on the act as it stands.
        let late = Ok(Some("Sent".to_owned()));
        end(&store, &id, None, None, late, at(4))
            .await
            .expect("the store is written");
        assert_eq!(
            stands(&store, &id).await,
            (ActState::Approved, Some("Sent".to_owned()))
        );
        // An approval that couldn't be carried out has failed, and says why.
        let failed = Err("Couldn't reach the mail server.".to_owned());
        end(&store, &id, Some(Press::Approve), None, failed, at(5))
            .await
            .expect("the store is written");
        assert_eq!(
            stands(&store, &id).await,
            (
                ActState::Failed,
                Some("Couldn't reach the mail server.".to_owned())
            )
        );
        drop(store);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_proposal_is_decided_once_and_the_other_presses_move_nothing() {
        for applied in [false, true] {
            assert_eq!(
                moves(Press::Approve, Some(Domain::Mail), applied),
                Some((PROPOSED, ActState::Approved, None))
            );
            assert_eq!(
                moves(Press::Decline, Some(Domain::Draft), applied),
                Some((PROPOSED, ActState::Declined, Some(DECLINED)))
            );
            for press in [Press::Edit, Press::Open, Press::Discard] {
                assert_eq!(moves(press, Some(Domain::Draft), applied), None);
            }
        }
    }
}
