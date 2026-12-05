//! The AI dialog has a switch, and while it's on a row for each AI tool `exo_ai` knows and for
//! the API key, with whether each is signed in. A radio picks the row every AI request goes to.
//! Under the rows, `Test` asks that row for one word and `Look again` checks the rows afresh.
//! `Add key` opens a small form for an API key, which is drawn as dots. Every choice applies at
//! once, and there's no Save but the key's. It's Exo's own.

use std::collections::BTreeMap;

use egui::{Color32, Context, CursorIcon, Id, Pos2, Rect, Sense, Ui, pos2, vec2};
use exo_ai::{Choice, Provider, Row, State as RowState, Tested, Tool};
use exo_ui::{
    ActionKind, DIALOG_ACTION_HEIGHT, DIALOG_SWITCH_ROW_HEIGHT, Dialog, DialogAction, DialogInput,
    DialogResponse, Family, Font, SwitchRow, TextStyle, paint_radio,
};

use super::notes::{elide_start, shown_path};

/// 12px/20px lines, as the Notes dialog's.
const LINE: TextStyle = TextStyle::new(Font::new(Family::Sans, 400), 12.0, 20.0);
/// The switch's row, a header's gap under the title.
const SWITCH_ABOVE: f32 = 16.0;
/// The sentence under the switch.
const INTRO_ABOVE: f32 = 8.0;
/// The rows, the form, and `Test`, each a footer's padding under what's above it.
const SECTION_ABOVE: f32 = 17.0;
/// `Look again`, under `Test`.
const LOOK_ABOVE: f32 = 8.0;
/// The body's padding under its last line.
const BODY_BOTTOM: f32 = 4.0;
/// The 12px radio, 3px below its line's top and 7px before its label.
const RADIO: f32 = 12.0;
const RADIO_TOP: f32 = 3.0;
const RADIO_GAP: f32 = 7.0;
/// Where a row's state starts, from the body's left. The longest name ends before it.
const STATE_LEFT: f32 = 170.0;
/// The gap between a row's state and its links or path, and between two radios on a line.
const LINK_GAP: f32 = 8.0;
const PROVIDER_GAP: f32 = 24.0;
/// The key form: the field 8px under the providers, an error 4px under the field's rule, and the
/// buttons 12px under that, 8px apart.
const FIELD_ABOVE: f32 = 8.0;
const ERROR_ABOVE: f32 = 4.0;
const ACTIONS_ABOVE: f32 = 12.0;
const ACTIONS_GAP: f32 = 8.0;
/// A plain button's label starts 12px inside it, so `Test` sits that far out.
const ACTION_INSET: f32 = 12.0;
/// The text beside `Test`, centred on the button.
const TESTED_TOP: f32 = (DIALOG_ACTION_HEIGHT - 20.0) / 2.0;
/// The dialog's card is Snow's in either theme: labels `rgba(0, 0, 0, .85)`, footers
/// `rgba(0, 0, 0, .6)`, as the Notes dialog's.
const LABEL_INK: Color32 = Color32::from_rgba_premultiplied(0, 0, 0, 217);
const FOOTER_INK: Color32 = Color32::from_rgba_premultiplied(0, 0, 0, 153);
/// The ring of a radio that can't be picked, half a radio's.
const RING_OFF: Color32 = Color32::from_rgba_premultiplied(0, 0, 0, 51);
/// The links, in the dialogs' link blue.
const LINK_INK: Color32 = Color32::from_rgb(0x54, 0xac, 0xdc);
/// What went wrong, in the dialogs' critical red.
const ERROR_INK: Color32 = Color32::from_rgb(0xef, 0x8e, 0x8e);
/// The most characters the key field holds. A key longer than `exo_ai` keeps is refused on Save.
const MAX_TYPED: usize = 2 * exo_ai::key::MAX_KEY;
/// What a typed key is drawn as, a dot per character.
const DOT: char = '\u{2022}';

const TITLE: &str = "AI";
const SWITCH: &str = "Use AI";
const INTRO: &str = "Email sends the text you ask it to work on to the tool you choose below.";
const API_KEY: &str = "API key";
const CHOOSE: &str = "Choose\u{2026}";
const ADD_KEY: &str = "Add key";
const REPLACE: &str = "Replace";
const REMOVE: &str = "Remove";
const TEST: &str = "Test";
const LOOK_AGAIN: &str = "Look again";
const KEY_PLACEHOLDER: &str = "API key";

