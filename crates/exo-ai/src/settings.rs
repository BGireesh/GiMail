//! The saved AI settings: `ai.json` in the app's state folder, beside `quit.json` and
//! `window.json`. They are app-wide, one set for every account. No API key is ever in this file.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::{Choice, Tool};

/// The file in the state folder.
pub const FILE_NAME: &str = "ai.json";

/// What the file holds. Off, with nothing chosen, until the user says otherwise.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Saved {
    /// The AI switch.
    pub on: bool,
    /// The tool or key every request goes to.
    pub default: Option<Choice>,
    /// Where a tool is, for the tools the user pointed at by hand.
    pub paths: BTreeMap<Tool, PathBuf>,
    /// The model to ask for, for the choices that shouldn't use their own default.
    pub models: BTreeMap<Choice, String>,
}

impl Saved {
    /// The settings kept in `state`, the state folder. No file means the defaults. So does a file
    /// that can't be read or understood, such as one from a newer version: AI is then off, and
    /// the file is left alone until a setting changes.
    pub fn load(state: &Path) -> Saved {
        let path = state.join(FILE_NAME);
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) => {
                if error.kind() != std::io::ErrorKind::NotFound {
                    log::warn!("reading {}: {error}", path.display());
                }
                return Saved::default();
            }
        };
        match serde_json::from_slice(&bytes) {
            Ok(saved) => saved,
            Err(error) => {
                // serde's message can quote the file, so only where and what kind goes in the log.
                log::warn!(
                    "ignoring {}: {:?} error at line {}, column {}",
                    path.display(),
                    error.classify(),
                    error.line(),
                    error.column()
                );
                Saved::default()
            }
        }
    }

    /// Writes the settings into `state` through a temporary file beside `ai.json`, so a crash
    /// never leaves half of them.
    pub fn save(&self, state: &Path) -> std::io::Result<()> {
        let json = serde_json::to_vec_pretty(self)?;
        std::fs::create_dir_all(state)?;
        let path = state.join(FILE_NAME);
        let temporary = state.join(format!("{FILE_NAME}.tmp-{}", std::process::id()));
        let written =
            std::fs::write(&temporary, json).and_then(|()| std::fs::rename(&temporary, &path));
        if written.is_err() {
            let _ = std::fs::remove_file(&temporary);
        }
        written
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Provider;

    #[test]
    fn nothing_saved_is_off() {
        let state = tempfile::tempdir().unwrap();
        let saved = Saved::load(state.path());
        assert_eq!(saved, Saved::default());
        assert!(!saved.on);
        assert_eq!(saved.default, None);
    }

    #[test]
    fn what_is_saved_comes_back() {
        let state = tempfile::tempdir().unwrap();
        let saved = Saved {
            on: true,
            default: Some(Choice::Tool(Tool::Codex)),
            paths: BTreeMap::from([(
                Tool::Opencode,
                PathBuf::from("/Users/maya/My Tools/opencode"),
            )]),
            models: BTreeMap::from([
                (Choice::Tool(Tool::Claude), "sonnet".to_owned()),
                (Choice::Key(Provider::Openai), "gpt-mid".to_owned()),
            ]),
        };
        saved.save(state.path()).unwrap();
        assert_eq!(Saved::load(state.path()), saved);

        let json: serde_json::Value =
            serde_json::from_slice(&std::fs::read(state.path().join(FILE_NAME)).unwrap()).unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "on": true,
                "default": "codex",
                "paths": { "opencode": "/Users/maya/My Tools/opencode" },
                "models": { "claude": "sonnet", "openai-key": "gpt-mid" },
            })
        );
    }

    #[test]
    fn saving_makes_the_state_folder() {
        let parent = tempfile::tempdir().unwrap();
        let state = parent.path().join("not there yet");
        let saved = Saved {
            on: true,
            ..Saved::default()
        };
        saved.save(&state).unwrap();
        assert_eq!(Saved::load(&state), saved);
    }

    #[test]
    fn a_garbled_file_is_off_and_left_alone() {
        let state = tempfile::tempdir().unwrap();
        let path = state.path().join(FILE_NAME);
        std::fs::write(&path, b"{nope").unwrap();
        assert_eq!(Saved::load(state.path()), Saved::default());
        assert_eq!(std::fs::read(&path).unwrap(), b"{nope");
    }

    #[test]
    fn a_newer_file_s_unknown_default_is_off() {
        let state = tempfile::tempdir().unwrap();
        let path = state.path().join(FILE_NAME);
        let newer = br#"{"on":true,"default":"gemini"}"#;
        std::fs::write(&path, newer).unwrap();
        assert_eq!(Saved::load(state.path()), Saved::default());
        assert_eq!(std::fs::read(&path).unwrap(), newer);
    }

    #[test]
    fn a_file_with_only_the_switch_keeps_the_rest_at_their_defaults() {
        let state = tempfile::tempdir().unwrap();
        std::fs::write(state.path().join(FILE_NAME), br#"{"on":true,"later":[1]}"#).unwrap();
        let saved = Saved::load(state.path());
        assert_eq!(
            saved,
            Saved {
                on: true,
                ..Saved::default()
            }
        );
    }

    #[test]
    fn saving_leaves_no_temporary_file() {
        let state = tempfile::tempdir().unwrap();
        let mut saved = Saved::default();
        saved.save(state.path()).unwrap();
        saved.on = true;
        saved.save(state.path()).unwrap();
        let names: Vec<_> = std::fs::read_dir(state.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(names, [std::ffi::OsString::from(FILE_NAME)]);
        assert!(Saved::load(state.path()).on);
    }
}
