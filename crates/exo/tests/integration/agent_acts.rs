//! What the agent does, end to end, with Claude Code played by the scripted stand-in
//! ([`mock_servers::agent::Script`]): a run that stars threads or marks them read changes them
//! on Gmail and leaves a card with `Undo`, `Undo` takes back what still stands and says how
//! much that was, a card is still there after a relaunch, and deleting a chat takes its acts
//! with it. And what it can't do: on a device where the user hasn't let it act, which is every
//! device until they do, the tools that change anything aren't there to be called. A proposal's
//! card shows all it has, uncut, and can't be answered until the run that made it has ended.

use crate::support;

use egui::Key;
use exo_store::Mutation;
use mock_servers::agent::Script;
use serde_json::json;
use support::{Fixture, agent::*};

/// What the user asks.
const STAR: &str = "star the two renewals";
/// What the agent answers once it has.
const STARRED: &str = "Starred both renewals.";
/// The card of the two threads starred, while that stands.
const CARD: &str = "act: Starred 2 threads | - | Undo";

/// Lets the agent act on this device, as the view's switch does.
fn let_it_act(app: &mut Fixture) {
    app.mail_mut()
        .account_mut()
        .update_device_settings(|device| device.agent_may_act = true);
    app.settle();
}

/// A run that stars the threads `figma` and `lena` and says so.
fn stars(figma: &str, lena: &str) -> Script {
    Script::new()
        .call("star_threads", json!({ "thread_ids": [figma, lena] }))
        .answer(STARRED)
}

/// The app with the two renewals in the inbox, the agent let to act, the view up, and
/// [`STAR`] asked and answered by a run that starred both. Returns it with the stand-ins and
/// the ids of Figma's and Lena's threads.
fn starred(name: &str) -> (Fixture, support::ai::StandIns, String, String) {
    let (mut app, stand_ins, figma, lena) = with_renewals(name);
    let_it_act(&mut app);
    stand_ins.plays(&stars(&figma, &lena));
    app.key(Key::Num3);
    ask(&mut app, STAR);
    (app, stand_ins, figma, lena)
}

/// Whether a message of thread `id` has the label `label` on Gmail.
fn on_gmail(app: &Fixture, id: &str, label: &str) -> bool {
    let gmail = app.gmail();
    app.block_on(async {
        gmail
            .gmail()
            .thread(id, gmail::Format::Minimal, &[])
            .await
            .expect("threads.get")
            .messages
            .into_iter()
            .any(|message| message.label_ids.iter().any(|on| on == label))
    })
}

/// The transcript's lines that are act cards.
fn act_lines(app: &Fixture) -> Vec<String> {
    app.mail()
        .agent_transcript()
        .into_iter()
        .filter(|line| line.starts_with("act: "))
        .collect()
}

/// The chat's acts, as the store has them.
fn acts(app: &Fixture) -> Vec<(String, String)> {
    app.mail().agent_acts()
}

#[test]
fn a_run_that_stars_threads_shows_a_card_and_stars_them_on_gmail() {
    let (app, stand_ins, figma, lena) = starred("agent-acts-star");

    assert_eq!(
        app.mail().agent_transcript(),
        [
            STAR.to_owned(),
            "steps: Starred 2 threads".to_owned(),
            format!("text: {STARRED}"),
            CARD.to_owned(),
        ]
    );
    assert_eq!(acts(&app), [("star".to_owned(), "done".to_owned())]);
    // The card's button is drawn, under the answer.
    assert!(app.mail().agent_button("act-0-undo").is_some());
    assert_eq!(app.mail().agent_button("act-1-undo"), None);
    for thread in [&figma, &lena] {
        assert!(on_gmail(&app, thread, "STARRED"), "{thread} on Gmail");
    }

    // The run was offered the tools that act, after the ones that only look, and what it was
    // told came back from Email: the act and one sentence.
    let tools = stand_ins.agent_tools();
    assert!(tools.iter().any(|tool| tool == "search_mail"), "{tools:?}");
    assert!(tools.iter().any(|tool| tool == "star_threads"), "{tools:?}");
    assert!(tools.iter().any(|tool| tool == "mark_read"), "{tools:?}");
    let results = stand_ins.agent_results();
    let [told] = results.as_slice() else {
        panic!("one call, not {}", results.len());
    };
    assert_eq!(told["data"]["did"], json!("Starred 2 threads."), "{told}");
    assert!(told["data"]["act"].is_string(), "{told}");
}

