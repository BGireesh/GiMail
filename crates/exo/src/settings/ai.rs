//! The AI dialog has a switch, and while it's on a row for each AI tool `exo_ai` knows and for
//! the API key, with whether each is signed in. A radio picks the row every AI request goes to.
//! Under the rows, `Test` asks that row for one word and `Look again` checks the rows afresh.
//! `Add key` opens a small form for an API key, which is drawn as dots. Every choice applies at
//! once, and there's no Save but the key's. It's Exo's own.
//!
//! A row's links never run into what the row says: a row that says a whole sentence (how to sign
//! in, or what went wrong) has them on a line of their own under it, and on any other row the
//! path the tool was found at is what gives way.

use std::collections::BTreeMap;

use egui::text_edit::TextEditState;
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
/// The dot of the chosen row's radio, as `exo_ui::paint_radio`'s.
const CHOSEN_DOT: Color32 = Color32::from_rgb(0x6f, 0xbe, 0xea);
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
const USE_FOUND: &str = "Use the one Email finds";
const CHECKING: &str = "Checking\u{2026}";
/// What a key's row says when `Remove` failed.
pub const KEY_NOT_REMOVED: &str = "Email couldn't remove the key from the Keychain.";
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
    /// `Choose…` on a tool that isn't signed in or wasn't found: point at its program in a file
    /// chooser.
    ChoosePath(Tool),
    /// `Use the one Email finds` on a tool pointed at by hand: forget that program.
    ClearPath(Tool),
    /// `Test`.
    Test,
    /// `Look again`.
    LookAgain,
    /// `Add key`, which opens the key form on a provider with no key ([`provider_to_add`]).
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
///
/// egui keeps a field's cursor and undo history under the field's id, apart from the text. The
/// form forgets those too when it closes, opens or is dropped, so a key that was typed can't be
/// brought back with Undo, and nothing of it stays in egui's memory.
pub struct KeyForm {
    open: bool,
    provider: Provider,
    typed: String,
    error: Option<String>,
    /// The field takes the keyboard on the form's first frame.
    focus_pending: bool,
    /// The field as egui knows it, once it has been drawn: where its state is to forget.
    field: Option<(Context, Id)>,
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
            field: None,
        }
    }
}

/// A form that goes away while open leaves nothing of its field in egui.
impl Drop for KeyForm {
    fn drop(&mut self) {
        self.forget_field();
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

    /// Closes the form and forgets what was typed, here and in egui.
    pub fn close(&mut self) {
        self.open = false;
        // A new `String`, so the old one's buffer goes too.
        self.typed = String::new();
        self.error = None;
        self.focus_pending = false;
        self.forget_field();
    }

    /// Removes what egui keeps for the field: its cursor and its undo history, which holds what
    /// was typed. The form has the field's `Context` from when it drew it, so this works from
    /// wherever the form is closed, and whether or not the dialog is ever drawn again.
    fn forget_field(&mut self) {
        if let Some((ctx, id)) = self.field.take() {
            ctx.data_mut(|data| data.remove::<TextEditState>(id));
        }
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

/// What went wrong on a row, shown there in place of what the row says.
#[derive(Debug, Default)]
pub struct RowErrors {
    /// Why a path chosen by hand was refused, by tool.
    pub paths: BTreeMap<Tool, String>,
    /// Why a key wasn't removed, by provider.
    pub keys: BTreeMap<Provider, String>,
}

impl RowErrors {
    /// What went wrong on `row`, if anything did.
    fn of(&self, row: &Row) -> Option<&str> {
        let error = match (&row.state, row.choice) {
            (_, Choice::Tool(tool)) => self.paths.get(&tool),
            (RowState::Key { .. }, Choice::Key(provider)) => self.keys.get(&provider),
            (_, Choice::Key(_)) => None,
        };
        error.map(String::as_str)
    }
}

/// What the dialog keeps between frames.
#[derive(Debug, Default)]
pub struct State {
    /// The key form.
    pub form: KeyForm,
    /// What went wrong on the rows.
    pub errors: RowErrors,
}

impl State {
    /// The switch, turned on or off: what went wrong on the rows is forgotten, since they are
    /// hidden or looked at afresh, and turning off closes the key form.
    pub fn set_on(&mut self, ai: &exo_ai::Ai, on: bool) {
        ai.set_on(on);
        self.errors = RowErrors::default();
        if !on {
            self.form.close();
        }
    }

    /// `Look again`: the rows are looked at afresh, so what went wrong on them is forgotten.
    pub fn look_again(&mut self, ai: &exo_ai::Ai) {
        self.errors = RowErrors::default();
        ai.look_again();
    }

    /// `Remove` on `provider`'s key: removes it, or says on its row that it couldn't be.
    pub fn remove_key(&mut self, ai: &exo_ai::Ai, provider: Provider) {
        match ai.remove_key(provider) {
            Ok(()) => {
                self.errors.keys.remove(&provider);
            }
            Err(error) => {
                log::warn!("the AI key wasn't removed: {error}");
                self.errors
                    .keys
                    .insert(provider, KEY_NOT_REMOVED.to_owned());
            }
        }
    }
}

/// What the dialog draws, as the handle has it this frame.
pub struct View<'a> {
    /// Whether the switch is on.
    pub on: bool,
    /// The rows, as [`exo_ai::Ai::rows`] gives them.
    pub rows: &'a [Row],
    /// Whether the rows are being checked ([`exo_ai::Ai::is_looking`]).
    pub looking: bool,
    /// How the last test went.
    pub tested: &'a Tested,
    /// The key form.
    pub form: &'a mut KeyForm,
    /// What went wrong on the rows.
    pub errors: &'a RowErrors,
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
    /// Row `0`'s links, when they are on a line of their own ([`links_below`]).
    Links(usize),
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
            Line::Row(_) | Line::Links(_) => 0.0,
            Line::LookAgain => LOOK_ABOVE,
        }
    }