/// Something done in the dialog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// The switch, turned on or off.
    SetOn(bool),
    /// A row's radio: every request goes to it from now on.
    Choose(Choice),
    /// `Choose…` on a tool that wasn't found: point at its program in a file chooser.
    ChoosePath(Tool),
    /// `Test`.
    Test,
    /// `Look again`.
    LookAgain,
    /// `Add key`, which opens the key form.
    AddKey,
    /// `Replace` on a saved key, which opens the key form on its provider.
    ReplaceKey(Provider),
    /// A provider's radio in the key form.
    KeyProvider(Provider),
    /// The key form's `Save`, or Enter in its field.
    SaveKey,
    /// The key form's `Cancel`.
    CancelKey,
    /// `Remove` on a saved key.
    RemoveKey(Provider),
}

/// The key form: whose key is typed, and what's typed so far.
pub struct KeyForm {
    open: bool,
    provider: Provider,
    typed: String,
    error: Option<String>,
    /// The field takes the keyboard on the form's first frame.
    focus_pending: bool,
}

impl Default for KeyForm {
    /// Closed, on the first provider.
    fn default() -> Self {
        Self {
            open: false,
            provider: Provider::Anthropic,
            typed: String::new(),
            error: None,
            focus_pending: false,
        }
    }
}

/// Leaves the typed key out, so it can't end up in a log.
impl std::fmt::Debug for KeyForm {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KeyForm")
            .field("open", &self.open)
            .field("provider", &self.provider)
            .field(
                "typed",
                &format_args!("{} characters", self.typed.chars().count()),
            )
            .field("error", &self.error)
            .finish_non_exhaustive()
    }
}

impl KeyForm {
    /// Opens the form on `provider` with nothing typed.
    pub fn open(&mut self, provider: Provider) {
        self.close();
        self.open = true;
        self.provider = provider;
        self.focus_pending = true;
    }

    /// Closes the form and forgets what was typed.
    pub fn close(&mut self) {
        self.open = false;
        // A new `String`, so the old one's buffer goes too.
        self.typed = String::new();
        self.error = None;
        self.focus_pending = false;
    }

    /// Whether the form shows.
    #[cfg(test)]
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Whose key is typed.
    pub fn provider(&self) -> Provider {
        self.provider
    }

    /// Types the key for `provider` instead.
    pub fn set_provider(&mut self, provider: Provider) {
        self.provider = provider;
        self.error = None;
    }

    /// What's typed.
    pub fn typed(&self) -> &str {
        &self.typed
    }

    /// Shows `error` under the field until the key is edited.
    pub fn set_error(&mut self, error: String) {
        self.error = Some(error);
    }
}

/// What the dialog keeps between frames.
#[derive(Debug, Default)]
pub struct State {
    /// The key form.
    pub form: KeyForm,
    /// Why a path chosen by hand was refused, on that tool's row.
    pub path_errors: BTreeMap<Tool, String>,
    /// The handle's version when the dialog was last drawn.
    pub seen: Option<u64>,
}

/// What the dialog draws, as the handle has it this frame.
pub struct View<'a> {
    /// Whether the switch is on.
    pub on: bool,
    /// The rows, as [`exo_ai::Ai::rows`] gives them.
    pub rows: &'a [Row],
    /// How the last test went.
    pub tested: &'a Tested,
    /// The key form.
    pub form: &'a mut KeyForm,
    /// Why a path chosen by hand was refused, by tool.
    pub path_errors: &'a BTreeMap<Tool, String>,
}

/// A line of the dialog's body, top to bottom.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Line {
    /// The switch.
    Switch,
    /// The sentence under it.
    Intro,
    /// Row `0` of the view's rows.
    Row(usize),
    /// The key form, with an error under its field or not.
    Form { error: bool },
    /// `Test` and how the last test went.
    Test,
    /// `Look again`.
    LookAgain,
}

impl Line {
    /// The gap over the line.
    fn above(self) -> f32 {
        match self {
            Line::Switch => SWITCH_ABOVE,
            Line::Intro => INTRO_ABOVE,
            Line::Row(0) | Line::Form { .. } | Line::Test => SECTION_ABOVE,
            Line::Row(_) => 0.0,
            Line::LookAgain => LOOK_ABOVE,
        }
    }

