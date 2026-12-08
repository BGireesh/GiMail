//! What the Agent view's tests share: the two renewals in the inbox and the scripts about them,
//! asking a question and waiting (or not) for the run, the view's buttons, cards and chats by
//! name, and keys and clicks given to the app a frame at a time.

use egui::{Event, Key, Modifiers, OutputCommand, Pos2, Rect};
use gmail::mime::{Email, Mailbox};
use mock_servers::agent::Script;
use serde_json::json;

use super::{Fixture, ai::StandIns, start};

/// Whose mailbox the fixture is.
pub const ME: &str = "maya@brightmoor.co";
/// What the user asks.
pub const QUESTION: &str = "are there renewal emails I haven't responded to?";
/// The title a chat that starts with [`QUESTION`] gets.
pub const TITLE: &str = "are there renewal emails I haven't…";
/// What the agent says while it looks.
pub const LOOKING: &str = "Looking for renewals.";
/// What it answers when it cites nothing.
pub const NOTHING: &str = "Nothing about a renewal is waiting for you.";
/// The subjects of the two renewals.
pub const FIGMA: &str = "Your plan renews Dec 14";
pub const LENA: &str = "Re: lease renewal";
/// Command, as a Mac's keyboard sends it.
pub const COMMAND: Modifiers = Modifiers::MAC_CMD.plus(Modifiers::COMMAND);

/// Figma's renewal notice.
pub fn figma() -> Email {
    Email {
        from: Some(Mailbox::new("Figma", "billing@figma.com")),
        to: vec![Mailbox::address(ME)],
        subject: FIGMA.into(),
        text: Some("Your Professional plan renews on Dec 14 for $180.".into()),
        message_id: Some("renewal-1214@figma.com".into()),
        ..Email::default()
    }
}

/// Lena Ortiz about the lease.
pub fn lena() -> Email {
    Email {
        from: Some(Mailbox::new("Lena Ortiz", "lena@ortizproperty.com")),
        to: vec![Mailbox::address(ME)],
        subject: LENA.into(),
        text: Some("Can you confirm the new term by Friday?".into()),
        message_id: Some("CAF3k9-lease@mail.ortizproperty.com".into()),
        ..Email::default()
    }
}

/// Delivers `email` with `labels` and syncs.
pub fn deliver(app: &mut Fixture, email: &Email, labels: &[&str]) {
    let delivery =
        json!({ "raw": gmail::wire::encode_base64url(&email.to_rfc822()), "labelIds": labels });
    let url = app.mock_url().join("__mock/deliver").expect("a URL");
    app.block_on(async {
        reqwest::Client::new()
            .post(url)
            .json(&delivery)
            .send()
            .await?
            .error_for_status()
    })
    .expect("delivered");
    app.sync();
}

/// The id of the thread in the list that shows whose subject is `subject`.
pub fn thread_of(app: &Fixture, subject: &str) -> String {
    app.mail()
        .inbox()
        .threads()
        .iter()
        .find(|row| row.subject == subject)
        .map(|row| row.id.clone())
        .unwrap_or_else(|| panic!("no thread is called {subject:?}"))
}

/// The app with Claude Code's stand-in chosen and the two renewals in the inbox. Returns it
/// with the stand-ins and the ids of Figma's and Lena's threads.
pub fn with_renewals(name: &str) -> (Fixture, StandIns, String, String) {
    let mut app = start(name);
    let stand_ins = app.with_ai(exo_ai::Tool::Claude);
    deliver(&mut app, &figma(), &["INBOX", "UNREAD"]);
    deliver(&mut app, &lena(), &["INBOX", "UNREAD"]);
    let (figma, lena) = (thread_of(&app, FIGMA), thread_of(&app, LENA));
    (app, stand_ins, figma, lena)
}

/// Lets the agent act on this device, as answering the `Read only` switch's prompt with
/// `Allow` does.
pub fn let_it_act(app: &mut Fixture) {
    app.mail_mut()
        .account_mut()
        .update_device_settings(|device| device.agent_may_act = true);
    app.settle();
}

/// A run that searches for renewals and answers with the two threads' cards.
pub fn two_renewals(figma: &str, lena: &str) -> Script {
    Script::new()
        .call("search_mail", json!({ "query": "renewal" }))
        .answer(&format!(
            "Two renewals are waiting on you:\n[[thread:{figma}]]\n[[thread:{lena}]]"
        ))
}

/// Moves the app's clock a minute on from the mock's, so that a chat started now is newer than
/// one started before: chats are listed newest first, and two of the same instant in no order.
pub fn a_minute_later(app: &mut Fixture) {
    let later = mock_servers::Config::default()
        .now
        .checked_add(jiff::SignedDuration::from_mins(1))
        .expect("in range");
    app.set_now(later);
}

/// Where the view's button called `name` is.
pub fn button(app: &Fixture, name: &str) -> Pos2 {
    app.mail()
        .agent_button(name)
        .unwrap_or_else(|| panic!("no `{name}` is drawn"))
        .center()
}

/// Where the row of the chat called `title` is in the list of chats, as `chat-N` and
/// `chat-menu-N` number it.
pub fn row_of(app: &Fixture, title: &str) -> usize {
    app.mail()
        .agent_chats()
        .iter()
        .position(|listed| listed == title)
        .unwrap_or_else(|| panic!("no chat is called {title:?}"))
}

/// Opens the menu of the chat called `title` and clicks its row called `pick`.
pub fn pick_for(app: &mut Fixture, title: &str, pick: &str) {
    let row = row_of(app, title);
    app.hover(button(app, &format!("chat-{row}")));
    app.click(button(app, &format!("chat-menu-{row}")));
    app.click(button(app, pick));
}