    /// The line's own height.
    fn height(self) -> f32 {
        match self {
            Line::Switch => DIALOG_SWITCH_ROW_HEIGHT,
            Line::Intro | Line::Row(_) | Line::Links(_) | Line::LookAgain => LINE.line_height,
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
pub(super) fn lines(on: bool, rows: &[Row], errors: &RowErrors, form: &KeyForm) -> Vec<Line> {
    let mut lines = vec![Line::Switch, Line::Intro];
    if !on {
        return lines;
    }
    for (index, row) in rows.iter().enumerate() {
        lines.push(Line::Row(index));
        if links_below(row, rows, errors.of(row).is_some()) {
            lines.push(Line::Links(index));
        }
    }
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
        (RowState::Unchecked, _) => CHECKING.to_owned(),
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

/// How a row's radio and name are drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Mark {
    /// The dot of the row every request goes to. A default that can't be picked, such as a tool
    /// that has signed out since, has it too: requests still go there.
    dot: bool,
    /// In the footer's ink with half a ring, as a row that can't be picked.
    dimmed: bool,
}

fn mark(row: &Row) -> Mark {
    Mark {
        dot: row.chosen,
        dimmed: !row.state.can_be_picked(),
    }
}

/// The links on `row`, in order, and what each does.
///
/// A tool that isn't signed in, wasn't found or couldn't be checked can be pointed at by hand,
/// and one that was can be pointed back at what Email finds. A key can be replaced or removed,
/// and while only one provider has a key, the other's can be added.
fn row_links(row: &Row, rows: &[Row]) -> Vec<(&'static str, Event)> {
    let mut links = Vec::new();
    match (&row.state, row.choice) {
        (state, Choice::Tool(tool)) => {
            let choose = matches!(
                state,
                RowState::NotFound | RowState::NotSignedIn | RowState::CouldNotCheck
            );
            if choose {
                links.push((CHOOSE, Event::ChoosePath(tool)));
            }
            if row.by_hand {
                links.push((USE_FOUND, Event::ClearPath(tool)));
            }
        }
        (RowState::NoKey, Choice::Key(_)) => links.push((ADD_KEY, Event::AddKey)),
        (RowState::Key { .. }, Choice::Key(provider)) => {
            links.push((REPLACE, Event::ReplaceKey(provider)));
            links.push((REMOVE, Event::RemoveKey(provider)));
            if saved_keys(rows).count() == 1 {
                links.push((ADD_KEY, Event::AddKey));
            }
        }
        (_, Choice::Key(_)) => {}
    }
    links
}

/// The providers with a key saved.
fn saved_keys(rows: &[Row]) -> impl Iterator<Item = Provider> {
    rows.iter()
        .filter_map(|row| match (&row.state, row.choice) {
            (RowState::Key { .. }, Choice::Key(provider)) => Some(provider),
            _ => None,
        })
}

/// The provider `Add key` opens the form on: the first with no key saved.
pub fn provider_to_add(rows: &[Row]) -> Provider {
    Provider::ALL
        .into_iter()
        .find(|provider| saved_keys(rows).all(|saved| saved != *provider))
        .unwrap_or(Provider::Anthropic)
}

/// Whether `row`'s links are on a line of their own under it. That is so when the row says a
/// whole sentence, how to sign in or what was `refused`, which the links would cut short.
fn links_below(row: &Row, rows: &[Row], refused: bool) -> bool {
    let signs_in = matches!(
        (&row.state, row.choice),
        (RowState::NotSignedIn, Choice::Tool(_))
    );
    (refused || signs_in) && !row_links(row, rows).is_empty()
}

/// Where a row's line puts what follows the name.
#[derive(Debug, Clone, PartialEq)]
struct Spread {
    /// The most room what the row says gets. More than that is cut.
    state_room: f32,
    /// Each link's left edge.
    links: Vec<f32>,
    /// The path's left edge and the room it has, when it has any.
    path: Option<(f32, f32)>,
}

/// Lays out a row between `left` and `right`: what the row says, `state` wide, then links of
/// the widths in `links`, then the path. The links are kept whole. What the row says is cut to
/// leave them room, and the path gets what is left, or isn't there.
fn spread(left: f32, right: f32, state: f32, links: &[f32]) -> Spread {
    let kept: f32 = links.iter().map(|link| LINK_GAP + link).sum();
    let state_room = (right - left - kept).max(0.0);
    let mut x = left + state.min(state_room) + LINK_GAP;
    let links = links
        .iter()
        .map(|link| {
            let at = x;
            x += link + LINK_GAP;
            at
        })
        .collect();
    let room = right - x;
    Spread {
        state_room,
        links,
        path: (room > 0.0).then_some((x, room)),
    }
}

/// Draws the dialog over `area` and returns what was done in it.
pub fn dialog(
    ctx: &Context,
    area: Rect,
    open: bool,
    view: View<'_>,
) -> DialogResponse<Option<Event>> {
    let lines = lines(view.on, view.rows, view.errors, view.form);
    Dialog::new("ai", TITLE, body_height(&lines))
        .show(ctx, area, open, |ui, body| show(ui, body, &lines, view))
}

fn show(ui: &mut Ui, body: Rect, lines: &[Line], view: View<'_>) -> Option<Event> {
    let View {
        on,
        rows,
        looking,
        tested,
        form,
        errors,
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
            Line::Row(index) => tool_row(ui, at, body.width(), index, rows, errors),
            Line::Links(index) => links_line(ui, at, index, rows),
            Line::Form { .. } => key_form(ui, at, body.width(), form),
            Line::Test => test_line(ui, at, body.width(), tested),
            Line::LookAgain => look_again(ui, at, looking),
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

/// One row: its radio and name, what it says, then its links and the path the tool was found
/// at.
fn tool_row(
    ui: &Ui,
    at: Pos2,
    width: f32,
    index: usize,
    rows: &[Row],
    errors: &RowErrors,
) -> Option<Event> {
    let row = rows.get(index)?;
    let painter = ui.painter().clone();
    let mark = mark(row);
    let mut event = None;

    // A row that can't be picked is in the footer's ink and takes no click.
    let name = row_name(row, rows);
    let name_left = at.x + RADIO + RADIO_GAP;
    let radio = pos2(at.x, at.y + RADIO_TOP);
    if mark.dimmed {
        let center = radio + vec2(RADIO / 2.0, RADIO / 2.0);
        painter.circle_stroke(center, 5.5, egui::Stroke::new(1.0, RING_OFF));
        if mark.dot {
            painter.circle_filled(center, 3.0, CHOSEN_DOT);
        }
    } else {
        paint_radio(&painter, radio, mark.dot);
    }
    let ink = if mark.dimmed { FOOTER_INK } else { LABEL_INK };
    let name_width = LINE.paint_line(&painter, pos2(name_left, at.y), &name, ink, None);
    if !mark.dimmed {
        let hit = Rect::from_min_size(at, vec2(RADIO + RADIO_GAP + name_width, LINE.line_height));
        let response = ui
            .interact(hit, ui.id().with(("ai-row", index)), Sense::click())
            .on_hover_cursor(CursorIcon::PointingHand);
        if response.clicked() {
            event = pick(row);
        }
    }

    // What the row says, or what went wrong on it.
    let refused = errors.of(row);
    let (state, state_ink) = match refused {
        Some(error) => (error.to_owned(), ERROR_INK),
        None => (state_text(row), FOOTER_INK),
    };
    // The links are here unless they have the line under this one.
    let links = if links_below(row, rows, refused.is_some()) {
        Vec::new()
    } else {
        row_links(row, rows)
    };
    let widths: Vec<f32> = links
        .iter()
        .map(|(text, _)| LINE.width(ui.ctx(), text))
        .collect();
    let left = at.x + STATE_LEFT;
    let right = at.x + width;
    let spread = spread(left, right, LINE.width(ui.ctx(), &state), &widths);
    LINE.paint_line(
        &painter,
        pos2(left, at.y),
        &state,
        state_ink,
        Some(spread.state_room),
    );
    for ((text, done), x) in links.into_iter().zip(&spread.links) {
        if link(ui, link_id(ui, index, text), pos2(*x, at.y), text).0 {
            event = Some(done);
        }
    }

    // Where the tool was found, its start elided to fit. A row that says what to run, or what
    // went wrong, has no room for it.
    if let (Some(path), Some((x, room))) = (&row.path, spread.path)
        && row.state != RowState::NotSignedIn
        && refused.is_none()
    {
        let path = shown_path(&path.display().to_string());
        let path = elide_start(&path, |text| LINE.width(ui.ctx(), text) <= room);
        LINE.paint_line(&painter, pos2(x, at.y), &path, FOOTER_INK, None);
    }
    event
}

/// A row's links on the line under it, from where the row's state starts.
fn links_line(ui: &Ui, at: Pos2, index: usize, rows: &[Row]) -> Option<Event> {
    let row = rows.get(index)?;
    let mut event = None;
    let mut x = at.x + STATE_LEFT;
    for (text, done) in row_links(row, rows) {
        let (clicked, width) = link(ui, link_id(ui, index, text), pos2(x, at.y), text);
        if clicked {
            event = Some(done);
        }
        x += width + LINK_GAP;
    }
    event
}

/// The id of row `index`'s link reading `text`.
fn link_id(ui: &Ui, index: usize, text: &str) -> Id {
    ui.id().with(("ai-link", index, text))
}

/// `Look again`, and beside it that the rows are being checked while they are.
fn look_again(ui: &Ui, at: Pos2, looking: bool) -> Option<Event> {
    let (clicked, width) = link(ui, ui.id().with("ai-look-again"), at, LOOK_AGAIN);
    if looking {
        let left = at.x + width + LINK_GAP;
        LINE.paint_line(ui.painter(), pos2(left, at.y), CHECKING, FOOTER_INK, None);
    }
    clicked.then_some(Event::LookAgain)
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
    // The field keeps no undo history, so Undo never brings back a key that was typed. What
    // egui keeps for it besides is forgotten when the form closes.
    if let Some(mut kept) = egui::TextEdit::load_state(&ctx, id) {
        kept.clear_undoer();
        egui::TextEdit::store_state(&ctx, id, kept);
    }
    form.field = Some((ctx.clone(), id));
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
    use std::sync::Arc;

    use exo_ai::AiError;

    use super::*;

    fn row_in(choice: Choice, state: RowState) -> Row {
        Row {
            choice,
            state,
            path: None,
            by_hand: false,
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

    /// The row of `provider`'s saved key.
    fn key_row(provider: Provider) -> Row {
        row_in(
            Choice::Key(provider),
            RowState::Key {
                ending: "ab12".into(),
            },
        )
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
        let one = [key_row(Provider::Openai)];
        assert_eq!(row_name(&one[0], &one), "API key");
        let both = [key_row(Provider::Anthropic), key_row(Provider::Openai)];
        assert_eq!(row_name(&both[0], &both), "Anthropic API key");
        assert_eq!(row_name(&both[1], &both), "OpenAI API key");
        let none = rows_in(&RowState::SignedIn);
        assert_eq!(row_name(none.last().unwrap(), &none), "API key");
        assert_eq!(row_name(&none[0], &none), Tool::ALL[0].name());
    }

    #[test]
    fn the_body_is_as_tall_as_what_it_shows() {
        let form = KeyForm::default();
        let errors = RowErrors::default();
        let rows = [
            row_in(Choice::Tool(Tool::Claude), RowState::SignedIn),
            row_in(Choice::Tool(Tool::Codex), RowState::SignedIn),
            key_row(Provider::Anthropic),
            key_row(Provider::Openai),
        ];
        let off = lines(false, &rows, &errors, &form);
        assert_eq!(off, [Line::Switch, Line::Intro]);
        let three = body_height(&lines(true, &rows[..3], &errors, &form));
        let four = body_height(&lines(true, &rows, &errors, &form));
        assert!(body_height(&off) < three);
        assert_eq!(four - three, LINE.line_height, "a row more is a line more");
        let mut open = KeyForm::default();
        open.open(Provider::Anthropic);
        let with_form = body_height(&lines(true, &rows[..3], &errors, &open));
        assert!(with_form > three);
        open.set_error("Enter a key.".into());
        assert_eq!(
            body_height(&lines(true, &rows[..3], &errors, &open)) - with_form,
            ERROR_ABOVE + LINE.line_height
        );
    }

    #[test]
    fn a_row_that_says_a_sentence_has_its_links_on_the_line_under_it() {
        let form = KeyForm::default();
        let mut errors = RowErrors::default();
        let mut rows = rows_in(&RowState::SignedIn);
        let plain = lines(true, &rows, &errors, &form);
        assert_eq!(
            plain,
            [
                Line::Switch,
                Line::Intro,
                Line::Row(0),
                Line::Row(1),
                Line::Row(2),
                Line::Test,
                Line::LookAgain
            ]
        );

        // How to sign in is a sentence, and `Choose…` goes under it.
        rows[1].state = RowState::NotSignedIn;
        let signed_out = lines(true, &rows, &errors, &form);
        assert_eq!(signed_out[3..5], [Line::Row(1), Line::Links(1)]);
        assert_eq!(
            body_height(&signed_out) - body_height(&plain),
            LINE.line_height
        );

        // So is what went wrong, when the row has links at all.
        rows[1].state = RowState::NotFound;
        assert_eq!(lines(true, &rows, &errors, &form), plain);
        errors
            .paths
            .insert(Tool::Codex, "That isn't a program Email can run.".into());
        assert_eq!(
            lines(true, &rows, &errors, &form)[3..5],
            [Line::Row(1), Line::Links(1)]
        );
        errors
            .paths
            .insert(Tool::Claude, "That isn't a program Email can run.".into());
        assert!(
            !lines(true, &rows, &errors, &form).contains(&Line::Links(0)),
            "a signed-in row found by the search has no link to move"
        );
    }

    #[test]
    fn a_row_s_links_follow_from_what_it_says() {
        let named = |row: &Row, rows: &[Row]| -> Vec<&'static str> {
            row_links(row, rows)
                .into_iter()
                .map(|(text, _)| text)
                .collect()
        };
        let claude = Choice::Tool(Tool::Claude);
        // Every tool row that isn't signed in can be pointed at by hand.
        for state in [
            RowState::NotFound,
            RowState::NotSignedIn,
            RowState::CouldNotCheck,
        ] {
            let mut row = row_in(claude, state.clone());
            assert_eq!(
                row_links(&row, &[]),
                [(CHOOSE, Event::ChoosePath(Tool::Claude))],
                "{state:?}"
            );
            // And one that already was can be changed, or go back to what Email finds.
            row.by_hand = true;
            assert_eq!(
                row_links(&row, &[]),
                [
                    (CHOOSE, Event::ChoosePath(Tool::Claude)),
                    (USE_FOUND, Event::ClearPath(Tool::Claude))
                ],
                "{state:?}"
            );
        }
        let mut signed_in = row_in(claude, RowState::SignedIn);
        assert!(row_links(&signed_in, &[]).is_empty());
        signed_in.by_hand = true;
        assert_eq!(
            row_links(&signed_in, &[]),
            [(USE_FOUND, Event::ClearPath(Tool::Claude))]
        );
        assert!(row_links(&row_in(claude, RowState::Unchecked), &[]).is_empty());

        // The keys.
        let none = rows_in(&RowState::SignedIn);
        assert_eq!(named(&none[2], &none), [ADD_KEY]);
        let one = [key_row(Provider::Openai)];
        assert_eq!(
            row_links(&one[0], &one),
            [
                (REPLACE, Event::ReplaceKey(Provider::Openai)),
                (REMOVE, Event::RemoveKey(Provider::Openai)),
                (ADD_KEY, Event::AddKey)
            ]
        );
        let both = [key_row(Provider::Anthropic), key_row(Provider::Openai)];
        assert_eq!(named(&both[0], &both), [REPLACE, REMOVE]);
        assert_eq!(named(&both[1], &both), [REPLACE, REMOVE]);
    }

    #[test]
    fn add_key_opens_on_the_provider_with_no_key() {
        let none = rows_in(&RowState::SignedIn);
        assert_eq!(provider_to_add(&none), Provider::Anthropic);
        assert_eq!(
            provider_to_add(&[key_row(Provider::Anthropic)]),
            Provider::Openai
        );
        assert_eq!(
            provider_to_add(&[key_row(Provider::Openai)]),
            Provider::Anthropic
        );
        // With both saved there is no `Add key` to ask.
        let both = [key_row(Provider::Anthropic), key_row(Provider::Openai)];
        assert_eq!(provider_to_add(&both), Provider::Anthropic);
    }

    #[test]
    fn links_are_kept_whole_and_the_path_gives_way() {
        // Room for everything: each part a gap after the one before.
        let roomy = spread(170.0, 486.0, 52.0, &[130.0]);
        assert_eq!(
            roomy,
            Spread {
                state_room: 316.0 - 138.0,
                links: vec![230.0],
                path: Some((368.0, 118.0)),
            }
        );
        // No links: the path follows what the row says.
        assert_eq!(
            spread(170.0, 486.0, 52.0, &[]).path,
            Some((230.0, 486.0 - 230.0))
        );

        // Whatever the widths, nothing runs into anything else or past the right edge.
        for state in [0.0, 52.0, 110.0, 300.0, 900.0] {
            for links in [&[][..], &[50.0], &[50.0, 130.0], &[48.0, 48.0, 46.0]] {
                let placed = spread(170.0, 486.0, state, links);
                let mut edge = 170.0 + state.min(placed.state_room);
                assert!(placed.state_room >= 0.0);
                for (left, width) in placed.links.iter().zip(links) {
                    assert!(*left >= edge + LINK_GAP, "{state} {links:?}");
                    edge = left + width;
                    assert!(edge <= 486.0, "{state} {links:?}");
                }
                if let Some((left, room)) = placed.path {
                    assert!(left >= edge + LINK_GAP, "{state} {links:?}");
                    assert!(room > 0.0 && left + room <= 486.0, "{state} {links:?}");
                }
            }
        }
        // What the row says is what is cut for the links, and then the path isn't there.
        let tight = spread(170.0, 486.0, 300.0, &[50.0, 130.0]);
        assert_eq!(tight.state_room, 316.0 - 58.0 - 138.0);
        assert_eq!(tight.path, None);
    }

    #[test]
    fn a_default_that_can_t_be_picked_is_still_marked_as_the_default() {
        let claude = Choice::Tool(Tool::Claude);
        let mut signed_out = row_in(claude, RowState::NotSignedIn);
        assert_eq!(
            mark(&signed_out),
            Mark {
                dot: false,
                dimmed: true
            }
        );
        signed_out.chosen = true;
        assert_eq!(
            mark(&signed_out),
            Mark {
                dot: true,
                dimmed: true
            },
            "requests still go to it"
        );
        assert_eq!(pick(&signed_out), None, "and it still can't be picked");
        let mut signed_in = row_in(claude, RowState::SignedIn);
        signed_in.chosen = true;
        assert_eq!(
            mark(&signed_in),
            Mark {
                dot: true,
                dimmed: false
            }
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

    /// The centre of every chosen row's dot a frame painted.
    fn chosen_dots(shapes: &[egui::epaint::ClippedShape]) -> Vec<Pos2> {
        fn collect(shape: &egui::Shape, dots: &mut Vec<Pos2>) {
            match shape {
                egui::Shape::Circle(circle) if circle.fill == CHOSEN_DOT => {
                    dots.push(circle.center);
                }
                egui::Shape::Vec(shapes) => {
                    for shape in shapes {
                        collect(shape, dots);
                    }
                }
                _ => {}
            }
        }
        let mut dots = Vec::new();
        for clipped in shapes {
            collect(&clipped.shape, &mut dots);
        }
        dots
    }

    /// The window the dialog is drawn in for `lines`: its card's top is at 100, so its body's
    /// top left is at 257, 140.
    fn window(lines: &[Line]) -> Rect {
        let card = 2.0 * 20.0 + 20.0 + body_height(lines);
        Rect::from_min_size(Pos2::ZERO, vec2(1000.0, card + 200.0))
    }

    const BODY: Pos2 = pos2(257.0, 140.0);
    /// The body is in the middle of the window.
    const BODY_WIDTH: f32 = 1000.0 - 2.0 * BODY.x;

    /// The dialog and what it shows, drawn a frame at a time.
    struct Page {
        ctx: Context,
        on: bool,
        rows: Vec<Row>,
        tested: Tested,
        form: KeyForm,
        errors: RowErrors,
        area: Rect,
    }

    impl Page {
        /// The dialog with AI `on` and `rows`, before its first frame.
        fn new(on: bool, rows: &[Row]) -> Page {
            let ctx = Context::default();
            exo_ui::install(&ctx).expect("the system fonts load");
            let mut page = Page {
                ctx,
                on,
                rows: rows.to_vec(),
                tested: Tested::Never,
                form: KeyForm::default(),
                errors: RowErrors::default(),
                area: Rect::ZERO,
            };
            page.fit();
            page
        }

        /// The dialog with AI on and `rows`, drawn and still.
        fn shown(rows: &[Row]) -> Page {
            let mut page = Page::new(true, rows);
            page.settle();
            page
        }

        fn lines(&self) -> Vec<Line> {
            lines(self.on, &self.rows, &self.errors, &self.form)
        }

        /// Sizes the window for what the dialog shows now, which keeps the body where
        /// [`BODY`] says.
        fn fit(&mut self) {
            self.area = window(&self.lines());
        }

        /// Draws a frame with `events`, at `time` when the test says what time it is. Returns
        /// what was done in the dialog and what the frame painted.
        fn frame_at(
            &mut self,
            events: Vec<egui::Event>,
            time: Option<f64>,
        ) -> (Option<Event>, Vec<egui::epaint::ClippedShape>) {
            let input = egui::RawInput {
                screen_rect: Some(self.area),
                events,
                time,
                ..Default::default()
            };
            let (ctx, area) = (self.ctx.clone(), self.area);
            let mut done = None;
            let mut output = ctx.run_ui(input, |ui| {
                let view = View {
                    on: self.on,
                    rows: &self.rows,
                    looking: false,
                    tested: &self.tested,
                    form: &mut self.form,
                    errors: &self.errors,
                };
                if let Some(event) = dialog(ui.ctx(), area, true, view).inner.flatten() {
                    done = Some(event);
                }
            });
            let shapes = std::mem::take(&mut output.shapes);
            output.drop_without_applying_deltas();
            (done, shapes)
        }

        fn frame(
            &mut self,
            events: Vec<egui::Event>,
        ) -> (Option<Event>, Vec<egui::epaint::ClippedShape>) {
            self.frame_at(events, None)
        }

        /// The dialog's first frame only measures it, and a field takes the keyboard the frame
        /// after it asks, so a few still frames come before anything is done.
        fn settle(&mut self) {
            for _ in 0..3 {
                self.frame(vec![egui::Event::PointerMoved(Pos2::ZERO)]);
            }
        }

        /// Clicks at `at` and returns what that did.
        fn click(&mut self, at: Pos2) -> Option<Event> {
            let button = |pressed| egui::Event::PointerButton {
                pos: at,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            };
            let mut done = None;
            for event in [egui::Event::PointerMoved(at), button(true), button(false)] {
                done = self.frame(vec![event]).0.or(done);
            }
            done
        }

        /// Every text the dialog paints, still.
        fn painted(&mut self) -> Vec<String> {
            texts(&self.frame(vec![egui::Event::PointerMoved(Pos2::ZERO)]).1)
        }

        /// The top of `line`.
        fn top(&self, line: Line) -> f32 {
            let mut y = BODY.y;
            for each in self.lines() {
                y += each.above();
                if each == line {
                    return y;
                }
                y += each.height();
            }
            panic!("the dialog has no {line:?}");
        }

        /// The middle of row `index`'s radio.
        fn radio(&self, index: usize) -> Pos2 {
            let top = self.top(Line::Row(index));
            pos2(BODY.x + RADIO / 2.0, top + RADIO_TOP + RADIO / 2.0)
        }

        /// The middle of row `index`'s link reading `text`. Call once the dialog has been
        /// drawn, when the fonts are there to measure with.
        fn link(&self, index: usize, text: &str) -> Pos2 {
            let row = &self.rows[index];
            let links = row_links(row, &self.rows);
            let nth = links
                .iter()
                .position(|(link, _)| *link == text)
                .unwrap_or_else(|| panic!("row {index} has no {text}"));
            let widths: Vec<f32> = links
                .iter()
                .map(|(link, _)| LINE.width(&self.ctx, link))
                .collect();
            let refused = self.errors.of(row);
            let left = BODY.x + STATE_LEFT;
            if links_below(row, &self.rows, refused.is_some()) {
                let before: f32 = widths[..nth].iter().map(|width| width + LINK_GAP).sum();
                let top = self.top(Line::Links(index));
                return pos2(left + before + widths[nth] / 2.0, top + 10.0);
            }
            let state = refused.map_or_else(|| state_text(row), str::to_owned);
            let state = LINE.width(&self.ctx, &state);
            let placed = spread(left, BODY.x + BODY_WIDTH, state, &widths);
            let top = self.top(Line::Row(index));
            pos2(placed.links[nth] + widths[nth] / 2.0, top + 10.0)
        }

        /// The middle of the key form's `Cancel`.
        fn cancel(&self) -> Pos2 {
            let error = self.form.error.is_some();
            let save = DialogAction::new("Save", ActionKind::Primary).width(&self.ctx);
            let cancel = DialogAction::new("Cancel", ActionKind::Plain).width(&self.ctx);
            let error_height = if error {
                ERROR_ABOVE + LINE.line_height
            } else {
                0.0
            };
            let top = self.top(Line::Form { error })
                + LINE.line_height
                + FIELD_ABOVE
                + LINE.line_height
                + 1.0
                + error_height
                + ACTIONS_ABOVE;
            pos2(
                BODY.x + BODY_WIDTH - save - ACTIONS_GAP - cancel / 2.0,
                top + DIALOG_ACTION_HEIGHT / 2.0,
            )
        }

        /// The key field's id, as the form draws it.
        fn field(&self) -> Id {
            exo_ui::id(&self.ctx, "ai-key-input")
        }
    }

    /// Draws the dialog for a frame per event in `events` and returns what was done in it and
    /// every text the last frame painted.
    fn frames(on: bool, rows: &[Row], events: Vec<egui::Event>) -> (Option<Event>, Vec<String>) {
        let mut page = Page::new(on, rows);
        page.settle();
        let mut done = None;
        let mut painted = Vec::new();
        for event in events {
            let (event, shapes) = page.frame(vec![event]);
            done = event.or(done);
            painted = texts(&shapes);
        }
        (done, painted)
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
        let mut page = Page::shown(&rows);
        assert_eq!(page.click(page.radio(1)), None, "not signed in");
        assert_eq!(
            page.click(page.radio(0)),
            Some(Event::Choose(rows[0].choice)),
            "the signed-in row above it takes the click"
        );
        let last = rows.len() - 1;
        assert_eq!(page.click(page.radio(last)), None, "no key saved");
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

    #[test]
    fn a_default_that_signed_out_is_drawn_chosen_and_dimmed() {
        let mut rows = rows_in(&RowState::SignedIn);
        rows[1].state = RowState::NotSignedIn;
        rows[1].chosen = true;
        let mut page = Page::shown(&rows);
        let (_, shapes) = page.frame(vec![egui::Event::PointerMoved(Pos2::ZERO)]);
        let dots = chosen_dots(&shapes);
        let radio = page.radio(1);
        assert_eq!(dots.len(), 1, "{dots:?}");
        assert!((dots[0] - radio).length() < 0.5, "{dots:?} {radio:?}");
        // It is still not one to click.
        assert_eq!(page.click(radio), None);

        // No row is drawn chosen when none is.
        rows[1].chosen = false;
        let mut page = Page::shown(&rows);
        let (_, shapes) = page.frame(vec![egui::Event::PointerMoved(Pos2::ZERO)]);
        assert!(chosen_dots(&shapes).is_empty());
    }

    #[test]
    fn the_links_and_buttons_do_what_they_say() {
        // A tool that wasn't found, one that isn't signed in, and no key.
        let mut rows = rows_in(&RowState::NotFound);
        rows[1].state = RowState::NotSignedIn;
        let mut page = Page::shown(&rows);
        assert_eq!(
            page.click(page.link(0, CHOOSE)),
            Some(Event::ChoosePath(Tool::Claude))
        );
        assert_eq!(
            page.click(page.link(1, CHOOSE)),
            Some(Event::ChoosePath(Tool::Codex)),
            "on the line under how to sign in"
        );
        assert_eq!(page.click(page.link(2, ADD_KEY)), Some(Event::AddKey));
        let look_again = pos2(BODY.x + 5.0, page.top(Line::LookAgain) + 10.0);
        assert_eq!(page.click(look_again), Some(Event::LookAgain));
        let test = pos2(
            BODY.x + 5.0,
            page.top(Line::Test) + DIALOG_ACTION_HEIGHT / 2.0,
        );
        assert_eq!(page.click(test), Some(Event::Test));
        // While a test runs, `Test` does nothing.
        page.tested = Tested::Running;
        assert_eq!(page.click(test), None);

        // Tools pointed at by hand, whatever they say.
        for state in [
            RowState::SignedIn,
            RowState::NotSignedIn,
            RowState::CouldNotCheck,
            RowState::NotFound,
        ] {
            let mut rows = rows_in(&state);
            rows[0].by_hand = true;
            rows[0].path = Some("/Users/maya/My Tools/a long folder name/claude nightly".into());
            let mut page = Page::shown(&rows);
            assert_eq!(
                page.click(page.link(0, USE_FOUND)),
                Some(Event::ClearPath(Tool::Claude)),
                "{state:?}"
            );
            if state != RowState::SignedIn {
                assert_eq!(
                    page.click(page.link(0, CHOOSE)),
                    Some(Event::ChoosePath(Tool::Claude)),
                    "{state:?}"
                );
            }
        }

        // One key saved: it can be replaced or removed, and the other provider's added.
        let mut rows = rows_in(&RowState::SignedIn);
        rows[2] = key_row(Provider::Openai);
        let mut page = Page::shown(&rows);
        assert_eq!(
            page.click(page.link(2, REPLACE)),
            Some(Event::ReplaceKey(Provider::Openai))
        );
        assert_eq!(
            page.click(page.link(2, REMOVE)),
            Some(Event::RemoveKey(Provider::Openai))
        );
        assert_eq!(page.click(page.link(2, ADD_KEY)), Some(Event::AddKey));

        // Both saved: each row's own.
        rows[2] = key_row(Provider::Anthropic);
        rows.push(key_row(Provider::Openai));
        let mut page = Page::shown(&rows);
        assert_eq!(
            page.click(page.link(3, REMOVE)),
            Some(Event::RemoveKey(Provider::Openai))
        );
        assert_eq!(
            page.click(page.link(2, REPLACE)),
            Some(Event::ReplaceKey(Provider::Anthropic))
        );
        assert!(!page.painted().iter().any(|text| text == ADD_KEY));
    }

    #[test]
    fn a_signed_in_tool_chosen_by_hand_shows_its_path_and_the_way_back() {
        let mut rows = rows_in(&RowState::SignedIn);
        rows[0].by_hand = true;
        rows[0].path = Some("/opt/tools/claude".into());
        let mut page = Page::shown(&rows);
        let painted = page.painted();
        assert!(painted.iter().any(|text| text == USE_FOUND), "{painted:?}");
        assert!(
            painted.iter().any(|text| text.ends_with("tools/claude")),
            "{painted:?}"
        );
        // A row found by the search has no such link.
        rows[0].by_hand = false;
        let painted = Page::shown(&rows).painted();
        assert!(!painted.iter().any(|text| text == USE_FOUND), "{painted:?}");
    }

    /// A Keychain that has a key and won't let it go.
    struct Locked;

    impl exo_ai::KeyStore for Locked {
        fn get(&self, _: Provider) -> Result<Option<String>, exo_ai::KeyError> {
            Ok(Some("sk-test-0123456789ab12".to_owned()))
        }

        fn set(&self, _: Provider, _: &str) -> Result<(), exo_ai::KeyError> {
            Ok(())
        }

        fn delete(&self, _: Provider) -> Result<(), exo_ai::KeyError> {
            Err(exo_ai::KeyError::Store("the keychain is locked".into()))
        }
    }

    #[test]
    fn a_key_that_can_t_be_removed_says_so_on_its_row() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        // Nothing is written there: AI stays off, and a key isn't kept in a file.
        let nowhere = std::env::temp_dir().join(format!(
            "exo-ai-page-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let ai = exo_ai::Ai::load(exo_ai::Config {
            state: nowhere.join("state"),
            home: nowhere.clone(),
            user: "maya".to_owned(),
            folders: Vec::new(),
            keys: Arc::new(Locked),
            endpoints: exo_ai::Endpoints::mock("http://127.0.0.1:1"),
            runtime: runtime.handle().clone(),
            status_limit: std::time::Duration::from_secs(1),
            ask_limit: std::time::Duration::from_secs(1),
            changed: Arc::new(|| {}),
        });
        ai.save_key(Provider::Openai, "sk-test-0123456789ab12")
            .unwrap();
        let key = Choice::Key(Provider::Openai);
        let shown = |ai: &exo_ai::Ai| ai.rows().into_iter().find(|row| row.choice == key);
        assert!(shown(&ai).is_some());

        let mut state = State::default();
        state.remove_key(&ai, Provider::Openai);
        assert_eq!(
            state.errors.keys.get(&Provider::Openai).map(String::as_str),
            Some(KEY_NOT_REMOVED)
        );
        assert!(shown(&ai).is_some(), "the key is still there, and shown");

        // The row says so in place of the key's ending, with its links under it.
        let rows = ai.rows();
        let index = rows.iter().position(|row| row.choice == key).unwrap();
        let mut page = Page::new(true, &rows);
        page.errors
            .keys
            .insert(Provider::Openai, KEY_NOT_REMOVED.to_owned());
        page.fit();
        page.settle();
        let painted = page.painted();
        assert!(
            painted.iter().any(|text| text == KEY_NOT_REMOVED),
            "{painted:?}"
        );
        assert!(
            !painted.iter().any(|text| text.starts_with("Key ending")),
            "{painted:?}"
        );
        assert!(page.lines().contains(&Line::Links(index)));
        assert_eq!(
            page.click(page.link(index, REMOVE)),
            Some(Event::RemoveKey(Provider::Openai)),
            "it can be tried again"
        );
    }

    #[test]
    fn the_switch_and_look_again_clear_what_went_wrong_on_the_rows() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        // No folder can be made there, so the switch is kept in memory and nothing is written.
        let nowhere = std::path::PathBuf::from("/dev/null");
        let ai = exo_ai::Ai::load(exo_ai::Config {
            state: nowhere.join("state"),
            home: nowhere.clone(),
            user: "maya".to_owned(),
            folders: Vec::new(),
            keys: Arc::new(Locked),
            endpoints: exo_ai::Endpoints::mock("http://127.0.0.1:1"),
            runtime: runtime.handle().clone(),
            status_limit: std::time::Duration::from_secs(1),
            ask_limit: std::time::Duration::from_secs(1),
            changed: Arc::new(|| {}),
        });
        // Both sentences a row can say, and the key form open.
        let failed = || {
            let mut state = State::default();
            state.errors.paths.insert(
                Tool::Claude,
                "That isn't a program Email can run.".to_owned(),
            );
            state
                .errors
                .keys
                .insert(Provider::Openai, KEY_NOT_REMOVED.to_owned());
            state.form.open(Provider::Openai);
            state
        };
        let clear = |state: &State| state.errors.paths.is_empty() && state.errors.keys.is_empty();
        assert!(!clear(&failed()));

        let mut state = failed();
        state.set_on(&ai, true);
        assert!(ai.is_on());
        assert!(clear(&state), "{:?}", state.errors);
        assert!(state.form.is_open(), "turning on leaves the form alone");

        let mut state = failed();
        state.look_again(&ai);
        assert!(clear(&state), "{:?}", state.errors);
        assert!(state.form.is_open(), "looking again leaves the form alone");

        let mut state = failed();
        state.set_on(&ai, false);
        assert!(!ai.is_on());
        assert!(clear(&state), "{:?}", state.errors);
        assert!(!state.form.is_open());
    }

    /// The key form open on a page with AI on, drawn, with the keyboard in its field.
    fn form_page() -> Page {
        let mut page = Page::new(true, &rows_in(&RowState::SignedIn));
        page.form.open(Provider::Anthropic);
        page.fit();
        page.settle();
        page
    }

    #[test]
    fn a_typed_key_is_painted_as_dots_and_never_as_itself() {
        let typed = "zq7-XKJ9";
        let mut page = form_page();
        let mut painted = Vec::new();
        // A character a frame, as typing is, and every frame is looked at.
        for c in typed.chars() {
            let (_, shapes) = page.frame(vec![egui::Event::Text(c.to_string())]);
            painted.extend(texts(&shapes));
        }
        painted.extend(page.painted());
        assert_eq!(page.form.typed(), typed, "the field has the keyboard");

        assert!(
            painted.iter().any(|text| *text == dots(typed)),
            "{painted:?}"
        );
        for text in &painted {
            for at in 0..typed.len() - 1 {
                let pair = &typed[at..at + 2];
                assert!(
                    !text.contains(pair),
                    "{pair} of the key was painted: {text}"
                );
            }
        }
    }

    #[test]
    fn undo_never_brings_back_a_key_that_was_typed() {
        let typed = "zq7-XKJ9";
        let mut page = form_page();
        let field = page.field();

        // Typed, left alone long enough for egui to keep it as something to undo to, and typed
        // on.
        page.frame_at(vec![egui::Event::Text(typed.to_owned())], Some(10.0));
        assert_eq!(page.form.typed(), typed, "the field has the keyboard");
        page.frame_at(Vec::new(), Some(12.0));
        page.frame_at(vec![egui::Event::Text("w".to_owned())], Some(12.1));
        assert_eq!(page.form.typed(), "zq7-XKJ9w");

        // Cancel, as the page carries it out.
        let cancel = page.cancel();
        assert_eq!(page.click(cancel), Some(Event::CancelKey));
        page.form.close();
        assert_eq!(page.form.typed(), "");
        assert!(
            egui::TextEdit::load_state(&page.ctx, field).is_none(),
            "egui still keeps the field's state"
        );

        // Open again, and Undo with the keyboard in the field.
        page.form.open(Provider::Anthropic);
        page.frame_at(Vec::new(), Some(13.0));
        page.frame_at(Vec::new(), Some(13.1));
        let undo = egui::Event::Key {
            key: egui::Key::Z,
            physical_key: Some(egui::Key::Z),
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::COMMAND,
        };
        page.frame_at(vec![undo], Some(13.2));
        page.frame_at(Vec::new(), Some(13.3));
        assert_eq!(page.form.typed(), "", "Undo brought the key back");

        // The field does take what is typed now, so Undo did reach it.
        page.frame_at(vec![egui::Event::Text("k".to_owned())], Some(13.4));
        assert_eq!(page.form.typed(), "k");
    }

    #[test]
    fn egui_keeps_nothing_of_the_key_once_the_form_is_gone() {
        let typed = "zq7-XKJ9";
        // Closed.
        let mut page = form_page();
        page.frame(vec![egui::Event::Text(typed.to_owned())]);
        page.painted();
        assert_eq!(page.form.typed(), typed);
        assert!(egui::TextEdit::load_state(&page.ctx, page.field()).is_some());
        page.form.close();
        assert!(egui::TextEdit::load_state(&page.ctx, page.field()).is_none());

        // Opened on another provider, as `Replace` does while it is open.
        let mut page = form_page();
        page.frame(vec![egui::Event::Text(typed.to_owned())]);
        page.form.open(Provider::Openai);
        assert!(egui::TextEdit::load_state(&page.ctx, page.field()).is_none());

        // Dropped while open, as when the dialog's state is made anew.
        let mut page = form_page();
        page.frame(vec![egui::Event::Text(typed.to_owned())]);
        let (ctx, field) = (page.ctx.clone(), page.field());
        assert!(egui::TextEdit::load_state(&ctx, field).is_some());
        page.form = KeyForm::default();
        assert!(egui::TextEdit::load_state(&ctx, field).is_none());
    }
}