    /// The line's own height.
    fn height(self) -> f32 {
        match self {
            Line::Switch => DIALOG_SWITCH_ROW_HEIGHT,
            Line::Intro | Line::Row(_) | Line::LookAgain => LINE.line_height,
            Line::Form { error } => {
                let error = if error {
                    ERROR_ABOVE + LINE.line_height
                } else {
                    0.0
                };
                LINE.line_height
                    + FIELD_ABOVE
                    + LINE.line_height
                    + 1.0
                    + error
                    + ACTIONS_ABOVE
                    + DIALOG_ACTION_HEIGHT
            }
            Line::Test => DIALOG_ACTION_HEIGHT,
        }
    }
}

/// The lines the dialog shows: the switch and its sentence alone while AI is off.
pub(super) fn lines(on: bool, rows: usize, form: &KeyForm) -> Vec<Line> {
    let mut lines = vec![Line::Switch, Line::Intro];
    if !on {
        return lines;
    }
    lines.extend((0..rows).map(Line::Row));
    if form.open {
        lines.push(Line::Form {
            error: form.error.is_some(),
        });
    }
    lines.extend([Line::Test, Line::LookAgain]);
    lines
}

/// How tall a body of `lines` is.
pub(super) fn body_height(lines: &[Line]) -> f32 {
    lines
        .iter()
        .map(|line| line.above() + line.height())
        .sum::<f32>()
        + BODY_BOTTOM
}

/// What a row says about its tool or key.
pub fn state_text(row: &Row) -> String {
    match (&row.state, row.choice) {
        (RowState::SignedIn, _) => "Signed in".to_owned(),
        (RowState::NotSignedIn, Choice::Tool(tool)) => {
            format!("Not signed in. In Terminal, run: {}", tool.sign_in_hint())
        }
        (RowState::NotSignedIn, Choice::Key(_)) => "Not signed in".to_owned(),
        (RowState::NotFound, _) => "Not found".to_owned(),
        (RowState::Unchecked, _) => "Checking\u{2026}".to_owned(),
        (RowState::CouldNotCheck, _) => "Couldn't check".to_owned(),
        (RowState::NoKey, _) => "No key saved".to_owned(),
        (RowState::Key { ending }, _) if ending.is_empty() => "Key saved".to_owned(),
        (RowState::Key { ending }, _) => format!("Key ending in {ending}"),
    }
}

/// What shows beside `Test`.
pub fn tested_text(tested: &Tested) -> String {
    match tested {
        Tested::Never => String::new(),
        Tested::Running => "Testing\u{2026}".to_owned(),
        Tested::Answered { choice, seconds } => {
            let unit = if *seconds == 1 { "second" } else { "seconds" };
            format!("{} answered in {seconds} {unit}.", choice.name())
        }
        Tested::Failed(error) => error.to_string(),
    }
}

/// What a row is called. The key's row names its provider only when both have a key.
fn row_name(row: &Row, rows: &[Row]) -> String {
    let keys = rows
        .iter()
        .filter(|row| matches!(row.choice, Choice::Key(_)))
        .count();
    match row.choice {
        Choice::Key(_) if keys < 2 => API_KEY.to_owned(),
        choice => choice.name(),
    }
}

/// What a click on `row`'s radio or name does: it picks the row, unless the row can't be picked
/// or is the one picked.
fn pick(row: &Row) -> Option<Event> {
    (row.state.can_be_picked() && !row.chosen).then_some(Event::Choose(row.choice))
}

/// Draws the dialog over `area` and returns what was done in it.
pub fn dialog(
    ctx: &Context,
    area: Rect,
    open: bool,
    view: View<'_>,
) -> DialogResponse<Option<Event>> {
    let lines = lines(view.on, view.rows.len(), view.form);
    Dialog::new("ai", TITLE, body_height(&lines))
        .show(ctx, area, open, |ui, body| show(ui, body, &lines, view))
}

fn show(ui: &mut Ui, body: Rect, lines: &[Line], view: View<'_>) -> Option<Event> {
    let View {
        on,
        rows,
        tested,
        form,
        path_errors,
    } = view;
    let mut event = None;
    let mut y = body.top();
    for line in lines {
        y += line.above();
        let at = pos2(body.left(), y);
        let done = match *line {
            Line::Switch => switch(ui, at, body.width(), on),
            Line::Intro => {
                LINE.paint_line(ui.painter(), at, INTRO, FOOTER_INK, Some(body.width()));
                None
            }
            Line::Row(index) => tool_row(ui, at, body.width(), index, rows, path_errors),
            Line::Form { .. } => key_form(ui, at, body.width(), form),
            Line::Test => test_line(ui, at, body.width(), tested),
            Line::LookAgain => link(ui, ui.id().with("ai-look-again"), at, LOOK_AGAIN)
                .0
                .then_some(Event::LookAgain),
        };
        event = done.or(event);
        y += line.height();
    }
    event
}

