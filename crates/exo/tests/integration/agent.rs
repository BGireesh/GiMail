//! The Agent view end to end, as far as getting to it and away from it goes: `3`, `1`, `2` and
//! Escape, the rail's third row and its back area, the palette's `Open Agent`, the page under it
//! staying as it was, the calendar's dialogs over it, what it says while the agent can't run, its
//! link (`exo://…/agent`) after a relaunch, and an event's link (`exo://…/calendar/event/…`)
//! opening the event in the calendar, or saying the event is gone.

use crate::support;

use egui::{CursorIcon, Key, Modifiers, Pos2};
use jiff::civil::date;
use support::{Fixture, start};

/// The rail's rows at 1280×800: Mail, Calendar and Agent, 28px apart.
const RAIL_MAIL: Pos2 = Pos2::new(20.0, 83.0);
const RAIL_CALENDAR: Pos2 = Pos2::new(20.0, 112.0);
const RAIL_AGENT: Pos2 = Pos2::new(20.0, 140.0);
/// The rail under its three rows, which goes back.
const RAIL_BACK: Pos2 = Pos2::new(20.0, 400.0);
/// In the week view at 1280×800: Thursday's 2pm `Calloway: Atlas feedback call`.
const CALLOWAY: Pos2 = Pos2::new(660.0, 520.0);

const COMMAND: Modifiers = Modifiers::MAC_CMD.plus(Modifiers::COMMAND);

fn open_thread(app: &Fixture) -> Option<String> {
    app.mail().thread().map(|thread| thread.id().to_owned())
}

/// Opens `url` in the page, as a click on the link does.
fn follow(app: &mut Fixture, url: &str) {
    let link = exo::links::parse(url).expect("a link");
    app.mail_mut().open_link(&link);
    app.settle();
}

/// Opens the week view and the details of Thursday's Calloway call, then goes back to Mail.
/// Returns the event's key.
fn calloway_key(app: &mut Fixture) -> String {
    app.key(Key::Num2);
    app.settle();
    app.click(CALLOWAY);
    assert_eq!(app.mail().calendar_details(), Some(false));
    let key = app
        .mail()
        .calendar_details_key()
        .expect("the open details' event");
    app.key(Key::Escape);
    app.key(Key::Num1);
    assert_eq!(
        (app.mail().calendar_week(), app.mail().calendar_details()),
        (None, None),
        "back in Mail"
    );
    key
}

#[test]
fn three_opens_the_agent_and_one_and_two_leave_it() {
    let mut app = start("agent-keys");
    assert!(!app.mail().agent_open());
    app.key(Key::Num3);
    assert!(app.mail().agent_open(), "3 from Mail");
    // The input box has the keyboard. Escape gives it to the view, where 1 closes it.
    app.key(Key::Escape);
    assert!(app.mail().agent_open(), "Escape only leaves the box");
    app.key(Key::Num1);
    assert!(!app.mail().agent_open(), "1 goes back to Mail");
    assert_eq!(app.mail().calendar_week(), None);

    app.key(Key::Num3);
    app.key(Key::Escape);
    app.key(Key::Escape);
    assert!(!app.mail().agent_open(), "Escape again closes it");

    app.key(Key::Num3);
    app.key(Key::Escape);
    app.key(Key::Num2);
    assert!(!app.mail().agent_open(), "2 goes on to the week");
    assert_eq!(app.mail().calendar_week(), Some(date(2026, 11, 17)));

    app.key(Key::Num3);
    assert!(app.mail().agent_open(), "3 from the week");
    assert_eq!(app.mail().calendar_week(), None, "one view at a time");
}

#[test]
fn digits_in_the_box_are_typed_and_go_nowhere() {
    let mut app = start("agent-digits");
    app.key(Key::Num3);
    assert!(app.mail().agent_open());
    app.type_text("renewals from 2023, and the 12 invoices after");
    for digit in [Key::Num1, Key::Num2, Key::Num3] {
        app.key(digit);
        assert!(app.mail().agent_open(), "{digit:?} in the box");
        assert_eq!(app.mail().calendar_week(), None, "{digit:?} in the box");
    }
}

