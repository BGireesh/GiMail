//! What stands in the Agent view's place while the agent can't run.
//!
//! [`gate`] reads the app's AI settings and says which [`Gate`] applies, if any: Email couldn't
//! set AI up on this Mac, AI is off, no AI tool is chosen, or what's chosen isn't Claude Code.
//! [`show`] draws its sentence in the middle of the view, with `Open AI settings` under it when
//! the settings can fix it. While one applies the view has no chats and no input box, and
//! nothing is started.

use egui::{CursorIcon, Rect, Sense, Ui, pos2, vec2};
use exo_ai::{Choice, Tool};
use exo_ui::{Family, Font, TextStyle};

/// The gate's sentence and its button: 14px/20px.
const LINE: TextStyle = TextStyle::new(Font::new(Family::Sans, 400), 14.0, 20.0);
/// Between the sentence and the button.
const GAP: f32 = 8.0;
/// The button that opens the AI settings.
const SETTINGS: &str = "Open AI settings";
/// What the view says when the app has no AI settings: why, and the one thing that may help.
const NO_SETTINGS: &str = "AI isn't available: Email couldn't tell who is signed in to this Mac. Reopen Email to try again.";

/// Why the agent can't run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Gate {
    /// The app has no AI settings: when it opened, the Mac didn't say where the user's home
    /// folder is or who the user is, and without both no AI tool can be found or run. Settings
    /// has no AI page then, so there is nothing to open, and only opening Email again asks the
    /// Mac again.
    NoSettings,
    /// The AI switch is off.
    Off,
    /// AI is on, and no tool or key is the default.
    NothingChosen,
    /// The default is this, which can't run the agent. Only Claude Code can.
    NeedsClaude(Choice),
}

impl Gate {
    /// What the view says in place of the chat.
    pub(crate) fn sentence(&self) -> String {
        match self {
            Self::NoSettings => NO_SETTINGS.to_owned(),
            Self::Off => "AI is off.".to_owned(),
            Self::NothingChosen => "No AI tool is chosen.".to_owned(),
            Self::NeedsClaude(choice) => format!(
                "Agent needs {}. {} is chosen in Settings.",
                Tool::Claude.name(),
                choice.name()
            ),
        }
    }

    /// The button under the sentence, which opens the AI settings. None where there are no AI
    /// settings to open.
    pub(crate) fn button(&self) -> Option<&'static str> {
        match self {
            Self::NoSettings => None,
            Self::Off | Self::NothingChosen | Self::NeedsClaude(_) => Some(SETTINGS),
        }
    }
}

/// What keeps the agent from running with the AI settings `ai`, or `None` when it can run: AI is
/// on and Claude Code is the default. The switch and the default are read through `exo-ai`, and
/// nothing is started.
pub(crate) fn gate(ai: Option<&exo_ai::Ai>) -> Option<Gate> {
    let Some(ai) = ai else {
        return Some(Gate::NoSettings);
    };
    if !ai.is_on() {
        return Some(Gate::Off);
    }
    match ai.default() {
        None => Some(Gate::NothingChosen),
        Some(choice) if exo_ai::agent::runs(choice) => None,
        Some(choice) => Some(Gate::NeedsClaude(choice)),
    }
}

/// Draws `gate` in the middle of `rect`: its sentence, and its button under it if it has one.
/// Returns where the button was drawn, and whether it was clicked.
pub(crate) fn show(ui: &Ui, rect: Rect, gate: Gate) -> Option<(Rect, bool)> {
    let ctx = ui.ctx().clone();
    let palette = exo_ui::palette(&ctx);
    let painter = ui.painter();
    let sentence = gate.sentence();
    let button = gate.button();
    let height = if button.is_some() {
        2.0 * LINE.line_height + GAP
    } else {
        LINE.line_height
    };
    let top = (rect.center().y - height / 2.0).round();
    let left_of = |text: &str| (rect.center().x - LINE.width(&ctx, text) / 2.0).round();
    LINE.paint_line(
        painter,
        pos2(left_of(&sentence), top),
        &sentence,
        palette.text_base_default,
        None,
    );
    let button = button?;
    let at = pos2(left_of(button), top + LINE.line_height + GAP);
    let width = LINE.paint_line(painter, at, button, palette.link_text_primary, None);
    let hit = Rect::from_min_size(at, vec2(width, LINE.line_height));
    let clicked = ui
        .interact(hit, exo_ui::id(&ctx, "agent-gate-settings"), Sense::click())
        .on_hover_cursor(CursorIcon::PointingHand)
        .clicked();
    Some((hit, clicked))
}

#[cfg(test)]
mod tests {
    use std::{
        os::unix::fs::PermissionsExt as _,
        path::{Path, PathBuf},
        sync::Arc,
    };

    use exo_ai::Provider;

    use super::*;

    /// A folder of this test's own, empty.
    fn folder(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "exo-agent-gate-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("a folder");
        dir
    }

