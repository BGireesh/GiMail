//! The AI tools Exo can ask, the half without UI.
//!
//! Exo has no AI service of its own. It asks a tool the user already has signed in on this Mac
//! (Claude Code or Codex), or a provider directly with an API key the user pasted. This
//! crate finds the tools ([`find`]), remembers the AI settings in `ai.json` in the app's state
//! folder ([`Saved`]), and holds the types every part of it shares: which tool or key is asked
//! ([`Choice`]), what is asked ([`Request`]) and how asking fails ([`AiError`]).

pub mod agent;
pub mod ai;
pub mod api;
pub mod find;
pub mod key;
pub mod run;
pub mod settings;
pub mod tools;

pub use ai::{Ai, Config, Row, State, Tested};
pub use api::Endpoints;
pub use key::{KeyError, KeyStore, MemoryKeys};
pub use settings::Saved;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// The most text a request may carry, in characters.
pub const MAX_TEXT: usize = 200_000;

/// A command-line AI tool Exo can run.
///
/// opencode was left out on 2026-12-05: tried by hand, `opencode run --agent plan` ran a shell
/// command and fetched a web page without asking.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Tool {
    /// Claude Code.
    Claude,
    /// Codex.
    Codex,
}

impl Tool {
    /// Every tool, in the order the AI page lists them.
    pub const ALL: [Tool; 2] = [Tool::Claude, Tool::Codex];

    /// The name the user sees.
    pub fn name(self) -> &'static str {
        match self {
            Tool::Claude => "Claude Code",
            Tool::Codex => "Codex",
        }
    }

    /// The file name of the tool's program, which is also the word it is saved as.
    pub fn program(self) -> &'static str {
        match self {
            Tool::Claude => "claude",
            Tool::Codex => "codex",
        }
    }

    /// What to run in Terminal to sign the tool in.
    pub fn sign_in_hint(self) -> &'static str {
        match self {
            Tool::Claude => "claude auth login",
            Tool::Codex => "codex login",
        }
    }
}

/// A company whose service Exo can ask directly with an API key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Provider {
    /// Anthropic.
    Anthropic,
    /// OpenAI.
    Openai,
}

impl Provider {
    /// Both providers, in the order the AI page lists them.
    pub const ALL: [Provider; 2] = [Provider::Anthropic, Provider::Openai];

    /// The name the user sees.
    pub fn name(self) -> &'static str {
        match self {
            Provider::Anthropic => "Anthropic",
            Provider::Openai => "OpenAI",
        }
    }

    /// The account name the provider's key is kept under in the Keychain.
    pub fn account(self) -> &'static str {
        match self {
            Provider::Anthropic => "anthropic",
            Provider::Openai => "openai",
        }
    }
}

/// What a request is sent to: a tool on this Mac, or a provider with the user's API key. It is
/// saved as one word (see [`Choice::word`]), also where it is the key of a map.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Choice {
    /// A command-line tool.
    Tool(Tool),
    /// A provider, asked with the key saved for it.
    Key(Provider),
}

impl Choice {
    /// Every choice, in the order the AI page lists them.
    pub const ALL: [Choice; 4] = [
        Choice::Tool(Tool::Claude),
        Choice::Tool(Tool::Codex),
        Choice::Key(Provider::Anthropic),
        Choice::Key(Provider::Openai),
    ];

    /// The name the user sees, like `Claude Code` or `OpenAI API key`.
    pub fn name(self) -> String {
        match self {
            Choice::Tool(tool) => tool.name().to_owned(),
            Choice::Key(provider) => format!("{} API key", provider.name()),
        }
    }

    /// The word the choice is saved as: `claude`, `codex`, `anthropic-key` or `openai-key`.
    pub fn word(self) -> &'static str {
        match self {
            Choice::Tool(tool) => tool.program(),
            Choice::Key(Provider::Anthropic) => "anthropic-key",
            Choice::Key(Provider::Openai) => "openai-key",
        }
    }

    /// The choice saved as `word`, if it is one.
    pub fn from_word(word: &str) -> Option<Choice> {
        Choice::ALL.into_iter().find(|choice| choice.word() == word)
    }
}