#[test]
fn the_rail_s_third_row_opens_the_agent() {
    let mut app = start("agent-rail");
    app.click(RAIL_AGENT);
    assert!(app.mail().agent_open());
    assert_eq!(
        app.mail().hint_text().as_deref(),
        Some("Next time, hit 3 to go to Agent instantly!")
    );
    app.click(RAIL_MAIL);
    assert!(!app.mail().agent_open(), "the rail's Mail");
    assert_eq!(app.mail().calendar_week(), None);

    app.click(RAIL_AGENT);
    assert!(app.mail().agent_open());
    app.click(RAIL_CALENDAR);
    assert!(!app.mail().agent_open(), "the rail's Calendar");
    assert_eq!(app.mail().calendar_week(), Some(date(2026, 11, 17)));
    app.click(RAIL_AGENT);
    assert!(app.mail().agent_open());
    assert_eq!(app.mail().calendar_week(), None);
}

#[test]
fn the_rail_s_back_area_closes_the_agent_and_leaves_the_page_under_it() {
    let mut app = start("agent-rail-back");
    // On the home list with nothing open, the view is all there is to go back from.
    assert_ne!(app.hover(RAIL_BACK), CursorIcon::PointingHand);
    app.key(Key::Num3);
    assert!(app.mail().agent_open());
    assert_eq!(app.hover(RAIL_BACK), CursorIcon::PointingHand);
    app.click(RAIL_BACK);
    assert!(!app.mail().agent_open(), "back from the view over the list");
    assert_ne!(app.hover(RAIL_BACK), CursorIcon::PointingHand);

    // Over a conversation, back closes the view and only the view.
    app.key(Key::G);
    app.key(Key::T);
    app.key(Key::Enter);
    let opened = open_thread(&app).expect("a conversation opens");
    let list = app.mail().list().clone();
    app.key(Key::Num3);
    assert!(app.mail().agent_open());
    app.click(RAIL_BACK);
    assert!(!app.mail().agent_open(), "back from the view");
    assert_eq!(
        (app.mail().list(), open_thread(&app)),
        (&list, Some(opened)),
        "the conversation under the view is still open"
    );
    // And back again goes on from there, out of the conversation.
    app.click(RAIL_BACK);
    assert_eq!(open_thread(&app), None);
    assert_eq!(app.mail().list(), &list);
}

#[test]
fn calendar_settings_over_the_agent_has_the_keyboard() {
    let mut app = start("agent-calendar-settings");
    app.key(Key::Num3);
    app.press(Key::K, COMMAND);
    app.type_text("Calendar Settings");
    app.key(Key::Enter);
    assert!(app.mail().calendar_settings_open());
    assert!(app.mail().agent_open(), "the view is up under the dialog");
    // Escape is the dialog's: it closes, and the keyboard is still in the view's box.
    app.key(Key::Escape);
    assert!(!app.mail().calendar_settings_open(), "Escape closes it");
    assert!(app.mail().agent_open());
    app.key(Key::Escape);
    assert!(app.mail().agent_open(), "Escape leaves the box");
    app.key(Key::Escape);
    assert!(!app.mail().agent_open(), "and then closes the view");
}

#[test]
fn the_calendar_s_prompt_over_the_agent_has_the_keyboard_and_the_form_waits_under_it() {
    let mut app = start("agent-calendar-prompt");
    // A new event in the right pane, with a title, so that discarding it asks first.
    app.key(Key::B);
    app.type_text("Lunch with Lena");
    assert_eq!(app.mail().calendar_form(), Some(true));
    // The view opens over it by its link, as it does from history: the form has the keyboard,
    // so `3` would type in it.
    follow(&mut app, "exo://maya@brightmoor.co/agent");
    assert!(app.mail().agent_open());
    assert_eq!(
        app.mail().calendar_form(),
        Some(true),
        "the form is kept under the view"
    );
    app.press(Key::K, COMMAND);
    app.type_text("Discard Event");
    app.key(Key::Enter);
    assert_eq!(app.mail().calendar_prompt(), Some("Discard this event?"));
    assert!(app.mail().agent_open(), "the prompt is over the view");
    // Escape is the prompt's Cancel, and nothing else's.
    app.key(Key::Escape);
    assert_eq!(
        app.mail().calendar_prompt(),
        None,
        "Escape answers the prompt"
    );
    assert_eq!(
        app.mail().calendar_form(),
        Some(true),
        "Cancel keeps the event"
    );
    assert!(app.mail().agent_open());
    // The keyboard is back in the view's box, where it was.
    app.key(Key::Escape);
    assert!(app.mail().agent_open(), "Escape leaves the box");
    app.key(Key::Escape);
    assert!(!app.mail().agent_open(), "and then closes the view");
    // The form is as it was left.
    let (title, _) = app.mail().calendar_form_values().expect("the form");
    assert_eq!(title, "Lunch with Lena");
}

#[test]
fn the_palette_opens_the_agent() {
    let mut app = start("agent-palette");
    app.press(Key::K, COMMAND);
    app.type_text("Open Agent");
    app.key(Key::Enter);
    assert!(app.mail().agent_open());
}

