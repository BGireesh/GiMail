//! The agent: a run of Claude Code that answers a chat by calling tools Exo serves.
//!
//! [`Ai::ask`](crate::Ai::ask) sends one text and gets one answer. A run ([`Run`]) is longer: the
//! tool is started with no tools of its own and one tool server, Exo's ([`Tools`]), and what it
//! does comes back a step at a time ([`Steps`], [`Step`]) until it is done or has failed.
//!
//! This file holds what every part of a run shares: the types, the limits and the sentences a
//! failed run is explained with. The tool server is `server`, the reader of Claude Code's output
//! is `stream`, and the run's command line and standard input are `program`.
//!
//! Nothing of a run's words is ever logged. Every type here that holds a question, an answer, a
//! tool's arguments or its result has a `Debug` that shows lengths and counts only.

pub(crate) mod program;
pub(crate) mod server;
pub(crate) mod stream;

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::mpsc::UnboundedReceiver;
use tokio::task::AbortHandle;

use crate::{AiError, Choice, Tool};

/// The most tool calls a run may make. A later call is refused, and the run is told to answer
/// from what it has.
pub const MAX_TOOL_CALLS: usize = 40;
/// How long a run may go with no progress before it is stopped. The time a tool call spends
/// inside Exo doesn't count, and is at most [`TOOL_LIMIT`] a call.
pub const IDLE_LIMIT: Duration = Duration::from_secs(120);
/// How long one tool call may take inside Exo. A call that takes longer is given up on and
/// answered as failed, so a call that never returns can't hold the run open for good.
pub const TOOL_LIMIT: Duration = Duration::from_secs(60);
/// Calls that weren't run before the run is ended: the ones refused after the limit, and the
/// ones that named no tool of Exo's or had arguments too long to take.
pub const REFUSALS_BEFORE_END: usize = 5;
/// Why a run failed, when nothing came from it for [`IDLE_LIMIT`].
pub const WENT_QUIET: &str = "it went quiet for 2 minutes, so it was stopped";
/// Why a run failed, when the tool started with a tool that isn't one of Exo's. It follows
/// `Claude Code failed: `, and says what may help, since trying again alone won't.
pub const EXTRA_TOOLS: &str = "it started with tools Email didn't give it, so Email stopped it. \
                               Updating Email or Claude Code may fix this.";
/// Why a run failed, when the tool couldn't connect to Exo's tool server.
pub const NO_TOOL_SERVER: &str = "it couldn't reach Email's tools";
/// Why a run failed, when the default is a tool or key the agent can't run on.
pub const NOT_YET: &str = "it can't run the agent yet";

/// Whether `choice` can run the agent. Claude Code only, until Codex and keys are built.
pub fn runs(choice: Choice) -> bool {
    matches!(choice, Choice::Tool(Tool::Claude))
}

/// How far one run may go.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// The most tool calls it may make ([`MAX_TOOL_CALLS`]).
    pub tool_calls: usize,
    /// How long it may go with no progress ([`IDLE_LIMIT`]).
    pub idle: Duration,
    /// How long one tool call may take ([`TOOL_LIMIT`]).
    pub tool_limit: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            tool_calls: MAX_TOOL_CALLS,
            idle: IDLE_LIMIT,
            tool_limit: TOOL_LIMIT,
        }
    }
}

/// Who said a turn of the chat.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Role {
    /// The user.
    User,
    /// The tool, in an earlier run.
    Assistant,
}

/// One turn of the chat a run answers.
#[derive(Clone, PartialEq, Eq)]
pub struct Message {
    /// Who said it.
    pub role: Role,
    /// What was said.
    pub text: String,
}

/// Shows who said it and how long it is, and none of its words.
impl std::fmt::Debug for Message {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Message")
            .field("role", &self.role)
            .field("text", &characters(&self.text))
            .finish()
    }
}

/// What a run is given: its wording, the chat so far and the tools it may call.
#[derive(Clone)]
pub struct Run {
    /// The fixed wording that says what the agent is and may do. It is the only part that goes
    /// on the command line, so it never holds anything of the user's.
    pub instructions: String,
    /// Facts for this run: the date, the account's address, what the user is looking at. It
    /// goes on standard input.
    pub context: String,
    /// The chat, oldest first. The last is the user's question.
    pub messages: Vec<Message>,
    /// The tools the run may call.
    pub tools: Arc<dyn Tools>,
    /// How far it may go.
    pub limits: Limits,
}