    /// AI settings kept in `dir`, which find their tools in `dir/bin` and nowhere else. Nothing
    /// drives the runtime, so no tool is ever started and a tool that is found stays unchecked.
    fn ai_in(dir: &Path, runtime: &tokio::runtime::Runtime) -> exo_ai::Ai {
        exo_ai::Ai::load(exo_ai::Config {
            state: dir.join("state"),
            home: dir.to_path_buf(),
            user: "maya".to_owned(),
            folders: vec![dir.join("bin")],
            keys: Arc::new(exo_ai::MemoryKeys::default()),
            endpoints: exo_ai::Endpoints::mock("http://127.0.0.1:1"),
            runtime: runtime.handle().clone(),
            status_limit: std::time::Duration::from_secs(1),
            ask_limit: std::time::Duration::from_secs(1),
            changed: Arc::new(|| {}),
        })
    }

    /// Puts a program called as `tool` is in `dir/bin`, where [`ai_in`] looks.
    fn install(dir: &Path, tool: Tool) {
        let bin = dir.join("bin");
        std::fs::create_dir_all(&bin).expect("a folder");
        let path = bin.join(tool.program());
        std::fs::write(&path, "#!/bin/sh\nexit 0\n").expect("the program is written");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
            .expect("the program may be run");
    }

    fn runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("a runtime")
    }

    #[test]
    fn without_ai_settings_the_gate_says_ai_isn_t_available() {
        let gate = gate(None).expect("gated");
        assert_eq!(gate, Gate::NoSettings);
        assert_eq!(
            gate.sentence(),
            "AI isn't available: Email couldn't tell who is signed in to this Mac. \
             Reopen Email to try again."
        );
        assert_eq!(gate.button(), None, "there are no AI settings to open");
    }

    #[test]
    fn with_the_switch_off_the_gate_says_ai_is_off() {
        let (dir, runtime) = (folder("off"), runtime());
        // Claude Code is there and chosen, and the switch still decides.
        install(&dir, Tool::Claude);
        let ai = ai_in(&dir, &runtime);
        ai.set_default(Choice::Tool(Tool::Claude));
        assert!(!ai.is_on(), "AI is off until it is turned on");
        let gate = gate(Some(&ai)).expect("gated");
        assert_eq!(gate, Gate::Off);
        assert_eq!(gate.sentence(), "AI is off.");
        assert_eq!(gate.button(), Some("Open AI settings"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn with_nothing_chosen_the_gate_says_so() {
        let (dir, runtime) = (folder("nothing-chosen"), runtime());
        let ai = ai_in(&dir, &runtime);
        ai.set_on(true);
        assert_eq!(ai.default(), None);
        let gate = gate(Some(&ai)).expect("gated");
        assert_eq!(gate, Gate::NothingChosen);
        assert_eq!(gate.sentence(), "No AI tool is chosen.");
        assert_eq!(gate.button(), Some("Open AI settings"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn with_codex_chosen_the_gate_asks_for_claude_code() {
        let (dir, runtime) = (folder("codex"), runtime());
        install(&dir, Tool::Codex);
        // Claude Code being there too changes nothing: the default is what runs.
        install(&dir, Tool::Claude);
        let ai = ai_in(&dir, &runtime);
        ai.set_default(Choice::Tool(Tool::Codex));
        ai.set_on(true);
        let gate = gate(Some(&ai)).expect("gated");
        assert_eq!(gate, Gate::NeedsClaude(Choice::Tool(Tool::Codex)));
        assert_eq!(
            gate.sentence(),
            "Agent needs Claude Code. Codex is chosen in Settings."
        );
        assert_eq!(gate.button(), Some("Open AI settings"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn with_an_api_key_chosen_the_gate_asks_for_claude_code() {
        let (dir, runtime) = (folder("key"), runtime());
        let ai = ai_in(&dir, &runtime);
        ai.save_key(Provider::Openai, "sk-test-0123456789ab12")
            .expect("the key is kept");
        ai.set_default(Choice::Key(Provider::Openai));
        ai.set_on(true);
        let gate = gate(Some(&ai)).expect("gated");
        assert_eq!(gate, Gate::NeedsClaude(Choice::Key(Provider::Openai)));
        assert_eq!(
            gate.sentence(),
            format!(
                "Agent needs Claude Code. {} is chosen in Settings.",
                Choice::Key(Provider::Openai).name()
            )
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn with_claude_code_chosen_and_ai_on_nothing_is_in_the_way() {
        let (dir, runtime) = (folder("claude"), runtime());
        install(&dir, Tool::Claude);
        let ai = ai_in(&dir, &runtime);
        ai.set_default(Choice::Tool(Tool::Claude));
        ai.set_on(true);
        assert_eq!(ai.default(), Some(Choice::Tool(Tool::Claude)));
        assert_eq!(gate(Some(&ai)), None);
        // Turning AI off again closes the gate.
        ai.set_on(false);
        assert_eq!(gate(Some(&ai)), Some(Gate::Off));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