#[test]
fn a_conversation_open_in_mail_is_still_open_after_the_agent_closes() {
    let mut app = start("agent-over-thread");
    app.key(Key::G);
    app.key(Key::T);
    app.key(Key::Enter);
    let opened = open_thread(&app).expect("a conversation opens");
    let list = app.mail().list().clone();
    app.key(Key::Num3);
    assert!(app.mail().agent_open(), "3 from a conversation");
    app.key(Key::Escape);
    app.key(Key::Num1);
    assert!(!app.mail().agent_open());
    assert_eq!(
        (app.mail().list(), open_thread(&app)),
        (&list, Some(opened)),
        "the page under the view is as it was"
    );
}

#[test]
fn without_ai_the_view_says_so() {
    let mut app = start("agent-gate-none");
    assert_eq!(app.mail().agent_gate(), None, "closed, it says nothing");
    app.key(Key::Num3);
    app.settle();
    assert_eq!(
        app.mail().agent_gate().as_deref(),
        Some("AI isn't available on this Mac.")
    );
    assert_eq!(
        app.mail().agent_gate_button(),
        None,
        "there are no AI settings to open"
    );
}

#[test]
fn with_ai_off_the_view_says_so_and_links_to_the_settings() {
    let mut app = start("agent-gate-off");
    let stand_ins = app.with_ai(exo_ai::Tool::Claude);
    app.key(Key::Num3);
    app.settle();
    assert_eq!(app.mail().agent_gate(), None, "Claude Code, and AI on");
    assert_eq!(app.mail().agent_gate_button(), None);

    stand_ins.ai().set_on(false);
    app.settle();
    assert_eq!(app.mail().agent_gate().as_deref(), Some("AI is off."));
    let button = app
        .mail()
        .agent_gate_button()
        .expect("`Open AI settings` is drawn");
    assert!(!app.mail().settings_dialog_open());
    app.click(button.center());
    assert!(app.mail().settings_dialog_open(), "the AI settings");
}

#[test]
fn with_codex_chosen_the_view_asks_for_claude_code() {
    let mut app = start("agent-gate-codex");
    let _stand_ins = app.with_ai(exo_ai::Tool::Codex);
    app.key(Key::Num3);
    app.settle();
    assert_eq!(
        app.mail().agent_gate().as_deref(),
        Some("Agent needs Claude Code. Codex is chosen in Settings.")
    );
    assert!(app.mail().agent_gate_button().is_some());
}