/// The switch's row. A click anywhere on it turns AI the other way.
fn switch(ui: &Ui, at: Pos2, width: f32, on: bool) -> Option<Event> {
    SwitchRow::dialog(exo_ui::id(ui.ctx(), "ai-use"), at, width, SWITCH, on)
        .slider_id(exo_ui::id(ui.ctx(), "ai-use-slider"))
        .show(ui)
        .clicked()
        .then_some(Event::SetOn(!on))
}

/// One row: its radio and name, its state, then its links or the path the tool was found at.
fn tool_row(
    ui: &Ui,
    at: Pos2,
    width: f32,
    index: usize,
    rows: &[Row],
    path_errors: &BTreeMap<Tool, String>,
) -> Option<Event> {
    let row = rows.get(index)?;
    let painter = ui.painter().clone();
    let can_be_picked = row.state.can_be_picked();
    let mut event = None;

    // A row that can't be picked is in the footer's ink and takes no click.
    let name = row_name(row, rows);
    let name_left = at.x + RADIO + RADIO_GAP;
    if can_be_picked {
        paint_radio(&painter, pos2(at.x, at.y + RADIO_TOP), row.chosen);
    } else {
        let center = pos2(at.x, at.y + RADIO_TOP) + vec2(RADIO / 2.0, RADIO / 2.0);
        painter.circle_stroke(center, 5.5, egui::Stroke::new(1.0, RING_OFF));
    }
    let ink = if can_be_picked { LABEL_INK } else { FOOTER_INK };
    let name_width = LINE.paint_line(&painter, pos2(name_left, at.y), &name, ink, None);
    if can_be_picked {
        let hit = Rect::from_min_size(at, vec2(RADIO + RADIO_GAP + name_width, LINE.line_height));
        let response = ui
            .interact(hit, ui.id().with(("ai-row", index)), Sense::click())
            .on_hover_cursor(CursorIcon::PointingHand);
        if response.clicked() {
            event = pick(row);
        }
    }

    // The state, or why the path chosen by hand was refused.
    let refused = match row.choice {
        Choice::Tool(tool) => path_errors.get(&tool),
        Choice::Key(_) => None,
    };
    let (state, state_ink) = match refused {
        Some(error) => (error.clone(), ERROR_INK),
        None => (state_text(row), FOOTER_INK),
    };
    let right = at.x + width;
    let mut x = at.x + STATE_LEFT;
    x += LINE.paint_line(&painter, pos2(x, at.y), &state, state_ink, Some(right - x)) + LINK_GAP;

    let links = match (&row.state, row.choice) {
        (RowState::NotFound, Choice::Tool(tool)) => {
            [(CHOOSE, Some(Event::ChoosePath(tool))), ("", None)]
        }
        (RowState::NoKey, _) => [(ADD_KEY, Some(Event::AddKey)), ("", None)],
        (RowState::Key { .. }, Choice::Key(provider)) => [
            (REPLACE, Some(Event::ReplaceKey(provider))),
            (REMOVE, Some(Event::RemoveKey(provider))),
        ],
        _ => [("", None), ("", None)],
    };
    for (text, done) in links {
        let Some(done) = done else {
            continue;
        };
        let id = ui.id().with(("ai-link", index, text));
        let (clicked, link_width) = link(ui, id, pos2(x, at.y), text);
        if clicked {
            event = Some(done);
        }
        x += link_width + LINK_GAP;
    }

    // Where the tool was found, its start elided to fit. A row that says what to run has no
    // room for it.
    if let Some(path) = &row.path
        && row.state != RowState::NotSignedIn
        && refused.is_none()
    {
        let room = right - x;
        let path = shown_path(&path.display().to_string());
        let path = elide_start(&path, |text| LINE.width(ui.ctx(), text) <= room);
        if room > 0.0 {
            LINE.paint_line(&painter, pos2(x, at.y), &path, FOOTER_INK, None);
        }
    }
    event
}