#[test]
fn undo_unstars_the_threads_and_the_card_says_so() {
    let (mut app, _stand_ins, figma, lena) = starred("agent-acts-undo");
    app.click(button(&app, "act-0-undo"));

    assert_eq!(act_lines(&app), ["act: Starred 2 threads | Undone | "]);
    assert_eq!(acts(&app), [("star".to_owned(), "undone".to_owned())]);
    assert_eq!(
        app.mail().agent_button("act-0-undo"),
        None,
        "nothing is left to undo"
    );
    for thread in [&figma, &lena] {
        assert!(!on_gmail(&app, thread, "STARRED"), "{thread} on Gmail");
        assert!(on_gmail(&app, thread, "INBOX"), "{thread} is where it was");
    }
}

#[test]
fn undo_leaves_a_thread_the_user_has_unstarred_since() {
    let (mut app, _stand_ins, figma, lena) = starred("agent-acts-undo-part");
    // The user takes Lena's star off by hand. Only what still shows the agent's change is the
    // agent's to take back.
    app.mail()
        .account()
        .apply(std::slice::from_ref(&lena), Mutation::Unstar, None);
    app.settle();
    assert!(!on_gmail(&app, &lena, "STARRED"));
    assert_eq!(act_lines(&app), [CARD], "the card doesn't know yet");

    app.click(button(&app, "act-0-undo"));
    assert_eq!(
        act_lines(&app),
        ["act: Starred 2 threads | Took back 1 of 2 | "]
    );
    assert_eq!(acts(&app), [("star".to_owned(), "undone".to_owned())]);
    assert!(!on_gmail(&app, &figma, "STARRED"));
    assert!(!on_gmail(&app, &lena, "STARRED"));
}

#[test]
fn undo_pressed_twice_quickly_undoes_once() {
    let (mut app, _stand_ins, figma, lena) = starred("agent-acts-undo-twice");
    let undo = button(&app, "act-0-undo");
    // Two clicks where the button is, the second before the first has been carried out.
    app.click_now(undo);
    app.click_now(undo);
    app.settle();

    // A second undo would have found nothing starred, and said it took back none.
    assert_eq!(act_lines(&app), ["act: Starred 2 threads | Undone | "]);
    assert_eq!(acts(&app), [("star".to_owned(), "undone".to_owned())]);
    assert!(!on_gmail(&app, &figma, "STARRED"));
    assert!(!on_gmail(&app, &lena, "STARRED"));
    // And a click where it was does nothing more.
    app.click(undo);
    assert_eq!(act_lines(&app), ["act: Starred 2 threads | Undone | "]);
}

#[test]
fn until_the_user_lets_it_the_agent_can_only_look() {
    let (mut app, stand_ins, figma, lena) = with_renewals("agent-acts-read-only");
    assert!(
        !app.mail().account().device_settings().agent_may_act,
        "read only until the user says otherwise"
    );
    // A run that tries to star anyway: a mail told it to, or it made the tool's name up.
    stand_ins.plays(&stars(&figma, &lena));
    app.key(Key::Num3);
    ask(&mut app, STAR);

    // It was never offered the tool.
    let tools = stand_ins.agent_tools();
    assert_eq!(tools.len(), 10, "{tools:?}");
    for acting in ["star_threads", "mark_read"] {
        assert!(tools.iter().all(|tool| tool != acting), "{tools:?}");
    }
    // And calling it by name did nothing: no act, no card, nothing starred.
    assert!(acts(&app).is_empty());
    assert_eq!(act_lines(&app), Vec::<String>::new());
    assert_eq!(app.mail().agent_button("act-0-undo"), None);
    for thread in [&figma, &lena] {
        assert!(!on_gmail(&app, thread, "STARRED"), "{thread} on Gmail");
        assert!(on_gmail(&app, thread, "UNREAD"), "{thread} on Gmail");
    }
}

#[test]
fn a_card_is_still_there_after_a_relaunch_and_its_undo_works() {
    let (mut app, stand_ins, figma, lena) = starred("agent-acts-relaunch");
    app.relaunch();
    app.with_ai_again(&stand_ins);
    app.key(Key::Num3);
    app.click(button(&app, "chat-0"));
    assert_eq!(
        app.mail().agent_transcript(),
        [
            STAR.to_owned(),
            "steps: Starred 2 threads".to_owned(),
            format!("text: {STARRED}"),
            CARD.to_owned(),
        ]
    );

    app.click(button(&app, "act-0-undo"));
    assert_eq!(act_lines(&app), ["act: Starred 2 threads | Undone | "]);
    assert!(!on_gmail(&app, &figma, "STARRED"));
    assert!(!on_gmail(&app, &lena, "STARRED"));
    assert_eq!(stand_ins.started(), 1, "undoing asks the agent nothing");
}