impl Serialize for Choice {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.word())
    }
}

impl<'de> Deserialize<'de> for Choice {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        /// Reads a choice from its word.
        struct Word;

        impl serde::de::Visitor<'_> for Word {
            type Value = Choice;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("the word for an AI tool or key")
            }

            fn visit_str<E: serde::de::Error>(self, word: &str) -> Result<Choice, E> {
                Choice::from_word(word).ok_or_else(|| E::custom("not an AI tool or key Exo knows"))
            }
        }

        deserializer.deserialize_str(Word)
    }
}

/// What a feature asks: its own fixed wording and the text to work on. The two are kept apart all
/// the way to the tool, so the tool is told which part is material and which part is what to do.
#[derive(Clone, PartialEq, Eq)]
pub struct Request {
    /// What to do with the text, in the feature's own words.
    pub instructions: String,
    /// The user's or the email's text.
    pub text: String,
}

/// Shows how long each part is and none of its words, so a request can't end up in the log.
impl std::fmt::Debug for Request {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let characters = |part: &str| part.chars().count();
        f.debug_struct("Request")
            .field(
                "instructions",
                &format_args!("{} characters", characters(&self.instructions)),
            )
            .field(
                "text",
                &format_args!("{} characters", characters(&self.text)),
            )
            .finish()
    }
}

/// Why a request got no answer. What it displays is the sentence the user reads. Its `Debug`
/// leaves out the reason [`AiError::Failed`] carries.
#[derive(Clone, PartialEq, Eq, thiserror::Error)]
pub enum AiError {
    /// The AI switch is off.
    #[error("AI is off. Turn it on in Settings.")]
    Off,
    /// The switch is on and no tool or key is the default.
    #[error("No AI tool is chosen. Choose one in Settings.")]
    NothingChosen,
    /// The default's program isn't on this Mac, or its key isn't saved.
    #[error("{} wasn't found on this Mac. Check Settings.", .0.name())]
    NotFound(Choice),
    /// The tool says it isn't signed in, or the provider refused the key (401).
    #[error("{}", not_signed_in(.0))]
    NotSignedIn(Choice),
    /// No answer came within the time a request gets.
    #[error("{} took longer than 90 seconds.", .0.name())]
    TimedOut(Choice),
    /// The text is over [`MAX_TEXT`] characters.
    #[error("The text is too long for AI (over 200,000 characters).")]
    TooLong,
    /// The request was stopped before it finished.
    #[error("Cancelled.")]
    Cancelled,
    /// Anything else, with a short reason for the user. The reason is shown, never logged.
    #[error("{} failed: {}", .0.name(), .1)]
    Failed(Choice, String),
}

/// Shows which variant it is and what was asked. Of [`AiError::Failed`]'s reason it shows only the
/// length: a tool may repeat the text it was given in its own message, and `Debug` output ends up
/// in logs.
impl std::fmt::Debug for AiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AiError::Off => f.write_str("Off"),
            AiError::NothingChosen => f.write_str("NothingChosen"),
            AiError::NotFound(choice) => f.debug_tuple("NotFound").field(choice).finish(),
            AiError::NotSignedIn(choice) => f.debug_tuple("NotSignedIn").field(choice).finish(),
            AiError::TimedOut(choice) => f.debug_tuple("TimedOut").field(choice).finish(),
            AiError::TooLong => f.write_str("TooLong"),
            AiError::Cancelled => f.write_str("Cancelled"),
            AiError::Failed(choice, reason) => f
                .debug_tuple("Failed")
                .field(choice)
                .field(&format_args!("{} characters", reason.chars().count()))
                .finish(),
        }
    }
}