/// The key form, under the rows' names: the providers, the field, an error, then the buttons.
fn key_form(ui: &mut Ui, at: Pos2, width: f32, form: &mut KeyForm) -> Option<Event> {
    let ctx = ui.ctx().clone();
    let painter = ui.painter().clone();
    let left = at.x + RADIO + RADIO_GAP;
    let right = at.x + width;
    let mut event = None;

    let mut x = left;
    for provider in Provider::ALL {
        let name = provider.name();
        paint_radio(
            &painter,
            pos2(x, at.y + RADIO_TOP),
            provider == form.provider,
        );
        let name_width = LINE.paint_line(
            &painter,
            pos2(x + RADIO + RADIO_GAP, at.y),
            name,
            LABEL_INK,
            None,
        );
        let hit = Rect::from_min_size(
            pos2(x, at.y),
            vec2(RADIO + RADIO_GAP + name_width, LINE.line_height),
        );
        let response = ui
            .interact(hit, ui.id().with(("ai-provider", name)), Sense::click())
            .on_hover_cursor(CursorIcon::PointingHand);
        if response.clicked() && provider != form.provider {
            event = Some(Event::KeyProvider(provider));
        }
        x = hit.right() + PROVIDER_GAP;
    }

    // The field shows a dot for each character typed.
    let mut y = at.y + LINE.line_height + FIELD_ABOVE;
    let id = exo_ui::id(&ctx, "ai-key-input");
    let line = Rect::from_min_size(pos2(left, y), vec2(right - left, LINE.line_height));
    let before = form.typed.chars().count();
    let response = DialogInput::new(LINE, KEY_PLACEHOLDER)
        .error(form.error.is_some())
        .show_with(ui, id, &mut form.typed, line, key_field);
    if response.changed() || form.typed.chars().count() != before {
        if form.typed.chars().count() > MAX_TYPED {
            form.typed = form.typed.chars().take(MAX_TYPED).collect();
        }
        form.error = None;
    }
    if std::mem::take(&mut form.focus_pending) {
        let end = egui::text::CCursor::new(form.typed.chars().count());
        exo_ui::focus_field(&ctx, id, egui::text::CCursorRange::one(end));
    }
    if response.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter)) {
        event = Some(Event::SaveKey);
    }
    y += LINE.line_height + 1.0;

    if let Some(error) = &form.error {
        y += ERROR_ABOVE;
        LINE.paint_line(
            &painter,
            pos2(left, y),
            error,
            ERROR_INK,
            Some(right - left),
        );
        y += LINE.line_height;
    }

    // Save at the right, Cancel before it.
    y += ACTIONS_ABOVE;
    let mut action_right = right;
    for (label, kind, done) in [
        ("Save", ActionKind::Primary, Event::SaveKey),
        ("Cancel", ActionKind::Plain, Event::CancelKey),
    ] {
        let action = DialogAction::new(label, kind);
        let action_width = action.width(&ctx);
        let rect = Rect::from_min_size(
            pos2(action_right - action_width, y),
            vec2(action_width, DIALOG_ACTION_HEIGHT),
        );
        if action
            .show(ui, exo_ui::id(&ctx, ("ai-key-action", label)), rect)
            .clicked()
        {
            event = Some(done);
        }
        action_right = rect.left() - ACTIONS_GAP;
    }
    event
}

/// `text` as the key field draws it.
fn dots(text: &str) -> String {
    std::iter::repeat_n(DOT, text.chars().count()).collect()
}

/// The key field: a one-line field on `line` that draws dots. egui treats it as a password, so
/// what's typed isn't given to accessibility and can't be copied out.
fn key_field(
    ui: &mut Ui,
    id: Id,
    text: &mut String,
    line: Rect,
    style: &TextStyle,
    color: Color32,
    selection: Color32,
) -> egui::Response {
    let style = *style;
    let mut layouter = |ui: &Ui, text: &dyn egui::TextBuffer, _wrap: f32| {
        let job = egui::text::LayoutJob::single_section(dots(text.as_str()), style.format(color));
        exo_ui::layout(ui.ctx(), job)
    };
    ui.scope_builder(
        egui::UiBuilder::new()
            .max_rect(line)
            .layout(egui::Layout::centered_and_justified(
                egui::Direction::TopDown,
            )),
        |ui| {
            let visuals = ui.visuals_mut();
            visuals.selection.bg_fill = selection;
            visuals.selection.stroke = egui::Stroke::new(0.0, color);
            visuals.text_cursor.stroke = egui::Stroke::new(1.0, color);
            let edit = egui::TextEdit::singleline(text)
                .id(id)
                .password(true)
                .frame(egui::Frame::NONE)
                .margin(egui::Margin::ZERO)
                .desired_width(line.width())
                .layouter(&mut layouter);
            edit.show(ui).response.response
        },
    )
    .inner
}

