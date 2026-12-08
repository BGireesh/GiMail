//! How working with the agent goes, end to end, with Claude Code played by the scripted
//! stand-in ([`mock_servers::agent::Script`]): the header's `Read only` switch, which is on
//! until the user turns it off and asks before it does; what the empty box says in each mode;
//! the follow-ups an answer offers under itself; the toast and the rail's dot for a run that
//! ended while the user was elsewhere; and what a later question's run is told of what Email
//! did after an earlier answer.

use crate::support;

use egui::{Key, Pos2};
use egui_kittest::Harness;
use exo::App;
use mock_servers::agent::Script;
use serde_json::json;
use support::{
    Fixture,
    agent::*,
    device::{self, Device},
};

/// The rail's Mail row at 1280×800.
const RAIL_MAIL: Pos2 = Pos2::new(20.0, 83.0);
/// What the user asks.
const STAR: &str = "star the two renewals";
/// What the agent answers once it has.
const STARRED: &str = "Starred both renewals.";
/// What the prompt that lets the agent act asks, and says under it.
const LET: &str = "Let the agent make changes?";
const LET_TEXT: &str = "It can label, snooze, star and mark mail, write drafts and add notes on its own. Each shows as a card you can undo.\nSending, deleting and calendar changes always ask you first.";
/// What the empty box says while the agent can only look, and while it may act.
const HINT: &str = "Ask about your mail and calendar…";
const HINT_ACT: &str = "Ask about your mail or hand over a job…";
/// An answer that offers three things to do next.
const OFFERS: &str = "Two renewals are waiting on you.\n[[next:Draft a reply to Lena]]\n[[next:Star both renewals]]\n[[next:Show Figma's invoice]]";