/// Shows how long each part is and how many turns and tools there are, and none of the words.
impl std::fmt::Debug for Run {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Run")
            .field("instructions", &characters(&self.instructions))
            .field("context", &characters(&self.context))
            .field(
                "messages",
                &format_args!("{} messages", self.messages.len()),
            )
            .field("tools", &format_args!("{} tools", self.tools.specs().len()))
            .field("limits", &self.limits)
            .finish()
    }
}

/// A tool as the tool server lists it.
#[derive(Clone, Debug, PartialEq)]
pub struct ToolSpec {
    /// The tool's name, like `search_mail`.
    pub name: &'static str,
    /// What it does and how to call it, for the model to read.
    pub description: String,
    /// The JSON Schema of its arguments.
    pub schema: serde_json::Value,
}

/// What a tool call came back with.
#[derive(Clone, PartialEq, Eq)]
pub struct ToolResult {
    /// What the model reads.
    pub text: String,
    /// Whether the call failed. The text then says why.
    pub is_error: bool,
    /// A few words for the step's line, like `3 threads`. It holds nothing of the mail.
    pub summary: String,
    /// Whether the result leaves out something there was more of.
    pub cut_short: bool,
}

/// Shows how long the text and the summary are, and none of their words.
impl std::fmt::Debug for ToolResult {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ToolResult")
            .field("text", &characters(&self.text))
            .field("is_error", &self.is_error)
            .field("summary", &characters(&self.summary))
            .field("cut_short", &self.cut_short)
            .finish()
    }
}

/// A tool call under way.
pub type Calling = Pin<Box<dyn Future<Output = ToolResult> + Send>>;

/// The tools a run may call. Exo's mail and calendar tools are one of these.
pub trait Tools: Send + Sync + 'static {
    /// Every tool, as the tool server lists them.
    fn specs(&self) -> Vec<ToolSpec>;

    /// Calls the tool named `name` with `arguments`. A name that isn't one of
    /// [`Tools::specs`] and arguments of the wrong shape are answered with a result whose
    /// `is_error` is set, never a panic.
    fn call(&self, name: &str, arguments: serde_json::Value) -> Calling;
}

/// One thing a run did, in the order it did them.
#[derive(Clone, PartialEq)]
pub enum Step {
    /// The run has its place and its program, and this is what it runs on.
    Started(Choice),
    /// The newest text the tool wrote, whole.
    Text(String),
    /// A tool call began.
    ToolStarted {
        /// The call's number in this run, from 1.
        id: u64,
        /// The tool's name.
        name: String,
        /// What it was called with.
        arguments: serde_json::Value,
    },
    /// A tool call ended.
    ToolFinished {
        /// The number its [`Step::ToolStarted`] had.
        id: u64,
        /// Whether it worked.
        ok: bool,
        /// A few words on what it found ([`ToolResult::summary`]).
        summary: String,
        /// Whether its result left something out ([`ToolResult::cut_short`]).
        cut_short: bool,
    },
    /// The run ended with an answer. Nothing comes after it.
    Done(Done),
    /// The run ended without one. Nothing comes after it.
    Failed(AiError),
}

/// Shows which step it is, a call's number and how long each text is, and none of the words.
impl std::fmt::Debug for Step {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Step::Started(choice) => f.debug_tuple("Started").field(choice).finish(),
            Step::Text(text) => f.debug_tuple("Text").field(&characters(text)).finish(),
            Step::ToolStarted {
                id,
                name,
                arguments,
            } => f
                .debug_struct("ToolStarted")
                .field("id", id)
                .field("name", &characters(name))
                .field(
                    "arguments",
                    &format_args!("{} bytes", arguments.to_string().len()),
                )
                .finish(),
            Step::ToolFinished {
                id,
                ok,
                summary,
                cut_short,
            } => f
                .debug_struct("ToolFinished")
                .field("id", id)
                .field("ok", ok)
                .field("summary", &characters(summary))
                .field("cut_short", cut_short)
                .finish(),
            Step::Done(done) => f.debug_tuple("Done").field(done).finish(),
            Step::Failed(error) => f.debug_tuple("Failed").field(error).finish(),
        }
    }
}

/// How a run that answered ended.
#[derive(Clone, PartialEq, Eq)]
pub struct Done {
    /// The answer.
    pub text: String,
    /// Whether a tool call was refused because the run had made all it may, so the answer may
    /// be incomplete.
    pub hit_step_limit: bool,
}