/// `Test`, and beside it how the last test went. The button does nothing while a test runs.
fn test_line(ui: &Ui, at: Pos2, width: f32, tested: &Tested) -> Option<Event> {
    let ctx = ui.ctx().clone();
    let action = DialogAction::new(TEST, ActionKind::Plain).enabled(*tested != Tested::Running);
    let rect = Rect::from_min_size(
        pos2(at.x - ACTION_INSET, at.y),
        vec2(action.width(&ctx), DIALOG_ACTION_HEIGHT),
    );
    let clicked = action.show(ui, exo_ui::id(&ctx, "ai-test"), rect).clicked();
    let (text, ink) = match tested {
        Tested::Failed(_) => (tested_text(tested), ERROR_INK),
        _ => (tested_text(tested), FOOTER_INK),
    };
    let left = rect.right() + LINK_GAP;
    LINE.paint_line(
        ui.painter(),
        pos2(left, at.y + TESTED_TOP),
        &text,
        ink,
        Some(at.x + width - left),
    );
    clicked.then_some(Event::Test)
}

/// A link reading `text` on the line at `at`. Returns whether it was clicked, and its width.
fn link(ui: &Ui, id: Id, at: Pos2, text: &str) -> (bool, f32) {
    let width = LINE.paint_line(ui.painter(), at, text, LINK_INK, None);
    let hit = Rect::from_min_size(at, vec2(width, LINE.line_height));
    let clicked = ui
        .interact(hit, id, Sense::click())
        .on_hover_cursor(CursorIcon::PointingHand)
        .clicked();
    (clicked, width)
}

#[cfg(test)]
mod tests {
    use exo_ai::AiError;

    use super::*;

    fn row_in(choice: Choice, state: RowState) -> Row {
        Row {
            choice,
            state,
            path: None,
            chosen: false,
        }
    }

    /// A row per tool in `state`, then the row of no key.
    fn rows_in(state: &RowState) -> Vec<Row> {
        let mut rows: Vec<Row> = Tool::ALL
            .into_iter()
            .map(|tool| row_in(Choice::Tool(tool), state.clone()))
            .collect();
        rows.push(row_in(Choice::Key(Provider::Anthropic), RowState::NoKey));
        rows
    }

    #[test]
    fn each_state_reads_as_the_page_says() {
        let tool = Choice::Tool(Tool::Codex);
        let key = Choice::Key(Provider::Openai);
        let read = |choice, state| state_text(&row_in(choice, state));
        assert_eq!(read(tool, RowState::SignedIn), "Signed in");
        assert_eq!(
            read(tool, RowState::NotSignedIn),
            "Not signed in. In Terminal, run: codex login"
        );
        assert_eq!(read(tool, RowState::NotFound), "Not found");
        assert_eq!(read(tool, RowState::Unchecked), "Checking\u{2026}");
        assert_eq!(read(tool, RowState::CouldNotCheck), "Couldn't check");
        assert_eq!(read(key, RowState::NoKey), "No key saved");
        assert_eq!(
            read(
                key,
                RowState::Key {
                    ending: "ab12".into()
                }
            ),
            "Key ending in ab12"
        );
        // Every tool's hint is its own.
        for tool in Tool::ALL {
            assert_eq!(
                read(Choice::Tool(tool), RowState::NotSignedIn),
                format!("Not signed in. In Terminal, run: {}", tool.sign_in_hint())
            );
        }
    }

    #[test]
    fn one_second_is_singular() {
        let answered = |seconds| {
            tested_text(&Tested::Answered {
                choice: Choice::Tool(Tool::Claude),
                seconds,
            })
        };
        assert_eq!(answered(1), "Claude Code answered in 1 second.");
        assert_eq!(answered(2), "Claude Code answered in 2 seconds.");
        assert_eq!(tested_text(&Tested::Never), "");
        assert_eq!(tested_text(&Tested::Running), "Testing\u{2026}");
    }