#[test]
fn deleting_a_chat_takes_its_acts_with_it_and_undoes_nothing() {
    let (mut app, stand_ins, figma, lena) = starred("agent-acts-delete");
    let title = app.mail().agent_chats().remove(0);
    pick_for(&mut app, &title, "chat-delete");
    app.key(Key::Enter);

    assert_eq!(app.mail().agent_chats(), Vec::<String>::new());
    assert_eq!(app.mail().agent_transcript(), ["suggestions"]);
    assert!(acts(&app).is_empty());
    assert_eq!(app.mail().agent_button("act-0-undo"), None);
    // What the agent did stays done.
    assert!(on_gmail(&app, &figma, "STARRED"));
    assert!(on_gmail(&app, &lena, "STARRED"));

    // A new chat's first act is its first card: nothing of the deleted chat's is left to
    // count before it.
    stand_ins.plays(
        &Script::new()
            .call(
                "star_threads",
                json!({ "thread_ids": [figma], "starred": false }),
            )
            .answer("Took Figma's star off."),
    );
    ask(&mut app, "unstar the Figma one");
    assert_eq!(act_lines(&app), ["act: Unstarred 1 thread | - | Undo"]);
    assert_eq!(acts(&app), [("star".to_owned(), "done".to_owned())]);
    assert!(!on_gmail(&app, &figma, "STARRED"));
    assert!(on_gmail(&app, &lena, "STARRED"));
}

#[test]
fn marking_threads_read_is_undone_back_to_unread() {
    let (mut app, stand_ins, figma, lena) = with_renewals("agent-acts-read");
    let_it_act(&mut app);
    stand_ins.plays(
        &Script::new()
            .call("mark_read", json!({ "thread_ids": [figma, lena] }))
            .answer("Marked both read."),
    );
    app.key(Key::Num3);
    ask(&mut app, "mark the renewals read");
    assert_eq!(act_lines(&app), ["act: Marked 2 threads read | - | Undo"]);
    assert_eq!(acts(&app), [("read".to_owned(), "done".to_owned())]);
    for thread in [&figma, &lena] {
        assert!(!on_gmail(&app, thread, "UNREAD"), "{thread} on Gmail");
    }

    app.click(button(&app, "act-0-undo"));
    assert_eq!(act_lines(&app), ["act: Marked 2 threads read | Undone | "]);
    for thread in [&figma, &lena] {
        assert!(on_gmail(&app, thread, "UNREAD"), "{thread} on Gmail");
    }
}

#[test]
fn a_proposal_s_buttons_wait_until_the_answer_has_finished() {
    /// What a card that asks says while its buttons are held back.
    const WAITING: &str = "Waiting for the answer to finish";
    let (mut app, stand_ins, figma, lena) = with_renewals("agent-acts-wait");
    let_it_act(&mut app);
    // The run proposes, and then goes on working: it hasn't said yet what it proposed or why.
    stand_ins.plays(
        &Script::new()
            .call("propose_trash", json!({ "thread_ids": [figma, lena] }))
            .say(LOOKING)
            .hold()
            .answer("Both are ready to go to Trash when you say so."),
    );
    app.key(Key::Num3);
    ask_and_hold(&mut app, &stand_ins, "move the two renewals to the trash");
    app.run_until("the proposal's card", |app| !act_lines(app).is_empty());
    assert!(app.mail().agent_running(), "the run is still under way");
    assert_eq!(acts(&app), [("trash".to_owned(), "proposed".to_owned())]);

    // The card is there, whole, and says why it has no buttons yet.
    let cards = act_lines(&app);
    let [card] = cards.as_slice() else {
        panic!("one card, not {}", cards.len());
    };
    assert!(card.ends_with(&format!(" | {WAITING} | ")), "{card}");
    for press in ["approve", "decline", "edit"] {
        let name = format!("act-0-{press}");
        assert_eq!(app.mail().agent_button(&name), None, "{name}");
    }
    let while_waiting = whole_lines(&app, 0);

    // Once the answer has ended, the card asks: its buttons are drawn, it says nothing of
    // waiting, and it shows what it showed before, still whole.
    stand_ins.release();
    app.run_until("the run to end", |app| !app.mail().agent_running());
    app.settle();
    let cards = act_lines(&app);
    let [card] = cards.as_slice() else {
        panic!("one card, not {}", cards.len());
    };
    assert!(!card.contains(WAITING), "{card}");
    assert!(app.mail().agent_button("act-0-approve").is_some());
    assert!(app.mail().agent_button("act-0-decline").is_some());
    assert_eq!(whole_lines(&app, 0), while_waiting);
    // Waiting carried nothing out.
    assert_eq!(acts(&app), [("trash".to_owned(), "proposed".to_owned())]);
    for thread in [&figma, &lena] {
        assert!(on_gmail(&app, thread, "INBOX"), "{thread} is where it was");
        assert!(!on_gmail(&app, thread, "TRASH"), "{thread} on Gmail");
    }
}