/// A run that stars the threads `figma` and `lena` and says so.
fn stars(figma: &str, lena: &str) -> Script {
    Script::new()
        .call("star_threads", json!({ "thread_ids": [figma, lena] }))
        .answer(STARRED)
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

/// The transcript's lines that are an answer's follow-ups.
fn next_lines(app: &Fixture) -> Vec<String> {
    app.mail()
        .agent_transcript()
        .into_iter()
        .filter(|line| line.starts_with("next: "))
        .collect()
}

/// Turns the `Read only` switch off, as the user does: a click on it, and `Allow`.
fn allow(app: &mut Fixture) {
    app.click(button(app, "may-act"));
    assert_eq!(
        app.mail().agent_prompt(),
        Some((LET.to_owned(), LET_TEXT.to_owned()))
    );
    // `Cancel` is selected. Tab moves to `Allow`.
    app.key(Key::Tab);
    app.key(Key::Enter);
    assert_eq!(app.mail().agent_prompt(), None);
}

/// Leaves the view for Mail by the rail's first row, while a run goes on.
fn to_mail(app: &mut Fixture) {
    app.click_now(RAIL_MAIL);
    app.harness.run_steps(2);
    assert!(
        !app.mail().agent_open(),
        "the rail's Mail row closes the view"
    );
}

#[test]
fn the_agent_starts_read_only_and_a_run_that_tries_to_star_changes_nothing() {
    let (mut app, stand_ins, figma, lena) = with_renewals("agent-flow-read-only");
    assert!(app.mail().agent_read_only());
    // A run that tries to star anyway: a mail told it to, or it made the tool's name up.
    stand_ins.plays(&stars(&figma, &lena));
    app.key(Key::Num3);
    assert!(app.mail().agent_button("may-act").is_some());
    assert_eq!(app.mail().agent_hint(), HINT);
    ask(&mut app, STAR);

    let tools = stand_ins.agent_tools();
    assert!(tools.iter().all(|tool| tool != "star_threads"), "{tools:?}");
    // The call was answered with an error, and no result.
    let replies = stand_ins.agent_replies();
    let [reply] = replies.as_slice() else {
        panic!("one call, not {}", replies.len());
    };
    assert!(reply["error"].is_object(), "{reply}");
    assert!(reply.get("result").is_none(), "{reply}");
    assert!(app.mail().agent_acts().is_empty());
    for thread in [&figma, &lena] {
        assert!(!on_gmail(&app, thread, "STARRED"), "{thread} on Gmail");
    }
}

#[test]
fn the_switch_asks_before_the_agent_may_act() {
    let (mut app, stand_ins, figma, lena) = with_renewals("agent-flow-switch");
    app.key(Key::Num3);

    // `Cancel` is selected, so Enter changes nothing.
    app.click(button(&app, "may-act"));
    assert_eq!(
        app.mail().agent_prompt(),
        Some((LET.to_owned(), LET_TEXT.to_owned()))
    );
    assert!(app.mail().agent_read_only(), "not before the user says so");
    app.key(Key::Enter);
    assert_eq!(app.mail().agent_prompt(), None);
    assert!(app.mail().agent_read_only(), "Cancel leaves it on");
    assert_eq!(app.mail().agent_hint(), HINT);
    // Escape cancels too.
    app.click(button(&app, "may-act"));
    app.key(Key::Escape);
    assert_eq!(app.mail().agent_prompt(), None);
    assert!(app.mail().agent_read_only());
    assert!(app.mail().agent_open(), "Escape answered the prompt only");

    allow(&mut app);
    assert!(!app.mail().agent_read_only());
    assert_eq!(app.mail().agent_hint(), HINT_ACT);

    // The next question's run can star.
    stand_ins.plays(&stars(&figma, &lena));
    ask(&mut app, STAR);
    let tools = stand_ins.agent_tools();
    assert!(tools.iter().any(|tool| tool == "star_threads"), "{tools:?}");
    assert_eq!(
        app.mail().agent_acts(),
        [("star".to_owned(), "done".to_owned())]
    );
    for thread in [&figma, &lena] {
        assert!(on_gmail(&app, thread, "STARRED"), "{thread} on Gmail");
    }
}

#[test]
fn turning_read_only_back_on_asks_nothing_and_takes_the_tools_away() {
    let (mut app, stand_ins, figma, lena) = with_renewals("agent-flow-back-on");
    let_it_act(&mut app);
    app.key(Key::Num3);
    assert_eq!(app.mail().agent_hint(), HINT_ACT);

    app.click(button(&app, "may-act"));
    assert_eq!(app.mail().agent_prompt(), None, "nothing to ask");
    assert!(app.mail().agent_read_only());
    assert_eq!(app.mail().agent_hint(), HINT);

    stand_ins.plays(&stars(&figma, &lena));
    ask(&mut app, STAR);
    let tools = stand_ins.agent_tools();
    for acting in ["star_threads", "mark_read"] {
        assert!(tools.iter().all(|tool| tool != acting), "{tools:?}");
    }
    assert!(app.mail().agent_acts().is_empty());
    for thread in [&figma, &lena] {
        assert!(!on_gmail(&app, thread, "STARRED"), "{thread} on Gmail");
    }
}

#[test]
fn what_the_switch_was_set_to_is_still_so_after_a_relaunch() {
    let (mut app, stand_ins, _figma, _lena) = with_renewals("agent-flow-relaunch");
    app.key(Key::Num3);
    allow(&mut app);
    assert!(!app.mail().agent_read_only());

    app.relaunch();
    app.with_ai_again(&stand_ins);
    assert!(!app.mail().agent_read_only());
    app.key(Key::Num3);
    assert_eq!(app.mail().agent_hint(), HINT_ACT);
}

/// The page that shows.
fn shown<'a>(app: &'a Harness<'_, App>) -> &'a exo::Mail {
    app.state().mail().expect("an account's mail shows")
}

#[test]
fn each_account_s_tab_has_its_own_switch() {
    let on_screen = |app: &App, email: &str| {
        app.mail().is_some_and(|mail| {
            mail.account().email() == email && !mail.inbox().threads().is_empty()
        })
    };
    let device = Device::new("agent-flow-two-accounts");
    device.sign_in();
    device.sign_in_as(Some(device::BEA));
    let mut app = device.launch(device::approving());
    device::run_until(&mut app, "Bea's inbox", |app| on_screen(app, device::BEA));
    let stand_ins = support::ai::stand_ins(
        &device.dir.join("ai"),
        &device.server.url(),
        device.runtime.handle().clone(),
        app.ctx.clone(),
        exo_ai::Tool::Claude,
        exo_ai::tools::ASK_LIMIT,
    );
    app.state_mut().set_ai(stand_ins.ai().clone());
    device::settle(&mut app);

    // Bea lets the agent act.
    device::press(&mut app, Key::Num3);
    device::settle(&mut app);
    assert!(shown(&app).agent_read_only());
    let switch = shown(&app)
        .agent_button("may-act")
        .expect("the switch is drawn")
        .center();
    device::click(&mut app, switch);
    device::settle(&mut app);
    assert!(shown(&app).agent_prompt().is_some());
    device::press(&mut app, Key::Tab);
    device::press(&mut app, Key::Enter);
    device::settle(&mut app);
    assert!(!shown(&app).agent_read_only());
    device::press(&mut app, Key::Escape);
    device::press(&mut app, Key::Escape);
    assert!(!shown(&app).agent_open());

    // Maya's agent can still only look.
    device::press_with(&mut app, Key::Num1, device::CTRL);
    device::run_until(&mut app, "Maya's inbox", |app| {
        on_screen(app, device::EMAIL)
    });
    device::settle(&mut app);
    device::press(&mut app, Key::Num3);
    device::settle(&mut app);
    assert!(shown(&app).agent_open());
    assert!(shown(&app).agent_read_only());
    assert_eq!(shown(&app).agent_hint(), HINT);
    device::press(&mut app, Key::Escape);
    device::press(&mut app, Key::Escape);

    // And Bea's still may act.
    device::press_with(&mut app, Key::Num2, device::CTRL);
    device::run_until(&mut app, "Bea's inbox", |app| on_screen(app, device::BEA));
    device::settle(&mut app);
    assert!(!shown(&app).agent_read_only());
}

#[test]
fn an_answer_s_follow_ups_are_buttons_and_the_one_pressed_is_sent() {
    let (mut app, stand_ins) = asking("agent-flow-next", &Script::new().answer(OFFERS));
    ask(&mut app, QUESTION);

    // Three buttons, and nothing of the marks in what the answer says.
    assert_eq!(
        app.mail().agent_transcript(),
        [
            QUESTION,
            "text: Two renewals are waiting on you.",
            "next: Draft a reply to Lena | Star both renewals | Show Figma's invoice",
        ]
    );
    for name in ["next-0", "next-1", "next-2"] {
        assert!(app.mail().agent_button(name).is_some(), "{name}");
    }
    assert_eq!(app.mail().agent_button("next-3"), None);

    // The second is sent as a question. While its run goes there is nothing to press.
    stand_ins.plays(
        &Script::new()
            .say(LOOKING)
            .hold()
            .answer("Both are yours to star: I can only look.\n[[next:Open the lease thread]]"),
    );
    app.click_now(button(&app, "next-1"));
    app.run_until("the follow-up's run", |app| app.mail().agent_running());
    app.run_until("the stand-in to hold", |_| stand_ins.is_held());
    let transcript = app.mail().agent_transcript();
    assert!(
        transcript.contains(&"Star both renewals".to_owned()),
        "{transcript:?}"
    );
    assert_eq!(next_lines(&app), Vec::<String>::new());
    assert_eq!(app.mail().agent_button("next-0"), None);

    // Afterwards only the new answer's show.
    stand_ins.release();
    app.run_until("the run to end", |app| !app.mail().agent_running());
    app.settle();
    assert_eq!(next_lines(&app), ["next: Open the lease thread"]);
    assert!(app.mail().agent_button("next-0").is_some());
    assert_eq!(app.mail().agent_button("next-1"), None);
    assert!(stand_ins.agent_stdin().contains("Star both renewals"));
}

#[test]
fn a_fourth_follow_up_is_left_out_and_a_long_one_is_cut() {
    let long = "Draft a short reply to Lena about the lease renewal and its new term ".repeat(3);
    assert!(long.chars().count() >= 200);
    let answer = format!(
        "Done.\n[[next:{long}]]\n[[next:Star both renewals]]\n[[next:Show Figma's invoice]]\n[[next:Archive the lot]]"
    );
    let (mut app, _stand_ins) = asking("agent-flow-next-most", &Script::new().answer(&answer));
    ask(&mut app, QUESTION);

    let lines = next_lines(&app);
    let [line] = lines.as_slice() else {
        panic!("one row of follow-ups, not {}", lines.len());
    };
    let offered: Vec<&str> = line
        .strip_prefix("next: ")
        .expect("a row of follow-ups")
        .split(" | ")
        .collect();
    let [first, second, third] = offered.as_slice() else {
        panic!("three follow-ups, not {}", offered.len());
    };
    assert!(first.chars().count() <= 60, "{first:?}");
    assert!(long.starts_with(first), "{first:?}");
    assert_eq!(
        [*second, *third],
        ["Star both renewals", "Show Figma's invoice"]
    );
    assert_eq!(app.mail().agent_button("next-3"), None);
    let transcript = app.mail().agent_transcript();
    assert!(
        transcript.iter().all(|line| !line.contains("[[next")),
        "{transcript:?}"
    );
}

#[test]
fn a_run_that_ends_while_the_user_is_in_mail_leaves_a_toast_and_a_dot() {
    let script = Script::new().say(LOOKING).hold().answer(NOTHING);
    let (mut app, stand_ins) = asking("agent-flow-toast", &script);
    ask_and_hold(&mut app, &stand_ins, QUESTION);
    to_mail(&mut app);
    assert!(!app.mail().agent_dot(), "nothing has ended yet");

    stand_ins.release();
    app.run_until("the toast", |app| app.mail().toast_text().is_some());
    assert_eq!(
        app.mail().toast_text(),
        Some(format!("Agent finished: {TITLE}").as_str())
    );
    assert!(app.mail().agent_dot());
    assert_eq!(app.mail().agent_unseen(), 1);
    app.settle();
    assert!(app.mail().agent_dot(), "until the chat is shown");

    // `3` comes back to the chat, which is then seen.
    app.key(Key::Num3);
    assert!(app.mail().agent_open());
    let transcript = app.mail().agent_transcript();
    assert_eq!(transcript.first().map(String::as_str), Some(QUESTION));
    assert!(
        transcript
            .last()
            .is_some_and(|line| line.starts_with("text: ") && line.ends_with(NOTHING)),
        "{transcript:?}"
    );
    assert!(!app.mail().agent_dot());
    assert_eq!(app.mail().agent_unseen(), 0);
}

#[test]
fn a_run_that_ends_while_its_chat_shows_leaves_neither() {
    let (mut app, _stand_ins) = asking("agent-flow-seen", &Script::new().answer(NOTHING));
    ask(&mut app, QUESTION);
    assert_eq!(app.mail().toast_text(), None);
    assert!(!app.mail().agent_dot());
    assert_eq!(app.mail().agent_unseen(), 0);
}

#[test]
fn a_run_that_left_something_to_approve_says_the_agent_is_waiting() {
    const TRASH: &str = "move the two renewals to the trash";
    let (mut app, stand_ins, figma, lena) = with_renewals("agent-flow-waiting");
    let_it_act(&mut app);
    stand_ins.plays(
        &Script::new()
            .say(LOOKING)
            .hold()
            .call("propose_trash", json!({ "thread_ids": [figma, lena] }))
            .answer("Both are ready to go to Trash when you say so."),
    );
    app.key(Key::Num3);
    ask_and_hold(&mut app, &stand_ins, TRASH);
    to_mail(&mut app);

    stand_ins.release();
    app.run_until("the toast", |app| app.mail().toast_text().is_some());
    assert_eq!(
        app.mail().toast_text(),
        Some(format!("Agent is waiting for you: {TRASH}").as_str())
    );
    assert!(app.mail().agent_dot());
    app.settle();
    for thread in [&figma, &lena] {
        assert!(on_gmail(&app, thread, "INBOX"), "{thread} is where it was");
    }

    app.key(Key::Num3);
    assert_eq!(
        app.mail().agent_acts(),
        [("trash".to_owned(), "proposed".to_owned())]
    );
    assert!(!app.mail().agent_dot());
}

#[test]
fn a_follow_up_s_run_is_told_what_email_did_after_the_answer_before() {
    let (mut app, stand_ins, figma, lena) = with_renewals("agent-flow-told");
    let_it_act(&mut app);
    stand_ins.plays(&stars(&figma, &lena));
    app.key(Key::Num3);
    ask(&mut app, STAR);
    assert!(
        !stand_ins.agent_stdin().contains("Email did:"),
        "nothing had been done before the first question"
    );

    stand_ins.plays(&Script::new().answer("Figma's and Lena's."));
    ask(&mut app, "which ones did you star?");
    let given = stand_ins.agent_stdin();
    // The heading over it has letters made for this run, which its instructions name: the
    // heading on the command line is the one in the turns, to the letter.
    let instructions = stand_ins.agent_args().join("\n");
    let heading: String = instructions
        .split_once("[Email's record ")
        .map(|(_, after)| after.chars().take_while(|c| *c != ']').collect())
        .expect("the instructions name the heading");
    let heading = format!("[Email's record {heading}]");
    assert!(
        heading.ends_with(": what Email did or proposed after this answer]"),
        "{heading}"
    );
    assert_eq!(given.matches(heading.as_str()).count(), 1, "{given}");
    assert!(
        !given.contains("[What Email did or proposed after this answer]"),
        "{given}"
    );
    assert!(given.contains("Email did: Starred 2 threads."), "{given}");
    let headed = given.find(heading.as_str()).expect("the heading");
    assert!(
        headed < given.find("Email did:").expect("what Email did"),
        "{given}"
    );
    // After the answer it was done for, and before the new question.
    let (answered, told, asked) = (
        given.find(STARRED).expect("the first answer"),
        given.find("Email did:").expect("what Email did"),
        given
            .rfind("which ones did you star?")
            .expect("the question"),
    );
    assert!(answered < told && told < asked, "{given}");
}
