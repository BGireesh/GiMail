//! Improve writing end to end: the AI button in a draft's selection bar, the panel beside the
//! draft, Accept and Discard, the follow-ups and a typed instruction, and every way a rewrite is
//! dropped, on mock-servers with stand-ins for Claude Code and Codex (`support/ai.rs`).

use crate::support;

use egui::{Key, Modifiers, Pos2};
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
    assert_eq!(
        words(&tools.text()),
        SHORTER_TEXT,
        "the instruction starts from the rewrite on screen"
    );
    assert!(
        tools
            .instructions()
            .ends_with("Change it as the instruction on the next line says.\nmake it warmer"),
        "{}",
        tools.instructions()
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

    // ⌘Enter has nothing to accept, and doesn't send the draft from under the panel.
    app.press(Key::Enter, COMMAND);
    assert_eq!(body(&app), edited);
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
}

#[test]
fn a_draft_in_an_app_without_ai_settings_sends_nothing() {
    let mut app = start("rewrite-no-ai");
    reply_selected(&mut app);
    let before = body(&app);
    let sparkle = ai_button(&app);
    app.click(sparkle);
    assert_eq!(app.mail().rewrite_state(), Some("failed"));
    assert_eq!(app.mail().rewrite_message().as_deref(), Some(AI_OFF));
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
    // ⌘Enter has nothing to accept, and doesn't send the draft from under the panel.
    app.press(Key::Enter, COMMAND);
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
fn a_popped_out_message_at_inbox_zero_gets_the_panel_in_the_right_pane() {
    let mut app = start("rewrite-inbox-zero");
    let tools = app.with_ai(Tool::Codex);
    tools.answers(BETTER);
    // Every conversation marked done: ⌘A, then E.
    app.press(Key::A, COMMAND);
    app.key(Key::E);
    app.settle();
    assert!(app.mail().inbox().at_inbox_zero());

    // Popped out, the message is over the inbox, which stays at Inbox Zero.
    app.press(Key::C, Modifiers::SHIFT);
    assert!(
        app.mail().compose_popped_out(),
        "⇧C writes a new message popped out"
    );
    assert!(app.mail().inbox().at_inbox_zero(), "zero: popped");
    app.type_text("priya@brightmoor.co");
    assert!(app.mail().inbox().at_inbox_zero(), "zero: to");
    app.key(Key::Enter);
    assert!(app.mail().inbox().at_inbox_zero(), "zero: enter");
    app.key(Key::Tab);
    app.type_text("Lunch plans");
    assert!(app.mail().inbox().at_inbox_zero(), "zero: subject");
    app.key(Key::Tab);
    app.type_text(WRITTEN);
    assert!(app.mail().inbox().at_inbox_zero(), "zero: body");
    app.press(Key::A, COMMAND);
    let before = body(&app);
    assert!(
        app.mail().inbox().at_inbox_zero(),
        "at Inbox Zero with the message written"
    );

    let sparkle = ai_button(&app);
    app.click(sparkle);
    assert_eq!(app.mail().rewrite_state(), Some("ready"));
    assert_eq!(app.mail().rewrite_text().as_deref(), Some(BETTER_TEXT));
    assert!(app.mail().inbox().at_inbox_zero(), "still at Inbox Zero");
    assert!(app.mail().compose_popped_out());
    assert_eq!(body(&app), before);
    let window = app.harness.ctx.content_rect();
    let pane = app.mail().right_pane();
    for name in ["accept", "discard", "shorten", "instruction", "close"] {
        let control = app
            .mail()
            .rewrite_button(name)
            .unwrap_or_else(|| panic!("the panel shows `{name}`"));
        assert!(
            pane.contains_rect(control) && window.contains_rect(control),
            "`{name}` is in the right pane: {control:?} in {pane:?}"
        );
    }

    let accept = panel(&app, "accept");
    app.click(accept);
    assert_eq!(app.mail().rewrite_state(), None);
    assert!(app.mail().compose_popped_out(), "the message is still open");
    let after = body(&app);
    assert!(
        after.contains(BETTER_TEXT) && !after.contains(WRITTEN),
        "{after}"
    );
    app.press(Key::Z, COMMAND);
    assert_eq!(body(&app), before, "one undo brings the original back");
    assert_eq!(tools.started(), 1);
}