    #[test]
    fn a_failed_test_shows_the_error_s_sentence() {
        let error = AiError::NotSignedIn(Choice::Tool(Tool::Codex));
        assert_eq!(
            tested_text(&Tested::Failed(error)),
            "Codex isn't signed in. In Terminal, run: codex login"
        );
        let error = AiError::Failed(Choice::Tool(Tool::Claude), "usage limit reached".into());
        assert_eq!(
            tested_text(&Tested::Failed(error)),
            "Claude Code failed: usage limit reached"
        );
    }

    #[test]
    fn the_key_form_forgets_what_was_typed_when_it_closes() {
        let mut form = KeyForm::default();
        form.open(Provider::Openai);
        form.typed.push_str("sk-test-0123456789");
        form.set_error("Enter a key.".into());
        assert!(form.is_open());
        assert_eq!(form.provider(), Provider::Openai);
        form.close();
        assert!(!form.is_open());
        assert_eq!(form.typed(), "");
        assert_eq!(form.error, None);
        // Opening it again starts empty too.
        form.typed.push_str("sk-left-behind");
        form.open(Provider::Anthropic);
        assert_eq!(form.typed(), "");
    }

    #[test]
    fn the_typed_key_stays_out_of_debug() {
        let mut form = KeyForm::default();
        form.open(Provider::Anthropic);
        form.typed.push_str("sk-ant-secret-0123456789");
        let state = State {
            form,
            ..State::default()
        };
        let shown = format!("{state:?}");
        assert!(!shown.contains("sk-ant"), "{shown}");
        assert!(!shown.contains("0123456789"), "{shown}");
        assert!(shown.contains("24 characters"), "{shown}");
    }

    #[test]
    fn the_typed_key_is_drawn_as_dots() {
        assert_eq!(dots("sk-é1"), "\u{2022}".repeat(5));
        assert_eq!(dots(""), "");
    }

    #[test]
    fn the_key_s_row_names_its_provider_only_when_both_have_keys() {
        let key = |provider| {
            row_in(
                Choice::Key(provider),
                RowState::Key {
                    ending: "ab12".into(),
                },
            )
        };
        let one = [key(Provider::Openai)];
        assert_eq!(row_name(&one[0], &one), "API key");
        let both = [key(Provider::Anthropic), key(Provider::Openai)];
        assert_eq!(row_name(&both[0], &both), "Anthropic API key");
        assert_eq!(row_name(&both[1], &both), "OpenAI API key");
        let none = rows_in(&RowState::SignedIn);
        assert_eq!(row_name(none.last().unwrap(), &none), "API key");
        assert_eq!(row_name(&none[0], &none), Tool::ALL[0].name());
    }

    #[test]
    fn the_body_is_as_tall_as_what_it_shows() {
        let form = KeyForm::default();
        let off = lines(false, 4, &form);
        assert_eq!(off, [Line::Switch, Line::Intro]);
        let three = body_height(&lines(true, 3, &form));
        let four = body_height(&lines(true, 4, &form));
        assert!(body_height(&off) < three);
        assert_eq!(four - three, LINE.line_height, "a row more is a line more");
        let mut open = KeyForm::default();
        open.open(Provider::Anthropic);
        let with_form = body_height(&lines(true, 3, &open));
        assert!(with_form > three);
        open.set_error("Enter a key.".into());
        assert_eq!(
            body_height(&lines(true, 3, &open)) - with_form,
            ERROR_ABOVE + LINE.line_height
        );
    }

    /// Every text a frame painted.
    fn texts(shapes: &[egui::epaint::ClippedShape]) -> Vec<String> {
        fn collect(shape: &egui::Shape, texts: &mut Vec<String>) {
            match shape {
                egui::Shape::Text(text) => texts.push(text.galley.job.text.clone()),
                egui::Shape::Vec(shapes) => {
                    for shape in shapes {
                        collect(shape, texts);
                    }
                }
                _ => {}
            }
        }
        let mut texts = Vec::new();
        for clipped in shapes {
            collect(&clipped.shape, &mut texts);
        }
        texts
    }

    /// The window the dialog is drawn in for `lines`: its card's top is at 100, so its body's
    /// top left is at 257, 140.
    fn window(lines: &[Line]) -> Rect {
        let card = 2.0 * 20.0 + 20.0 + body_height(lines);
        Rect::from_min_size(Pos2::ZERO, vec2(1000.0, card + 200.0))
    }

