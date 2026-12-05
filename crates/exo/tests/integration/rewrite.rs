//! Improve writing end to end: the AI button in a draft's selection bar, the panel beside the
//! draft, Accept and Discard, the follow-ups and a typed instruction, and every way a rewrite is
//! dropped, on mock-servers with stand-ins for Claude Code and Codex (`support/ai.rs`).

use crate::support;

use egui::{Event, Key, Modifiers, Pos2};
use exo_ai::Tool;
use exo_editor::ToolbarAction;
use support::{Fixture, start};

const COMMAND: Modifiers = Modifiers::MAC_CMD.plus(Modifiers::COMMAND);

/// What the reply says before any rewrite.
const WRITTEN: &str = "Sounds splendid to me";
/// A first rewrite of [`WRITTEN`], as a tool answers it: the one block it was sent, by its id.
const BETTER: &str = r#"<p id="b-0">That sounds splendid to me.</p>"#;
/// [`BETTER`] as the panel and the draft show it.
const BETTER_TEXT: &str = "That sounds splendid to me.";
/// What a tool answers when asked to shorten [`BETTER`], and how it shows.
const SHORTER: &str = r#"<p id="b-0">Sounds splendid.</p>"#;
const SHORTER_TEXT: &str = "Sounds splendid.";
/// What a tool answers to a typed instruction, and how it shows.
const WARMER: &str = r#"<p id="b-0">That sounds wonderful, thank you!</p>"#;
const WARMER_TEXT: &str = "That sounds wonderful, thank you!";

/// What the panel says once the draft's text changed under a rewrite.
const DRAFT_CHANGED: &str = "The draft changed, so this rewrite was dropped.";
/// 015's sentence for the switch being off.
const AI_OFF: &str = "AI is off. Turn it on in Settings.";
/// What the panel says in an app that has no AI settings to open.
const NO_AI: &str = "AI isn't available on this Mac.";

/// The lines a typed instruction is between, at the top of the text a tool is given.
const REQUEST_STARTS: &str = "-----BEGIN REQUEST-----";
const REQUEST_ENDS: &str = "-----END REQUEST-----";

/// Replies to the first conversation with [`WRITTEN`], and leaves the caret after it.
fn reply(app: &mut Fixture) {
    app.key(Key::Enter);
    app.key(Key::R);
    app.type_text(WRITTEN);
}

/// [`reply`], with everything in the body selected (⌘A), so the selection bar shows.
fn reply_selected(app: &mut Fixture) {
    reply(app);
    app.press(Key::A, COMMAND);
}

/// The body of the draft with the keyboard.
fn body(app: &Fixture) -> String {
    app.mail().compose_body().expect("a draft has the keyboard")
}

/// The middle of the AI button in the selection bar of the draft with the keyboard.
fn ai_button(app: &Fixture) -> Pos2 {
    let button = app
        .mail()
        .compose_toolbar_button(ToolbarAction::Ai)
        .expect("the selection bar shows its AI button");
    assert!(
        app.harness.ctx.content_rect().contains_rect(button),
        "the AI button is in the window: {button:?}"
    );
    button.center()
}

/// The middle of the panel's control `name`.
fn panel(app: &Fixture, name: &str) -> Pos2 {
    app.mail()
        .rewrite_button(name)
        .unwrap_or_else(|| panic!("the panel has no `{name}` to click"))
        .center()
}

/// Puts a press of `key` with `modifiers` in the next frame, which the caller runs.
fn key_down(app: &mut Fixture, key: Key, modifiers: Modifiers) {
    app.harness.input_mut().events.push(Event::Key {
        key,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers,
    });
}

/// Puts the release of `key` in the next frame, which the caller runs.
fn key_up(app: &mut Fixture, key: Key, modifiers: Modifiers) {
    app.harness.input_mut().events.push(Event::Key {
        key,
        physical_key: None,
        pressed: false,
        repeat: false,
        modifiers,
    });
}

/// [`Fixture::press`] without waiting for the app to be idle, for a key pressed while a request
/// is held.
fn press_now(app: &mut Fixture, key: Key, modifiers: Modifiers) {
    key_down(app, key, modifiers);
    app.harness.run_steps(1);
    key_up(app, key, modifiers);
    app.harness.run_steps(3);
}

/// Whether the text selected in an open draft is `text`.
fn is_selected(app: &Fixture, text: &str) -> bool {
    app.mail()
        .compose_selected_texts()
        .iter()
        .any(|selected| selected.trim() == text)
}

/// Asserts that the reply was sent: it's no longer a draft in its thread, nothing has the
/// keyboard, and the panel is closed.
fn assert_sent(app: &Fixture) {
    assert_eq!(app.mail().thread_drafts(), 0, "the reply was sent");
    assert!(app.mail().compose_focus().is_none(), "and has gone");
    assert!(app.mail().toast_text().is_some(), "with the send's toast");
    assert_eq!(app.mail().rewrite_state(), None, "the panel closed with it");
}