/// The sentence for [`AiError::NotSignedIn`], which differs between a tool and a key.
fn not_signed_in(choice: &Choice) -> String {
    match choice {
        Choice::Tool(tool) => format!(
            "{} isn't signed in. In Terminal, run: {}",
            tool.name(),
            tool.sign_in_hint()
        ),
        Choice::Key(provider) => format!(
            "The {} API key was refused. Replace it in Settings.",
            provider.name()
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn choices_are_saved_as_one_word() {
        assert_eq!(
            serde_json::to_string(&Choice::Tool(Tool::Claude)).unwrap(),
            "\"claude\""
        );
        assert_eq!(
            serde_json::to_string(&Choice::Key(Provider::Openai)).unwrap(),
            "\"openai-key\""
        );
        assert_eq!(
            serde_json::from_str::<Choice>("\"anthropic-key\"").unwrap(),
            Choice::Key(Provider::Anthropic)
        );
        assert!(serde_json::from_str::<Choice>("\"cursor\"").is_err());
    }

    #[test]
    fn opencode_is_not_a_tool_or_a_choice() {
        assert_eq!(Tool::ALL, [Tool::Claude, Tool::Codex]);
        assert_eq!(Choice::ALL.len(), 4);
        assert_eq!(Choice::from_word("opencode"), None);
        assert!(serde_json::from_str::<Choice>("\"opencode\"").is_err());
        assert!(serde_json::from_str::<Tool>("\"opencode\"").is_err());
        for tool in Tool::ALL {
            assert!(!tool.sign_in_hint().contains("opencode"), "{tool:?}");
        }
    }

    #[test]
    fn every_choice_comes_back_from_its_word() {
        for choice in Choice::ALL {
            let word = serde_json::to_string(&choice).unwrap();
            assert_eq!(word, format!("\"{}\"", choice.word()));
            assert_eq!(serde_json::from_str::<Choice>(&word).unwrap(), choice);
        }
    }

    #[test]
    fn a_request_s_debug_leaves_its_words_out() {
        let r = Request {
            instructions: "Fix grammar".into(),
            text: "dear maya".into(),
        };
        let shown = format!("{r:?}");
        assert!(
            !shown.contains("maya") && !shown.contains("grammar"),
            "{shown}"
        );
    }

    #[test]
    fn errors_say_what_to_do() {
        assert_eq!(
            AiError::NotSignedIn(Choice::Tool(Tool::Codex)).to_string(),
            "Codex isn't signed in. In Terminal, run: codex login"
        );
        assert_eq!(
            AiError::Failed(Choice::Tool(Tool::Claude), "usage limit reached".into()).to_string(),
            "Claude Code failed: usage limit reached"
        );
        assert_eq!(
            AiError::NotSignedIn(Choice::Key(Provider::Anthropic)).to_string(),
            "The Anthropic API key was refused. Replace it in Settings."
        );
        assert_eq!(
            AiError::NotFound(Choice::Key(Provider::Openai)).to_string(),
            "OpenAI API key wasn't found on this Mac. Check Settings."
        );
        assert_eq!(
            AiError::TimedOut(Choice::Tool(Tool::Codex)).to_string(),
            "Codex took longer than 90 seconds."
        );
    }

    #[test]
    fn a_failure_s_debug_leaves_its_reason_out() {
        let failed = AiError::Failed(
            Choice::Tool(Tool::Codex),
            "dear maya, see you thursday".to_owned(),
        );
        let shown = format!("{failed:?} {:?}", Err::<String, _>(failed.clone()));
        assert!(
            !shown.contains("maya") && !shown.contains("thursday"),
            "{shown}"
        );
        assert_eq!(format!("{failed:?}"), "Failed(Tool(Codex), 27 characters)");
        // What the user reads still has the reason.
        assert_eq!(
            failed.to_string(),
            "Codex failed: dear maya, see you thursday"
        );

        // The other variants show as they did when `Debug` was derived.
        let claude = Choice::Tool(Tool::Claude);
        for (error, shown) in [
            (AiError::Off, "Off"),
            (AiError::NothingChosen, "NothingChosen"),
            (AiError::NotFound(claude), "NotFound(Tool(Claude))"),
            (AiError::NotSignedIn(claude), "NotSignedIn(Tool(Claude))"),
            (AiError::TimedOut(claude), "TimedOut(Tool(Claude))"),
            (AiError::TooLong, "TooLong"),
            (AiError::Cancelled, "Cancelled"),
        ] {
            assert_eq!(format!("{error:?}"), shown);
        }
    }
}