    const BODY: Pos2 = pos2(257.0, 140.0);

    /// Draws the dialog for a frame per event in `events` and returns what was done in it and
    /// every text the last frame painted.
    fn frames(on: bool, rows: &[Row], events: Vec<egui::Event>) -> (Option<Event>, Vec<String>) {
        let ctx = Context::default();
        exo_ui::install(&ctx).expect("the system fonts load");
        let mut form = KeyForm::default();
        let area = window(&lines(on, rows.len(), &form));
        let path_errors = BTreeMap::new();
        let mut done = None;
        let mut painted = Vec::new();
        // The dialog's first frame only measures it, so two still frames come first.
        let still = vec![egui::Event::PointerMoved(Pos2::ZERO); 2];
        for event in still.into_iter().chain(events) {
            let input = egui::RawInput {
                screen_rect: Some(area),
                events: vec![event],
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| {
                let view = View {
                    on,
                    rows,
                    tested: &Tested::Never,
                    form: &mut form,
                    path_errors: &path_errors,
                };
                if let Some(event) = dialog(ui.ctx(), area, true, view).inner.flatten() {
                    done = Some(event);
                }
            });
            painted = texts(&std::mem::take(&mut output.shapes));
            output.drop_without_applying_deltas();
        }
        (done, painted)
    }

    /// Clicks at `at` on the dialog with AI on and `rows`.
    fn click(rows: &[Row], at: Pos2) -> Option<Event> {
        let button = |pressed| egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        frames(
            true,
            rows,
            vec![egui::Event::PointerMoved(at), button(true), button(false)],
        )
        .0
    }

    /// Where row `index`'s radio is.
    fn radio(index: usize) -> Pos2 {
        let above = SWITCH_ABOVE
            + DIALOG_SWITCH_ROW_HEIGHT
            + INTRO_ABOVE
            + LINE.line_height
            + SECTION_ABOVE;
        BODY + vec2(RADIO / 2.0, above + index as f32 * LINE.line_height + 10.0)
    }

    #[test]
    fn with_ai_off_the_page_shows_only_the_switch() {
        let rows = rows_in(&RowState::SignedIn);
        let name = Tool::ALL[0].name();
        let still = vec![egui::Event::PointerMoved(Pos2::ZERO)];
        let (_, off) = frames(false, &rows, still.clone());
        assert!(off.iter().any(|text| text.contains(INTRO)), "{off:?}");
        assert!(!off.iter().any(|text| text.contains(name)), "{off:?}");
        assert!(!off.iter().any(|text| text.contains(LOOK_AGAIN)), "{off:?}");
        // On, the same rows are there to see.
        let (_, on) = frames(true, &rows, still);
        assert!(on.iter().any(|text| text.contains(name)), "{on:?}");
        assert!(on.iter().any(|text| text.contains(LOOK_AGAIN)), "{on:?}");
    }

    #[test]
    fn a_row_that_isn_t_signed_in_can_t_be_chosen() {
        let mut rows = rows_in(&RowState::SignedIn);
        rows[1].state = RowState::NotSignedIn;
        assert_eq!(click(&rows, radio(1)), None, "not signed in");
        assert_eq!(
            click(&rows, radio(0)),
            Some(Event::Choose(rows[0].choice)),
            "the signed-in row above it takes the click"
        );
        let last = rows.len() - 1;
        assert_eq!(click(&rows, radio(last)), None, "no key saved");
        // The rule itself, without a frame.
        assert_eq!(pick(&rows[1]), None);
        assert_eq!(pick(&rows[0]), Some(Event::Choose(rows[0].choice)));
        rows[0].chosen = true;
        assert_eq!(pick(&rows[0]), None, "already the default");
        for state in [RowState::NotFound, RowState::NotSignedIn, RowState::NoKey] {
            assert_eq!(pick(&row_in(rows[0].choice, state)), None);
        }
    }

    #[test]
    fn the_switch_turns_ai_on_from_anywhere_on_its_row() {
        let rows = rows_in(&RowState::SignedIn);
        let at = BODY + vec2(5.0, SWITCH_ABOVE + DIALOG_SWITCH_ROW_HEIGHT / 2.0);
        let button = |pressed| egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        let events = vec![egui::Event::PointerMoved(at), button(true), button(false)];
        assert_eq!(frames(false, &rows, events).0, Some(Event::SetOn(true)));
    }
}