/// The words in `markup`, one space apart, without its tags.
fn words(markup: &str) -> String {
    let mut text = String::new();
    let mut in_tag = false;
    for character in markup.chars() {
        match character {
            '<' => {
                in_tag = true;
                text.push(' ');
            }
            '>' => in_tag = false,
            _ if !in_tag => text.push(character),
            _ => {}
        }
    }
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[test]
fn the_ai_button_shows_writing_then_the_rewrite_and_accept_puts_it_in_one_undo_step() {
    let mut app = start("rewrite-accept");
    let tools = app.with_ai(Tool::Codex);
    tools.answers(BETTER);
    tools.hold();
    reply_selected(&mut app);
    let before = body(&app);
    assert_eq!(app.mail().rewrite_state(), None, "no panel until asked");

    let sparkle = ai_button(&app);
    app.click_now(sparkle);
    app.run_until("the tool to be asked", |_| tools.is_held());
    assert_eq!(app.mail().rewrite_state(), Some("running"));
    assert_eq!(app.mail().rewrite_text(), None, "nothing to show yet");
    assert!(
        app.mail().rewrite_button("accept").is_none(),
        "nothing to accept while it writes"
    );
    assert!(
        app.mail().rewrite_button("shorten").is_none(),
        "no follow-up while it writes"
    );
    assert!(app.mail().rewrite_button("discard").is_some());
    assert!(
        app.mail()
            .compose_toolbar_button(ToolbarAction::Ai)
            .is_none(),
        "the bar is hidden while the panel is open"
    );
    assert_eq!(words(&tools.text()), WRITTEN, "the selection was sent");
    assert!(
        tools
            .instructions()
            .ends_with("Keep the tone and the length."),
        "with Improve writing's sentence"
    );
    assert_eq!(body(&app), before, "the draft waits for Accept");

    tools.release();
    app.settle();
    assert_eq!(app.mail().rewrite_state(), Some("ready"));
    assert_eq!(app.mail().rewrite_text().as_deref(), Some(BETTER_TEXT));
    assert_eq!(app.mail().rewrite_message(), None);
    assert_eq!(body(&app), before, "the draft still waits for Accept");

    let accept = panel(&app, "accept");
    app.click(accept);
    assert_eq!(app.mail().rewrite_state(), None, "Accept closes the panel");
    let after = body(&app);
    assert!(
        after.contains(BETTER_TEXT) && !after.contains(WRITTEN),
        "the rewrite is in place of the selection: {after}"
    );
    assert!(!after.contains("b-0"), "the ids sent stay out of the draft");
    assert_eq!(tools.started(), 1);

    app.press(Key::Z, COMMAND);
    assert_eq!(body(&app), before, "one undo brings the original back");
}

#[test]
fn discard_closes_the_panel_and_changes_nothing() {
    let mut app = start("rewrite-discard");
    let tools = app.with_ai(Tool::Codex);
    tools.answers(BETTER);
    reply_selected(&mut app);
    let before = body(&app);
    let sparkle = ai_button(&app);
    app.click(sparkle);
    assert_eq!(app.mail().rewrite_text().as_deref(), Some(BETTER_TEXT));

    let discard = panel(&app, "discard");
    app.click(discard);
    assert_eq!(app.mail().rewrite_state(), None, "Discard closes the panel");
    assert_eq!(body(&app), before);
    assert!(
        app.mail().compose_focus().is_some(),
        "the draft is still open, with the keyboard"
    );
    assert_eq!(app.mail().thread_drafts(), 1);
    app.wait(1.0);
    assert_eq!(body(&app), before);
    assert_eq!(tools.started(), 1);
}

#[test]
fn escape_discards_and_command_enter_accepts_without_sending_or_closing_the_draft() {
    let mut app = start("rewrite-keys");
    let tools = app.with_ai(Tool::Codex);
    tools.answers(BETTER);
    reply_selected(&mut app);
    let before = body(&app);
    let sparkle = ai_button(&app);
    app.click(sparkle);
    assert_eq!(app.mail().rewrite_state(), Some("ready"));

    app.key(Key::Escape);
    assert_eq!(app.mail().rewrite_state(), None, "Escape closes the panel");
    assert_eq!(
        body(&app),
        before,
        "and the draft, still open, is as it was"
    );
    assert_eq!(app.mail().thread_drafts(), 1);
    assert!(
        app.mail()
            .compose_toolbar_button(ToolbarAction::Ai)
            .is_some(),
        "Escape left the selection as it was"
    );

    let sparkle = ai_button(&app);
    app.click(sparkle);
    assert_eq!(app.mail().rewrite_state(), Some("ready"));
    app.press(Key::Enter, COMMAND);
    assert_eq!(app.mail().rewrite_state(), None, "⌘Enter closes the panel");
    let after = body(&app);
    assert!(
        after.contains(BETTER_TEXT) && !after.contains(WRITTEN),
        "⌘Enter accepted: {after}"
    );
    assert_eq!(app.mail().thread_drafts(), 1, "the draft is still open");
    assert!(app.mail().compose_focus().is_some(), "with the keyboard");
    assert_ne!(
        app.mail().toast_text(),
        Some("Message sent."),
        "and nothing was sent"
    );
    assert_eq!(tools.started(), 2);
}

#[test]
fn command_j_rewrites_a_selection_and_does_nothing_without_one() {
    let mut app = start("rewrite-command-j");
    let tools = app.with_ai(Tool::Codex);
    tools.answers(BETTER);
    reply(&mut app);
    let before = body(&app);

    app.press(Key::J, COMMAND);
    assert_eq!(app.mail().rewrite_state(), None, "nothing is selected");
    assert_eq!(tools.started(), 0, "and nothing was sent");
    assert_eq!(body(&app), before);

    app.press(Key::A, COMMAND);
    app.press(Key::J, COMMAND);
    assert_eq!(app.mail().rewrite_state(), Some("ready"));
    assert_eq!(app.mail().rewrite_text().as_deref(), Some(BETTER_TEXT));
    assert_eq!(words(&tools.text()), WRITTEN);
    assert_eq!(tools.started(), 1);
    assert_eq!(body(&app), before, "the draft waits for Accept");
}

#[test]
fn shorten_and_a_typed_instruction_rewrite_from_what_is_shown() {
    let mut app = start("rewrite-follow-ups");
    let tools = app.with_ai(Tool::Codex);
    tools.answers(BETTER);
    reply_selected(&mut app);
    let before = body(&app);
    let sparkle = ai_button(&app);
    app.click(sparkle);
    assert_eq!(app.mail().rewrite_text().as_deref(), Some(BETTER_TEXT));

    tools.answers(SHORTER);
    let shorten = panel(&app, "shorten");
    app.click(shorten);
    assert_eq!(app.mail().rewrite_state(), Some("ready"));
    assert_eq!(app.mail().rewrite_text().as_deref(), Some(SHORTER_TEXT));
    assert_eq!(
        words(&tools.text()),
        BETTER_TEXT,
        "Shorten starts from the rewrite on screen"
    );
    assert!(
        tools
            .instructions()
            .ends_with("Make it shorter and tighter. Keep every point that matters."),
        "{}",
        tools.instructions()
    );

    tools.answers(WARMER);
    let instruction = panel(&app, "instruction");
    app.click(instruction);
    app.type_text("make it warmer");
    assert_eq!(
        app.mail().rewrite_state(),
        Some("ready"),
        "typing in the box isn't typing in the draft"
    );
    app.key(Key::Enter);
    assert_eq!(app.mail().rewrite_state(), Some("ready"));
    assert_eq!(app.mail().rewrite_text().as_deref(), Some(WARMER_TEXT));
    // What was typed goes at the top of the text, between two lines of its own, and never in
    // the instructions, which a tool is given on its command line.
    let sent = tools.text();
    let (typed, rewritten) = sent
        .split_once(&format!("\n{REQUEST_ENDS}\n"))
        .unwrap_or_else(|| panic!("the typed words have no section of their own: {sent}"));
    assert_eq!(typed, format!("{REQUEST_STARTS}\nmake it warmer"));
    assert_eq!(
        words(rewritten),
        SHORTER_TEXT,
        "the instruction starts from the rewrite on screen"
    );
    let instructions = tools.instructions();
    assert!(
        !instructions.contains("warmer"),
        "the typed words are in the instructions: {instructions}"
    );
    assert!(
        instructions.contains(REQUEST_STARTS)
            && instructions.ends_with("Return the draft only, without those three lines."),
        "{instructions}"
    );
    assert_eq!(
        app.mail().rewrite_instruction().as_deref(),
        Some(""),
        "the box is emptied once the request has started"
    );
    assert_eq!(tools.started(), 3);
    assert_eq!(body(&app), before, "the draft waited through all three");

    let accept = panel(&app, "accept");
    app.click(accept);
    let after = body(&app);
    assert!(
        after.contains(WARMER_TEXT) && !after.contains(WRITTEN),
        "the last rewrite is the one accepted: {after}"
    );
}

#[test]
fn typing_in_the_draft_while_a_request_runs_drops_it_and_stops_the_tool() {
    let mut app = start("rewrite-draft-edited");
    let tools = app.with_ai(Tool::Codex);
    tools.answers(BETTER);
    tools.hold();
    reply_selected(&mut app);
    let sparkle = ai_button(&app);
    app.click_now(sparkle);
    app.run_until("the tool to be asked", |_| tools.is_held());
    assert_eq!(app.mail().rewrite_state(), Some("running"));

    // The caret is after the text that was selected.
    app.type_text("!");
    assert_eq!(app.mail().rewrite_state(), Some("note"));
    assert_eq!(app.mail().rewrite_message().as_deref(), Some(DRAFT_CHANGED));
    assert_eq!(app.mail().rewrite_text(), None);
    assert!(app.mail().rewrite_button("accept").is_none());
    tools.wait_until_stopped();
    assert!(!tools.is_held(), "the tool was stopped");
    let edited = body(&app);
    assert!(
        edited.contains(&format!("{WRITTEN}!")) && !edited.contains(BETTER_TEXT),
        "only the typing changed the draft: {edited}"
    );

    // (What ⌘Enter does now is in
    // `with_only_a_note_or_a_failure_in_the_panel_command_enter_sends_the_mail`.)
    assert_eq!(app.mail().thread_drafts(), 1);
    let close = panel(&app, "close");
    app.click(close);
    assert_eq!(app.mail().rewrite_state(), None);
    app.wait(1.0);
    assert_eq!(body(&app), edited, "and no late answer does");
    assert_eq!(tools.started(), 1);
}

#[test]
fn with_ai_off_the_click_sends_nothing_and_the_panel_links_to_the_ai_settings() {
    let mut app = start("rewrite-ai-off");
    let tools = app.with_ai(Tool::Codex);
    tools.ai().set_on(false);
    reply_selected(&mut app);
    let before = body(&app);
    let sparkle = ai_button(&app);
    app.click(sparkle);
    assert_eq!(app.mail().rewrite_state(), Some("failed"));
    assert_eq!(app.mail().rewrite_message().as_deref(), Some(AI_OFF));
    assert_eq!(app.mail().rewrite_text(), None);
    assert!(app.mail().rewrite_button("accept").is_none());
    assert_eq!(tools.started(), 0, "no tool was started");
    assert_eq!(app.ai_requests(), 0, "and no provider was asked");
    assert_eq!(body(&app), before);

    // The follow-ups send nothing either.
    let improve = panel(&app, "improve");
    app.click(improve);
    assert_eq!(app.mail().rewrite_message().as_deref(), Some(AI_OFF));
    assert_eq!(tools.started(), 0);
    assert_eq!(app.ai_requests(), 0);

    // `Open AI settings`.
    let settings = panel(&app, "settings");
    app.click(settings);
    assert_eq!(app.mail().rewrite_state(), None, "the panel closed");
    assert!(app.mail().settings_dialog_open(), "for the AI settings");
    assert_eq!(tools.started(), 0);
    assert!(
        is_selected(&app, WRITTEN),
        "the text is selected again as it was: {:?}",
        app.mail().compose_selected_texts()
    );
}

#[test]
fn a_draft_in_an_app_without_ai_settings_sends_nothing() {
    let mut app = start("rewrite-no-ai");
    reply_selected(&mut app);
    let before = body(&app);
    let sparkle = ai_button(&app);
    app.click(sparkle);
    assert_eq!(app.mail().rewrite_state(), Some("failed"));
    assert_eq!(app.mail().rewrite_message().as_deref(), Some(NO_AI));
    assert!(
        app.mail().rewrite_button("settings").is_none(),
        "there are no AI settings to open"
    );
    assert_eq!(app.ai_requests(), 0);
    assert_eq!(body(&app), before);
}

#[test]
fn a_failing_tool_leaves_the_draft_as_it_was() {
    let mut app = start("rewrite-tool-fails");
    let tools = app.with_ai(Tool::Codex);
    tools.fails("usage limit reached");
    reply_selected(&mut app);
    let before = body(&app);
    let sparkle = ai_button(&app);
    app.click(sparkle);
    assert_eq!(app.mail().rewrite_state(), Some("failed"));
    assert_eq!(
        app.mail().rewrite_message().as_deref(),
        Some("Codex failed: usage limit reached")
    );
    assert_eq!(app.mail().rewrite_text(), None);
    assert!(app.mail().rewrite_button("accept").is_none());
    assert!(
        app.mail().rewrite_button("settings").is_none(),
        "the AI settings can't fix this one"
    );
    assert_eq!(tools.started(), 1);
    // (What ⌘Enter does now is in
    // `with_only_a_note_or_a_failure_in_the_panel_command_enter_sends_the_mail`.)
    assert_eq!(body(&app), before);
    assert_eq!(app.mail().thread_drafts(), 1);

    // Asked again once the tool works, it rewrites.
    tools.answers(BETTER);
    let improve = panel(&app, "improve");
    app.click(improve);
    assert_eq!(app.mail().rewrite_state(), Some("ready"));
    assert_eq!(app.mail().rewrite_text().as_deref(), Some(BETTER_TEXT));
    assert_eq!(body(&app), before);
}

#[test]
fn a_tool_that_takes_too_long_leaves_the_draft_as_it_was_and_is_stopped() {
    let mut app = start("rewrite-tool-slow");
    let tools = app.with_ai_limit(Tool::Codex, std::time::Duration::from_secs(2));
    tools.answers(BETTER);
    tools.hold();
    reply_selected(&mut app);
    let before = body(&app);
    let sparkle = ai_button(&app);
    // The wait ends when the request is given up on.
    app.click(sparkle);
    assert_eq!(app.mail().rewrite_state(), Some("failed"));
    assert_eq!(
        app.mail().rewrite_message().as_deref(),
        Some("Codex took longer than 90 seconds.")
    );
    assert_eq!(app.mail().rewrite_text(), None);
    assert!(app.mail().rewrite_button("accept").is_none());
    tools.wait_until_stopped();
    assert!(!tools.is_held(), "the tool was stopped");
    assert_eq!(body(&app), before);
}

#[test]
fn discarding_the_draft_while_a_request_runs_stops_the_tool() {
    let mut app = start("rewrite-draft-discarded");
    let tools = app.with_ai(Tool::Codex);
    tools.answers(BETTER);
    tools.hold();
    reply_selected(&mut app);
    let sparkle = ai_button(&app);
    app.click_now(sparkle);
    app.run_until("the tool to be asked", |_| tools.is_held());

    app.press(Key::Comma, COMMAND.plus(Modifiers::SHIFT));
    assert_eq!(app.mail().thread_drafts(), 0, "the draft is discarded");
    assert_eq!(app.mail().rewrite_state(), None, "and its rewrite with it");
    tools.wait_until_stopped();
    assert!(!tools.is_held(), "the tool was stopped");
    assert_eq!(tools.started(), 1);
}

#[test]
fn closing_the_panel_while_a_request_runs_stops_the_tool() {
    let mut app = start("rewrite-closed-running");
    let tools = app.with_ai(Tool::Codex);
    tools.answers(BETTER);
    tools.hold();
    reply_selected(&mut app);
    let before = body(&app);
    let sparkle = ai_button(&app);
    app.click_now(sparkle);
    app.run_until("the tool to be asked", |_| tools.is_held());

    app.key(Key::Escape);
    assert_eq!(app.mail().rewrite_state(), None);
    tools.wait_until_stopped();
    assert!(!tools.is_held(), "the tool was stopped");
    assert_eq!(body(&app), before);
    app.wait(1.0);
    assert_eq!(body(&app), before, "and no late answer changes the draft");
    assert_eq!(tools.started(), 1);
}

#[test]
fn two_quick_clicks_run_one_request() {
    let mut app = start("rewrite-two-clicks");
    let tools = app.with_ai(Tool::Codex);
    tools.answers(BETTER);
    tools.hold();
    reply_selected(&mut app);
    let before = body(&app);
    let sparkle = ai_button(&app);
    app.click_now(sparkle);
    app.click_now(sparkle);
    app.run_until("the tool to be asked", |_| tools.is_held());
    app.harness.run_steps(20);
    assert_eq!(tools.started(), 1, "one request for two clicks");
    assert_eq!(app.mail().rewrite_state(), Some("running"));

    tools.release();
    app.settle();
    assert_eq!(app.mail().rewrite_state(), Some("ready"));
    assert_eq!(app.mail().rewrite_text().as_deref(), Some(BETTER_TEXT));
    assert_eq!(tools.started(), 1);
    assert_eq!(body(&app), before);

    // The second click landed where the bar had been, on the draft. It didn't move the caret,
    // so Discard selects the text again as it was.
    let discard = panel(&app, "discard");
    app.click(discard);
    assert_eq!(app.mail().rewrite_state(), None);
    assert!(
        is_selected(&app, WRITTEN),
        "the text is selected again: {:?}",
        app.mail().compose_selected_texts()
    );
    assert_eq!(body(&app), before);
}

#[test]
fn command_j_twice_in_one_frame_or_in_two_runs_one_request() {
    // Twice in one frame.
    let mut app = start("rewrite-two-keys-one-frame");
    let tools = app.with_ai(Tool::Codex);
    tools.answers(BETTER);
    tools.hold();
    reply_selected(&mut app);
    let before = body(&app);
    key_down(&mut app, Key::J, COMMAND);
    key_down(&mut app, Key::J, COMMAND);
    app.harness.run_steps(1);
    key_up(&mut app, Key::J, COMMAND);
    app.run_until("the tool to be asked", |_| tools.is_held());
    app.harness.run_steps(20);
    assert_eq!(tools.started(), 1, "one request for two presses in a frame");
    assert_eq!(app.mail().rewrite_state(), Some("running"));
    tools.release();
    app.settle();
    assert_eq!(app.mail().rewrite_state(), Some("ready"));
    assert_eq!(app.mail().rewrite_text().as_deref(), Some(BETTER_TEXT));
    assert_eq!(tools.started(), 1);
    assert_eq!(app.ai_requests(), 0, "and no provider was asked");
    assert_eq!(body(&app), before);

    // In two frames, one after the other.
    let mut app = start("rewrite-two-keys-two-frames");
    let tools = app.with_ai(Tool::Codex);
    tools.answers(BETTER);
    tools.hold();
    reply_selected(&mut app);
    let before = body(&app);
    key_down(&mut app, Key::J, COMMAND);
    app.harness.run_steps(1);
    key_up(&mut app, Key::J, COMMAND);
    key_down(&mut app, Key::J, COMMAND);
    app.harness.run_steps(1);
    key_up(&mut app, Key::J, COMMAND);
    app.run_until("the tool to be asked", |_| tools.is_held());
    app.harness.run_steps(20);
    assert_eq!(tools.started(), 1, "one request for two presses in a row");
    assert_eq!(app.mail().rewrite_state(), Some("running"));
    tools.release();
    app.settle();
    assert_eq!(app.mail().rewrite_state(), Some("ready"));
    assert_eq!(app.mail().rewrite_text().as_deref(), Some(BETTER_TEXT));
    assert_eq!(tools.started(), 1);
    assert_eq!(body(&app), before);
}

#[test]
fn a_follow_up_clicked_twice_runs_one_request_and_shows_its_answer() {
    let mut app = start("rewrite-follow-up-twice");
    let tools = app.with_ai(Tool::Codex);
    tools.answers(BETTER);
    reply_selected(&mut app);
    let before = body(&app);
    let sparkle = ai_button(&app);
    app.click(sparkle);
    assert_eq!(app.mail().rewrite_text().as_deref(), Some(BETTER_TEXT));
    assert_eq!(tools.started(), 1);

    tools.answers(SHORTER);
    tools.hold();
    let shorten = panel(&app, "shorten");
    app.click_now(shorten);
    app.click_now(shorten);
    app.run_until("the tool to be asked", |_| tools.is_held());
    app.harness.run_steps(20);
    assert_eq!(tools.started(), 2, "one more request for two clicks");
    assert_eq!(app.mail().rewrite_state(), Some("running"));
    assert_eq!(
        app.mail().rewrite_text().as_deref(),
        Some(BETTER_TEXT),
        "the old rewrite shows while the new one is written"
    );
    assert!(
        app.mail().rewrite_button("shorten").is_none(),
        "no follow-up takes a click while one runs"
    );
    // `Writing…` pushed `Discard` down to where the follow-ups were, under the second click,
    // which it didn't take: the request is still in progress.
    let discard = app.mail().rewrite_button("discard");
    assert!(
        discard.is_some_and(|discard| discard.contains(shorten)),
        "`Discard` is where `Shorten` was clicked: {discard:?} {shorten:?}"
    );

    tools.release();
    app.settle();
    assert_eq!(app.mail().rewrite_state(), Some("ready"));
    assert_eq!(
        app.mail().rewrite_text().as_deref(),
        Some(SHORTER_TEXT),
        "the last answer is the one shown"
    );
    assert_eq!(tools.started(), 2);
    assert_eq!(app.ai_requests(), 0);
    assert_eq!(body(&app), before);
}

#[test]
fn a_selection_inside_one_list_item_does_not_nest_a_list_on_accept() {
    let mut app = start("rewrite-list-item");
    let tools = app.with_ai(Tool::Codex);
    // The tool keeps the markup it was sent and changes one word.
    tools.rewords("milk", "oat milk");
    app.key(Key::Enter);
    app.key(Key::R);
    app.type_text("bring milk");
    app.press(Key::Num8, COMMAND.plus(Modifiers::SHIFT));
    // `milk`, inside the one item.
    for _ in 0..4 {
        app.press(Key::ArrowLeft, Modifiers::SHIFT);
    }
    let before = body(&app);
    assert_eq!(before.matches("<ul").count(), 1, "one list: {before}");
    assert_eq!(before.matches("<li").count(), 1, "of one item: {before}");

    let sparkle = ai_button(&app);
    app.click(sparkle);
    assert_eq!(app.mail().rewrite_state(), Some("ready"));
    assert_eq!(words(&tools.text()), "milk", "only the selection was sent");
    assert_eq!(app.mail().rewrite_text().as_deref(), Some("oat milk"));
    assert_eq!(body(&app), before);

    let accept = panel(&app, "accept");
    app.click(accept);
    let after = body(&app);
    assert_eq!(
        after,
        before.replace("bring milk", "bring oat milk"),
        "the item's words changed and nothing else"
    );
    assert_eq!(after.matches("<ul").count(), 1, "still one list: {after}");
    assert_eq!(after.matches("<li").count(), 1, "of one item: {after}");

    app.press(Key::Z, COMMAND);
    assert_eq!(body(&app), before, "one undo brings the item back");
}

#[test]
fn the_signature_and_the_quoted_mail_are_never_sent_and_stay_as_they_were() {
    let mut app = start("rewrite-signature-quote");
    let tools = app.with_ai(Tool::Codex);
    // The tool keeps the markup it was sent and changes one word.
    tools.rewords("splendid", "perfect");
    reply(&mut app);
    // `…` under the reply brings the signature and the quoted mail into the body.
    app.key(Key::ArrowDown);
    app.key(Key::Enter);
    let before = body(&app);
    assert!(
        before.contains("Head of Product") && before.contains("gmail_quote"),
        "the signature and the quoted mail are in the body: {before}"
    );
    assert_eq!(before.matches("splendid").count(), 1, "{before}");

    // ⌘A selects them with the reply. Its bar is under all of it, so ⌘J asks.
    app.press(Key::A, COMMAND);
    app.press(Key::J, COMMAND);
    assert_eq!(app.mail().rewrite_state(), Some("ready"));
    let sent = tools.text();
    assert_eq!(
        words(&sent),
        WRITTEN,
        "only the reply's own words were sent"
    );
    for kept in [
        "Head of Product",
        "gmail_signature",
        "gmail_quote",
        "blockquote",
    ] {
        assert!(!sent.contains(kept), "`{kept}` was sent: {sent}");
    }
    assert!(
        sent.contains("KEEP-"),
        "their places were marked instead: {sent}"
    );
    let shown = app.mail().rewrite_text().expect("a rewrite shows");
    assert!(
        shown.contains("Sounds perfect to me")
            && shown.contains("signature")
            && shown.contains("quoted mail"),
        "the panel names what is kept: {shown}"
    );
    assert_eq!(body(&app), before);

    let accept = panel(&app, "accept");
    app.click(accept);
    assert_eq!(
        body(&app),
        before.replace("splendid", "perfect"),
        "the reply's word changed, and the signature and the quoted mail are as they were"
    );
    app.press(Key::Z, COMMAND);
    assert_eq!(body(&app), before, "one undo brings it all back");
}

#[test]
fn an_answer_equal_to_what_was_sent_leaves_the_draft_exactly_as_it_was() {
    let mut app = start("rewrite-identity");
    let tools = app.with_ai(Tool::Codex);
    tools.repeats();
    reply(&mut app);
    app.key(Key::ArrowDown);
    app.key(Key::Enter);
    let before = body(&app);
    assert!(before.contains("gmail_quote"), "{before}");

    app.press(Key::A, COMMAND);
    app.press(Key::J, COMMAND);
    assert_eq!(app.mail().rewrite_state(), Some("ready"));
    assert_eq!(tools.started(), 1);
    let accept = panel(&app, "accept");
    app.click(accept);
    assert_eq!(app.mail().rewrite_state(), None);
    assert_eq!(body(&app), before, "the whole draft, word for word");

    // The same for a few words of one line.
    let mut app = start("rewrite-identity-words");
    let tools = app.with_ai(Tool::Claude);
    tools.repeats();
    reply(&mut app);
    for _ in 0..5 {
        app.press(Key::ArrowLeft, Modifiers::SHIFT);
    }
    let before = body(&app);
    let sparkle = ai_button(&app);
    app.click(sparkle);
    assert_eq!(app.mail().rewrite_state(), Some("ready"));
    assert_eq!(app.mail().rewrite_text().as_deref(), Some("to me"));
    let accept = panel(&app, "accept");
    app.click(accept);
    assert_eq!(body(&app), before, "part of a line, word for word");
}

#[test]
fn a_popped_out_draft_is_rewritten_beside_it_by_claude_code() {
    let mut app = start("rewrite-popout");
    let tools = app.with_ai(Tool::Claude);
    tools.answers(BETTER);
    app.key(Key::Enter);
    app.press(Key::R, Modifiers::SHIFT);
    assert!(app.mail().compose_popped_out(), "⇧R pops the reply out");
    app.type_text(WRITTEN);
    app.press(Key::A, COMMAND);
    let before = body(&app);

    let sparkle = ai_button(&app);
    app.click(sparkle);
    assert_eq!(app.mail().rewrite_state(), Some("ready"));
    assert_eq!(app.mail().rewrite_text().as_deref(), Some(BETTER_TEXT));
    assert_eq!(words(&tools.text()), WRITTEN);
    assert!(
        tools
            .instructions()
            .ends_with("Keep the tone and the length."),
        "Claude Code gets the instructions as its system prompt: {}",
        tools.instructions()
    );
    assert!(
        app.mail().compose_popped_out(),
        "the draft stays popped out"
    );
    assert_eq!(body(&app), before);
    let accept = app.mail().rewrite_button("accept").expect("Accept shows");
    assert!(
        app.mail().right_pane().contains_rect(accept),
        "the panel is in the right pane"
    );

    app.click(accept.center());
    assert_eq!(app.mail().rewrite_state(), None);
    assert!(app.mail().compose_popped_out());
    let after = body(&app);
    assert!(
        after.contains(BETTER_TEXT) && !after.contains(WRITTEN),
        "{after}"
    );
    app.press(Key::Z, COMMAND);
    assert_eq!(body(&app), before, "one undo brings the original back");
    assert_eq!(tools.started(), 1);
}

#[test]
fn with_only_a_note_or_a_failure_in_the_panel_command_enter_sends_the_mail() {
    // The draft changed under the rewrite, and the panel has only its note.
    let mut app = start("rewrite-enter-note");
    let tools = app.with_ai(Tool::Codex);
    tools.answers(BETTER);
    reply_selected(&mut app);
    let sparkle = ai_button(&app);
    app.click(sparkle);
    assert_eq!(app.mail().rewrite_state(), Some("ready"));
    app.type_text("!");
    assert_eq!(app.mail().rewrite_state(), Some("note"));
    assert_eq!(app.mail().rewrite_message().as_deref(), Some(DRAFT_CHANGED));
    assert_eq!(app.mail().thread_drafts(), 1);
    app.press(Key::Enter, COMMAND);
    assert_sent(&app);

    // AI is off, so there is nothing to accept.
    let mut app = start("rewrite-enter-ai-off");
    let tools = app.with_ai(Tool::Codex);
    tools.ai().set_on(false);
    reply_selected(&mut app);
    let sparkle = ai_button(&app);
    app.click(sparkle);
    assert_eq!(app.mail().rewrite_state(), Some("failed"));
    assert_eq!(app.mail().rewrite_message().as_deref(), Some(AI_OFF));
    assert_eq!(app.mail().thread_drafts(), 1);
    app.press(Key::Enter, COMMAND);
    assert_sent(&app);
    assert_eq!(tools.started(), 0, "and nothing was asked on the way");

    // A first request failed, and nothing shows.
    let mut app = start("rewrite-enter-failed");
    let tools = app.with_ai(Tool::Codex);
    tools.fails("usage limit reached");
    reply_selected(&mut app);
    let sparkle = ai_button(&app);
    app.click(sparkle);
    assert_eq!(app.mail().rewrite_state(), Some("failed"));
    assert_eq!(app.mail().rewrite_text(), None);
    app.press(Key::Enter, COMMAND);
    assert_sent(&app);
}

#[test]
fn command_enter_while_the_first_rewrite_is_written_does_not_send_the_mail() {
    let mut app = start("rewrite-enter-running");
    let tools = app.with_ai(Tool::Codex);
    tools.answers(BETTER);
    tools.hold();
    reply_selected(&mut app);
    let before = body(&app);
    let sparkle = ai_button(&app);
    app.click_now(sparkle);
    app.run_until("the tool to be asked", |_| tools.is_held());
    assert_eq!(app.mail().rewrite_state(), Some("running"));
    assert_eq!(app.mail().rewrite_text(), None, "nothing shows yet");

    press_now(&mut app, Key::Enter, COMMAND);
    press_now(&mut app, Key::Enter, COMMAND.plus(Modifiers::SHIFT));
    assert_eq!(app.mail().thread_drafts(), 1, "the draft wasn't sent");
    assert_eq!(app.mail().rewrite_state(), Some("running"));
    assert_eq!(body(&app), before);

    tools.release();
    app.settle();
    assert_eq!(app.mail().rewrite_state(), Some("ready"));
    assert_eq!(body(&app), before, "and nothing was accepted early");
    app.press(Key::Enter, COMMAND);
    assert_eq!(app.mail().rewrite_state(), None);
    assert_eq!(app.mail().thread_drafts(), 1, "⌘Enter accepted");
    assert!(body(&app).contains(BETTER_TEXT));
}

#[test]
fn escape_in_the_draft_s_subject_does_not_discard_the_rewrite() {
    let mut app = start("rewrite-keys-subject");
    let tools = app.with_ai(Tool::Codex);
    tools.answers(BETTER);
    reply_selected(&mut app);
    let before = body(&app);
    let sparkle = ai_button(&app);
    app.click(sparkle);
    assert_eq!(app.mail().rewrite_state(), Some("ready"));

    // ⌘⇧S puts the keyboard in the reply's subject, where Escape is the form's own.
    app.press(Key::S, COMMAND.plus(Modifiers::SHIFT));
    assert_eq!(app.mail().rewrite_state(), Some("ready"));
    app.key(Key::Escape);
    assert_eq!(
        app.mail().rewrite_state(),
        Some("ready"),
        "Escape in the subject left the rewrite alone"
    );
    assert_eq!(app.mail().rewrite_text().as_deref(), Some(BETTER_TEXT));
    assert_eq!(app.mail().thread_drafts(), 1);
    assert_eq!(
        app.mail().rewrite_draft_body().as_deref(),
        Some(before.as_str())
    );

    // It took the keyboard out of the draft. With the keyboard nowhere, Escape is the panel's.
    assert!(app.mail().compose_focus().is_none());
    app.key(Key::Escape);
    assert_eq!(app.mail().rewrite_state(), None, "Escape closes the panel");
    assert_eq!(app.mail().thread_drafts(), 1);
    assert_eq!(tools.started(), 1);
}

#[test]
fn command_enter_in_another_draft_does_not_accept_the_rewrite() {
    let mut app = start("rewrite-keys-other-draft");
    let tools = app.with_ai(Tool::Codex);
    tools.answers(BETTER);
    app.key(Key::Enter);
    // A new message, popped out, and then the keyboard back in the thread for a reply.
    app.press(Key::C, Modifiers::SHIFT);
    assert!(app.mail().compose_popped_out(), "⇧C pops a new message out");
    app.press(Key::D, COMMAND);
    assert!(app.mail().compose_focus().is_none());
    app.key(Key::R);
    app.type_text(WRITTEN);
    app.press(Key::A, COMMAND);
    app.press(Key::J, COMMAND);
    assert_eq!(app.mail().rewrite_state(), Some("ready"));
    let before = app
        .mail()
        .rewrite_draft_body()
        .expect("the reply is the rewrite's draft");
    assert!(before.contains(WRITTEN), "{before}");

    // ⌘D gives the popped-out message the keyboard.
    app.press(Key::D, COMMAND);
    assert_eq!(
        app.mail().compose_focus().map(|(to, _)| to),
        Some(Vec::new()),
        "the new message, which has nobody to go to, has the keyboard"
    );
    app.press(Key::Enter, COMMAND);
    assert_eq!(
        app.mail().rewrite_state(),
        Some("ready"),
        "⌘Enter in the other draft didn't accept"
    );
    assert_eq!(app.mail().rewrite_text().as_deref(), Some(BETTER_TEXT));
    assert_eq!(
        app.mail().rewrite_draft_body().as_deref(),
        Some(before.as_str()),
        "and the reply is as it was"
    );
    assert_eq!(app.mail().thread_drafts(), 1);
    assert_eq!(tools.started(), 1);
}

#[test]
fn command_enter_in_the_box_sends_what_is_typed_and_accepts_when_it_is_empty() {
    let mut app = start("rewrite-box-command-enter");
    let tools = app.with_ai(Tool::Codex);
    tools.answers(BETTER);
    reply_selected(&mut app);
    let before = body(&app);
    let sparkle = ai_button(&app);
    app.click(sparkle);
    assert_eq!(app.mail().rewrite_text().as_deref(), Some(BETTER_TEXT));

    tools.answers(WARMER);
    let instruction = panel(&app, "instruction");
    app.click(instruction);
    app.type_text("make it warmer");
    assert_eq!(
        app.mail().rewrite_instruction().as_deref(),
        Some("make it warmer")
    );
    app.press(Key::Enter, COMMAND);
    assert_eq!(
        app.mail().rewrite_state(),
        Some("ready"),
        "⌘Enter sent what was typed, and accepted nothing"
    );
    assert_eq!(app.mail().rewrite_text().as_deref(), Some(WARMER_TEXT));
    assert_eq!(tools.started(), 2);
    assert!(
        tools.text().starts_with(&format!(
            "{REQUEST_STARTS}\nmake it warmer\n{REQUEST_ENDS}\n"
        )),
        "{}",
        tools.text()
    );
    assert_eq!(app.mail().rewrite_instruction().as_deref(), Some(""));
    assert_eq!(body(&app), before, "the draft still waits for Accept");

    // The box still has the keyboard, and is empty: ⌘Enter accepts.
    app.press(Key::Enter, COMMAND);
    assert_eq!(app.mail().rewrite_state(), None, "⌘Enter accepted");
    let after = body(&app);
    assert!(
        after.contains(WARMER_TEXT) && !after.contains(WRITTEN),
        "{after}"
    );
    assert_eq!(app.mail().thread_drafts(), 1, "and nothing was sent");
    assert_eq!(tools.started(), 2);
}

#[test]
fn discard_takes_a_click_right_after_enter_in_the_box() {
    let mut app = start("rewrite-box-enter-discard");
    let tools = app.with_ai(Tool::Codex);
    tools.answers(BETTER);
    reply_selected(&mut app);
    let before = body(&app);
    let sparkle = ai_button(&app);
    app.click(sparkle);
    assert_eq!(app.mail().rewrite_text().as_deref(), Some(BETTER_TEXT));

    tools.answers(WARMER);
    tools.hold();
    let instruction = panel(&app, "instruction");
    app.click(instruction);
    app.type_text("make it warmer");
    press_now(&mut app, Key::Enter, Modifiers::NONE);
    assert_eq!(app.mail().rewrite_state(), Some("running"));

    // No pointer was on a follow-up, so nothing moved under one: the click is `Discard`'s.
    let discard = panel(&app, "discard");
    app.click_now(discard);
    assert_eq!(app.mail().rewrite_state(), None, "the click discarded");
    app.settle();
    tools.wait_until_stopped();
    assert!(!tools.is_held(), "the tool was stopped");
    assert_eq!(body(&app), before);
}

#[test]
fn an_instruction_typed_with_ai_switched_off_stays_in_the_box() {
    let mut app = start("rewrite-box-ai-off");
    let tools = app.with_ai(Tool::Codex);
    tools.answers(BETTER);
    reply_selected(&mut app);
    let before = body(&app);
    let sparkle = ai_button(&app);
    app.click(sparkle);
    assert_eq!(app.mail().rewrite_text().as_deref(), Some(BETTER_TEXT));

    // AI is switched off after the first rewrite.
    tools.ai().set_on(false);
    let instruction = panel(&app, "instruction");
    app.click(instruction);
    app.type_text("make it warmer");
    app.key(Key::Enter);
    assert_eq!(app.mail().rewrite_state(), Some("failed"));
    assert_eq!(app.mail().rewrite_message().as_deref(), Some(AI_OFF));
    assert!(app.mail().rewrite_button("settings").is_some());
    assert_eq!(
        app.mail().rewrite_instruction().as_deref(),
        Some("make it warmer"),
        "what was typed is still in the box"
    );
    assert_eq!(
        app.mail().rewrite_text().as_deref(),
        Some(BETTER_TEXT),
        "under the first rewrite"
    );
    assert_eq!(tools.started(), 1, "nothing more was sent");
    assert_eq!(app.ai_requests(), 0);
    assert_eq!(body(&app), before);
}

#[test]
fn one_word_reworded_in_a_draft_with_a_list_a_link_a_signature_and_quoted_mail_changes_only_it() {
    let mut app = start("rewrite-one-word");
    let tools = app.with_ai(Tool::Codex);
    // The tool keeps the markup it was sent and changes one word.
    tools.rewords("splendid", "perfect");
    app.key(Key::Enter);
    app.key(Key::R);
    app.type_text(WRITTEN);
    app.key(Key::Enter);
    // A space after an address makes it a link.
    app.type_text("The plan is at https://example.com/plan for you");
    app.key(Key::Enter);
    app.type_text("bring milk");
    app.press(Key::Num8, COMMAND.plus(Modifiers::SHIFT));
    // `…` under the reply brings the signature and the quoted mail into the body.
    app.key(Key::ArrowDown);
    app.key(Key::Enter);
    let before = body(&app);
    for part in [
        "<ul",
        "<li",
        r#"href="https://example.com/plan""#,
        "Head of Product",
        "gmail_quote",
    ] {
        assert!(before.contains(part), "no `{part}` in the body: {before}");
    }
    assert_eq!(before.matches("splendid").count(), 1, "{before}");

    app.press(Key::A, COMMAND);
    app.press(Key::J, COMMAND);
    assert_eq!(app.mail().rewrite_state(), Some("ready"));
    let sent = tools.text();
    assert!(
        sent.contains(r#"href="https://example.com/plan""#) && sent.contains("<li"),
        "the link and the list went out as they are: {sent}"
    );
    assert!(
        !sent.contains("Head of Product") && !sent.contains("gmail_quote"),
        "the signature or the quoted mail was sent: {sent}"
    );
    let shown = app.mail().rewrite_text().expect("a rewrite shows");
    assert!(shown.contains("Sounds perfect to me"), "{shown}");
    assert_eq!(body(&app), before, "the draft waits for Accept");

    let accept = panel(&app, "accept");
    app.click(accept);
    assert_eq!(app.mail().rewrite_state(), None);
    let after = body(&app);
    assert_ne!(after, before, "the word changed");
    assert_eq!(
        after,
        before.replace("splendid", "perfect"),
        "and everything but that word is as it was"
    );
    app.press(Key::Z, COMMAND);
    assert_eq!(body(&app), before, "one undo brings it all back");
}

#[test]
fn accept_is_refused_once_the_draft_was_undone_even_when_it_is_redone() {
    let mut app = start("rewrite-undo-redo");
    let tools = app.with_ai(Tool::Codex);
    tools.answers(BETTER);
    reply_selected(&mut app);
    let before = body(&app);
    app.press(Key::J, COMMAND);
    assert_eq!(app.mail().rewrite_state(), Some("ready"));
    assert!(app.mail().rewrite_button("accept").is_some());

    // Undo takes back some of what was typed, so the draft isn't the one that was sent.
    app.press(Key::Z, COMMAND);
    let undone = body(&app);
    assert_ne!(undone, before, "undo changed the draft");
    assert_eq!(app.mail().rewrite_state(), Some("note"));
    assert_eq!(app.mail().rewrite_message().as_deref(), Some(DRAFT_CHANGED));

    // Redo brings the same words back. The rewrite stays dropped.
    app.press(Key::Z, COMMAND.plus(Modifiers::SHIFT));
    assert_eq!(body(&app), before, "redo brought the draft back");
    assert_eq!(app.mail().rewrite_state(), Some("note"));
    assert!(
        app.mail().rewrite_button("accept").is_none(),
        "there is no Accept"
    );

    // Other words typed after it change nothing about that.
    app.type_text(" Thanks");
    let edited = body(&app);
    assert_eq!(app.mail().rewrite_state(), Some("note"));
    assert!(app.mail().rewrite_button("accept").is_none());
    let close = panel(&app, "close");
    app.click(close);
    assert_eq!(app.mail().rewrite_state(), None);
    assert_eq!(body(&app), edited);
    assert!(!edited.contains(BETTER_TEXT), "{edited}");
    assert_eq!(tools.started(), 1);
}

#[test]
fn a_forward_s_header_and_forwarded_mail_are_never_sent() {
    let mut app = start("rewrite-forward");
    let tools = app.with_ai(Tool::Codex);
    tools.repeats();
    app.key(Key::Enter);
    app.key(Key::F);
    app.type_text("priya@brightmoor.co");
    app.key(Key::Enter);
    // Tab goes on from To to the body, past the subject where the form shows one. What is typed
    // on the way there isn't in the body.
    let mine = "Passing this along";
    for _ in 0..4 {
        app.key(Key::Tab);
        app.type_text(mine);
        if body(&app).contains(mine) {
            break;
        }
    }
    assert!(body(&app).contains(mine), "the body has what was typed");
    // The forwarded mail is in the body, or behind the `…` under it.
    if !body(&app).contains("Forwarded message") {
        app.key(Key::ArrowDown);
        app.key(Key::Enter);
    }
    let before = body(&app);
    assert!(
        before.contains("Forwarded message") && before.contains("Design crit moved to 3pm"),
        "the forward's header is in the body: {before}"
    );

    // ⌘A selects the header and the forwarded mail with what was written.
    app.press(Key::A, COMMAND);
    app.press(Key::J, COMMAND);
    assert_eq!(app.mail().rewrite_state(), Some("ready"));
    let sent = tools.text();
    assert_eq!(words(&sent), mine, "only what was written was sent");
    for kept in [
        "Forwarded message",
        "Design crit moved to 3pm",
        "tom@brightmoor.co",
        "gmail_quote",
    ] {
        assert!(!sent.contains(kept), "`{kept}` was sent: {sent}");
    }
    assert_eq!(body(&app), before);

    let accept = panel(&app, "accept");
    app.click(accept);
    assert_eq!(app.mail().rewrite_state(), None);
    assert_eq!(
        body(&app),
        before,
        "the forward is as it was, word for word"
    );
}

#[test]
fn nothing_written_answered_or_typed_reaches_the_log() {
    support::logged::keep();
    let mut app = start("rewrite-log");
    let tools = app.with_ai(Tool::Codex);
    // Words no other test uses, since every test's lines are kept together.
    let first = r#"<p id="b-0">Zuqavimfirst wexlanswer plorbixone.</p>"#;
    let second = r#"<p id="b-0">Zuqavimsecond drummelanswer plorbixtwo vantorqthree.</p>"#;
    tools.answers(first);
    app.key(Key::Enter);
    app.key(Key::R);
    app.type_text("Zuqavimdraft fennickwritten");
    app.press(Key::A, COMMAND);
    let from = support::logged::lines().len();
    // A request's one line, by how many characters went in and came back.
    let line_of = |sent: &str, answer: &str| {
        format!(
            ", {} in, {} out",
            sent.trim_end_matches('\n').chars().count(),
            answer.chars().count()
        )
    };

    // A whole rewrite: started, answered, changed by a typed instruction, accepted.
    app.press(Key::J, COMMAND);
    assert_eq!(app.mail().rewrite_state(), Some("ready"));
    assert_eq!(
        app.mail().rewrite_text().as_deref(),
        Some("Zuqavimfirst wexlanswer plorbixone.")
    );
    let first_line = line_of(&tools.text(), first);
    tools.answers(second);
    let instruction = panel(&app, "instruction");
    app.click(instruction);
    app.type_text("add the quelmortyped");
    app.key(Key::Enter);
    assert_eq!(app.mail().rewrite_state(), Some("ready"));
    assert_eq!(
        app.mail().rewrite_text().as_deref(),
        Some("Zuqavimsecond drummelanswer plorbixtwo vantorqthree.")
    );
    let second_line = line_of(&tools.text(), second);
    assert!(tools.text().contains("quelmortyped"), "{}", tools.text());
    assert_ne!(first_line, second_line);
    let accept = panel(&app, "accept");
    app.click(accept);
    assert_eq!(app.mail().rewrite_state(), None);
    assert!(body(&app).contains("Zuqavimsecond drummelanswer"));
    assert_eq!(tools.started(), 2);
    // The draft is saved with the rewrite in it, which is more to log about.
    app.wait(1.5);

    let logged = support::logged::lines();
    // This test's two requests each have their one line in what was kept.
    for ends in [first_line.as_str(), second_line.as_str()] {
        let lines = logged[from..]
            .iter()
            .filter(|line| line.contains("ai: Tool(Codex) ok in "))
            .filter(|line| line.ends_with(ends))
            .count();
        assert_eq!(lines, 1, "one line that ends `{ends}`");
    }
    for word in [
        "zuqavim",
        "fennick",
        "wexl",
        "plorbix",
        "drummel",
        "vantorq",
        "quelmor",
    ] {
        for line in &logged {
            assert!(
                !line.to_lowercase().contains(word),
                "`{word}` is in the log: {line}"
            );
        }
    }
}

// No test here writes a message at Inbox Zero: a draft that is open counts as a conversation in
// the inbox, so the inbox isn't at Inbox Zero while one is being written (tried with C, with ⇧C,
// and by emptying the inbox behind a popped-out message). The frame still gives the right pane
// its room back when a rewrite is open at Inbox Zero, should a draft ever be open there.