#[test]
fn the_agent_s_link_opens_it_and_comes_back_after_a_relaunch() {
    let dir = std::env::temp_dir().join(format!("exo-agent-state-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("a folder");
    let keep = |app: &mut Fixture| {
        let ctx = app.harness.ctx.clone();
        app.harness.state_mut().keep_tabs(&ctx, &dir);
        app.settle();
    };
    let mut app = start("agent-relaunch");
    keep(&mut app);
    follow(&mut app, "exo://maya@brightmoor.co/agent");
    assert!(app.mail().agent_open());
    assert_eq!(app.harness.state().tab_titles()[0], "Agent - Exo");
    // A chat's link opens the view too. A chat the store doesn't have shows as a new one.
    app.key(Key::Escape);
    app.key(Key::Num1);
    follow(&mut app, "exo://maya@brightmoor.co/agent/4f8a1c2b9d3e7a60");
    assert!(app.mail().agent_open());
    app.relaunch();
    keep(&mut app);
    assert!(app.mail().agent_open(), "the tab comes back on the view");
    assert_eq!(app.harness.state().tab_titles()[0], "Agent - Exo");
    // A link to a list closes it.
    follow(&mut app, "exo://maya@brightmoor.co/label/sent");
    assert!(!app.mail().agent_open());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_event_s_link_opens_the_event_in_the_calendar() {
    let mut app = start("agent-event-link");
    let key = calloway_key(&mut app);
    let day = date(2026, 11, 19);
    let url = exo::links::event_url("maya@brightmoor.co", &key, day);
    assert!(
        url.starts_with("exo://maya@brightmoor.co/calendar/event/")
            && url.ends_with("?day=2026-11-19"),
        "{url}"
    );
    // From the Agent view, which the week takes the place of.
    app.key(Key::Num3);
    follow(&mut app, &url);
    assert!(!app.mail().agent_open());
    assert_eq!(app.mail().calendar_week(), Some(day));
    assert_eq!(app.mail().calendar_details(), Some(false));
    assert_eq!(app.mail().calendar_details_key(), Some(key));
}

#[test]
fn an_event_s_link_without_its_day_finds_the_event() {
    let mut app = start("agent-event-link-no-day");
    let key = calloway_key(&mut app);
    let url = exo::links::event_url("maya@brightmoor.co", &key, date(2026, 11, 19));
    let without_day = url.split('?').next().expect("a path");
    let link = exo::links::parse(without_day).expect("a link");
    app.mail_mut().open_link(&link);
    app.run_until("the event's details", |app| {
        app.mail().calendar_details_key().is_some()
    });
    assert_eq!(app.mail().calendar_week(), Some(date(2026, 11, 19)));
    assert_eq!(app.mail().calendar_details_key(), Some(key));
}

#[test]
fn a_link_to_an_event_that_is_gone_says_so() {
    let mut app = start("agent-event-link-gone");
    let link = exo::links::parse("exo://maya@brightmoor.co/calendar/event/retired-offsite-2019")
        .expect("a link");
    app.mail_mut().open_link(&link);
    app.run_until("the toast", |app| app.mail().toast_text().is_some());
    assert_eq!(
        app.mail().toast_text(),
        Some("That event isn't on the calendar any more.")
    );
    assert_eq!(
        app.mail().calendar_week(),
        Some(date(2026, 11, 17)),
        "the week on today"
    );
    assert_eq!(app.mail().calendar_details(), None);
}

#[test]
fn a_link_to_an_event_that_is_gone_says_so_whatever_day_it_names() {
    let mut app = start("agent-event-link-gone-day");
    let url = exo::links::event_url(
        "maya@brightmoor.co",
        "maya@brightmoor.co_retired-offsite-2019",
        date(2026, 11, 19),
    );
    let link = exo::links::parse(&url).expect("a link");
    app.mail_mut().open_link(&link);
    app.run_until("the toast", |app| app.mail().toast_text().is_some());
    assert_eq!(
        app.mail().toast_text(),
        Some("That event isn't on the calendar any more.")
    );
    assert_eq!(
        app.mail().calendar_week(),
        Some(date(2026, 11, 17)),
        "the week on today, not on the day of an event that isn't there"
    );
    assert_eq!(app.mail().calendar_details(), None);
    // Nothing is left waiting for the event: the week it was said to be in shows no details.
    follow(
        &mut app,
        "exo://maya@brightmoor.co/calendar/week/2026-11-19",
    );
    assert_eq!(app.mail().calendar_week(), Some(date(2026, 11, 19)));
    assert_eq!(app.mail().calendar_details(), None);
}

#[test]
fn an_event_s_link_with_a_day_the_event_has_left_finds_the_event() {
    let mut app = start("agent-event-link-moved");
    let key = calloway_key(&mut app);
    // The link was written when the call was a week later.
    let url = exo::links::event_url("maya@brightmoor.co", &key, date(2026, 11, 26));
    let link = exo::links::parse(&url).expect("a link");
    app.mail_mut().open_link(&link);
    app.run_until("the event's details", |app| {
        app.mail().calendar_details_key().is_some()
    });
    assert_eq!(
        app.mail().calendar_week(),
        Some(date(2026, 11, 19)),
        "the day the event is on"
    );
    assert_eq!(app.mail().calendar_details_key(), Some(key));
    assert_ne!(
        app.mail().toast_text(),
        Some("That event isn't on the calendar any more."),
        "the event is on the calendar"
    );
}

#[test]
fn an_event_s_link_with_a_day_that_is_not_one_looks_for_the_event() {
    let mut app = start("agent-event-link-bad-day");
    let key = calloway_key(&mut app);
    let url = exo::links::event_url("maya@brightmoor.co", &key, date(2026, 11, 19));
    let path = url.split('?').next().expect("a path");
    // A year no calendar has, a year before year 0, and words.
    for day in ["12026-11-19", "-002026-11-19", "next thursday"] {
        let link = exo::links::parse(&format!("{path}?day={day}")).expect("a link");
        app.mail_mut().open_link(&link);
        app.run_until("the event's details", |app| {
            app.mail().calendar_details_key().is_some()
        });
        assert_eq!(
            app.mail().calendar_week(),
            Some(date(2026, 11, 19)),
            "{day:?}"
        );
        assert_eq!(
            app.mail().calendar_details_key(),
            Some(key.clone()),
            "{day:?}"
        );
        // Back to Mail for the next one.
        app.key(Key::Escape);
        app.key(Key::Num1);
        assert_eq!(app.mail().calendar_week(), None, "{day:?}");
    }
}