/// Shows how long the answer is, and none of its words.
impl std::fmt::Debug for Done {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Done")
            .field("text", &characters(&self.text))
            .field("hit_step_limit", &self.hit_step_limit)
            .finish()
    }
}

/// What [`Ai::run`](crate::Ai::run) returns: the run's steps as they happen. Dropping it stops
/// the run and kills the program.
pub struct Steps {
    /// The steps the run's task sends.
    steps: UnboundedReceiver<Step>,
    /// The run's task, aborted when this is dropped.
    task: AbortHandle,
}

impl Steps {
    /// The steps `task` sends to `steps`. Dropping what this returns aborts `task`.
    pub(crate) fn new(steps: UnboundedReceiver<Step>, task: AbortHandle) -> Self {
        Self { steps, task }
    }

    /// The run's next step. `None` once it has ended, which is after its [`Step::Done`] or
    /// [`Step::Failed`].
    pub async fn next(&mut self) -> Option<Step> {
        self.steps.recv().await
    }
}

impl Drop for Steps {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Shows that it is a run's steps and nothing of them.
impl std::fmt::Debug for Steps {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Steps").finish_non_exhaustive()
    }
}

/// How long `text` is, as a `Debug` shows it in place of the text.
fn characters(text: &str) -> Characters {
    Characters(text.chars().count())
}

/// A count of characters, shown as `12 characters`.
struct Characters(usize);

impl std::fmt::Debug for Characters {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} characters", self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Two tools that answer nothing, for a run to list.
    struct Two;

    impl Tools for Two {
        fn specs(&self) -> Vec<ToolSpec> {
            ["search_mail", "read_thread"]
                .into_iter()
                .map(|name| ToolSpec {
                    name,
                    description: String::new(),
                    schema: serde_json::json!({"type": "object"}),
                })
                .collect()
        }

        fn call(&self, _name: &str, _arguments: serde_json::Value) -> Calling {
            Box::pin(async {
                ToolResult {
                    text: String::new(),
                    is_error: false,
                    summary: String::new(),
                    cut_short: false,
                }
            })
        }
    }

    #[test]
    fn only_claude_code_runs_the_agent() {
        for choice in Choice::ALL {
            assert_eq!(runs(choice), choice == Choice::Tool(Tool::Claude));
        }
    }

    #[test]
    fn a_run_s_limits_are_40_calls_and_two_minutes() {
        assert_eq!(
            Limits::default(),
            Limits {
                tool_calls: 40,
                idle: Duration::from_secs(120),
                tool_limit: Duration::from_secs(60),
            }
        );
    }

    #[test]
    fn debug_shows_lengths_and_none_of_the_words() {
        let run = Run {
            instructions: "Answer from the mailbox".into(),
            context: "The account is maya@brightmoor.co".into(),
            messages: vec![Message {
                role: Role::User,
                text: "are there renewal emails I haven't responded to?".into(),
            }],
            tools: Arc::new(Two),
            limits: Limits::default(),
        };
        let steps = [
            Step::Text("One renewal is waiting".into()),
            Step::ToolStarted {
                id: 1,
                name: "search_mail".into(),
                arguments: serde_json::json!({"query": "renewal"}),
            },
            Step::ToolFinished {
                id: 1,
                ok: true,
                summary: "3 threads from Figma".into(),
                cut_short: false,
            },
            Step::Done(Done {
                text: "Figma's plan renews Dec 14".into(),
                hit_step_limit: false,
            }),
            Step::Failed(AiError::Failed(
                Choice::Tool(Tool::Claude),
                "the renewal quote".into(),
            )),
        ];
        let result = ToolResult {
            text: "Your plan renews Dec 14".into(),
            is_error: false,
            summary: "1 renewal".into(),
            cut_short: true,
        };
        let shown = format!("{run:?} {:?} {steps:?} {result:?}", run.messages);
        for word in [
            "renewal",
            "maya",
            "brightmoor",
            "mailbox",
            "Figma",
            "Dec",
            "search_mail",
            "query",
        ] {
            assert!(!shown.contains(word), "{word} in {shown}");
        }
        assert!(shown.contains("2 tools"), "{shown}");
        assert_eq!(
            format!("{:?}", steps[0]),
            "Text(22 characters)",
            "a step says how long its text is"
        );
    }
}