/// Where the card of the thread or event `id` is.
pub fn card(app: &Fixture, id: &str) -> Rect {
    app.mail()
        .agent_card(id)
        .unwrap_or_else(|| panic!("no card is drawn for {id}"))
}

/// The title and the lines of the `n`th act card from the top of the chat, counted from 0, the
/// title first, after checking that the view drew each of them whole: wrapped over as many
/// rows as it needs, and not cut to one. That is how a card that asks for a yes is drawn, so
/// this fails for a card that doesn't ask, and for one whose line was cut.
pub fn whole_lines(app: &Fixture, n: usize) -> Vec<String> {
    let lines = app
        .mail()
        .agent_act_lines(n)
        .unwrap_or_else(|| panic!("there is no act card {n}"));
    let laid_out = app.mail().agent_laid_out();
    for line in &lines {
        assert!(
            laid_out.iter().any(|piece| piece == line),
            "act card {n} doesn't show this line whole: {line:?}"
        );
    }
    lines
}

/// Types `question` in the input box and presses Enter, then waits for the run to end.
pub fn ask(app: &mut Fixture, question: &str) {
    app.type_text(question);
    assert_eq!(app.mail().agent_input(), question, "typed in the box");
    app.key(Key::Enter);
    assert!(!app.mail().agent_running(), "the run has ended");
}

/// Presses `key` and runs the frames that take it, without waiting for a run to end.
pub fn press_now(app: &mut Fixture, key: Key, modifiers: Modifiers) {
    for pressed in [true, false] {
        app.harness.input_mut().events.push(Event::Key {
            key,
            physical_key: None,
            pressed,
            repeat: false,
            modifiers,
        });
        app.harness.run_steps(1);
    }
}

/// A press of `key` with `modifiers`, and its release.
pub fn strokes(key: Key, modifiers: Modifiers) -> [Event; 2] {
    [true, false].map(|pressed| Event::Key {
        key,
        physical_key: None,
        pressed,
        repeat: false,
        modifiers,
    })
}

/// A click at `at`, as a mouse that arrives there makes it.
pub fn clicks(at: Pos2) -> [Event; 4] {
    let button = |pressed| Event::PointerButton {
        pos: at,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    };
    [
        Event::PointerMoved(at - egui::vec2(5.0, 0.0)),
        Event::PointerMoved(at),
        button(true),
        button(false),
    ]
}

/// Gives the app `events`, two frames to each, and settles. Returns the address the app asked
/// the system to open in those frames, if it asked.
pub fn opened_by(app: &mut Fixture, events: impl IntoIterator<Item = Event>) -> Option<String> {
    let mut opened = None;
    for event in events {
        app.harness.input_mut().events.push(event);
        for _ in 0..2 {
            app.harness.run_steps(1);
            let output = app.harness.output();
            let asked = output.platform_output.commands.iter();
            opened = opened.or(asked
                .filter_map(|command| match command {
                    OutputCommand::OpenUrl(open) => Some(open.url.clone()),
                    _ => None,
                })
                .next());
        }
    }
    app.settle();
    opened
}

/// Gives the app `events`, a frame to each, and returns every text the app put on the
/// clipboard in those frames.
pub fn copied_by(app: &mut Fixture, events: impl IntoIterator<Item = Event>) -> Vec<String> {
    let mut copied = Vec::new();
    for event in events {
        app.harness.input_mut().events.push(event);
        app.harness.run_steps(1);
        let output = app.harness.output();
        let asked = output.platform_output.commands.iter();
        copied.extend(asked.filter_map(|command| match command {
            OutputCommand::CopyText(text) => Some(text.clone()),
            _ => None,
        }));
    }
    copied
}

/// Types `text` a character to a frame, without waiting for a run to end.
pub fn type_now(app: &mut Fixture, text: &str) {
    for ch in text.chars() {
        app.harness
            .input_mut()
            .events
            .push(Event::Text(ch.to_string()));
        app.harness.run_steps(1);
    }
}

/// [`pick_for`], without waiting for a run to end.
pub fn pick_now(app: &mut Fixture, title: &str, pick: &str) {
    let row = row_of(app, title);
    for name in [format!("chat-{row}"), format!("chat-menu-{row}")] {
        let at = button(app, &name);
        app.hover_instant(at);
        app.harness.run_steps(2);
    }
    app.click_now(button(app, &format!("chat-menu-{row}")));
    app.harness.run_steps(2);
    app.click_now(button(app, pick));
    app.harness.run_steps(2);
}

/// Types `question`, presses Enter, and waits until the stand-in holds: the run is under way.
pub fn ask_and_hold(app: &mut Fixture, stand_ins: &StandIns, question: &str) {
    app.type_text(question);
    press_now(app, Key::Enter, Modifiers::NONE);
    assert!(app.mail().agent_running(), "Enter sends");
    app.run_until("the stand-in to hold", |_| stand_ins.is_held());
    app.run_until("what the run has said so far", |app| {
        app.mail()
            .agent_transcript()
            .iter()
            .any(|line| line == &format!("text: {LOOKING}"))
    });
}

/// The app with the view up on an empty chat, whose run plays `script`.
pub fn asking(name: &str, script: &Script) -> (Fixture, StandIns) {
    let mut app = start(name);
    let stand_ins = app.with_ai(exo_ai::Tool::Claude);
    stand_ins.plays(script);
    app.key(Key::Num3);
    assert_eq!(app.mail().agent_transcript(), ["suggestions"]);
    (app, stand_ins)
}
