//! Claude Code's `stream-json` output, read a line at a time.
//!
//! A run cares about three of the lines Claude Code prints ([`Line`]): the `init` line, with the
//! tools the program started with and whether Exo's tool server connected; the assistant's text;
//! and the result. [`claude`] tells them apart. Every other line is passed over: tool steps come
//! from Exo's own server, not from here.
//!
//! The lines were recorded from Claude Code 2.1.337 on 2026-12-06
//! (`tests/fixtures/claude-stream.jsonl`).

use serde_json::Value;

use crate::tools::{failure, first_line};
use crate::{AiError, Choice, Tool};

/// The name Exo's tool server has in `mcp.json`, and so in the `init` line.
const SERVER: &str = "exo";

/// What the `init` line says of a tool server the program reached.
const CONNECTED: &str = "connected";

/// One line of Claude Code's output, as far as a run cares.
#[derive(Clone, PartialEq, Eq)]
pub(crate) enum Line {
    /// The first line: what the program started with.
    Init {
        /// Every tool the program has. Exo's are named `mcp__exo__` and the tool's name. When
        /// the line doesn't list its tools as it should, this holds one name that is no tool of
        /// Exo's, so the line can't pass for a program with none but Exo's.
        tools: Vec<String>,
        /// Whether it reached Exo's tool server.
        exo_connected: bool,
    },
    /// Text the assistant wrote, whole.
    Text(String),
    /// The last line: the answer, or why there isn't one.
    Result(Result<String, AiError>),
    /// Anything else: a tool call, a tool's result, thinking, a rate-limit note, a line that
    /// isn't JSON.
    Other,
}

/// Shows which line it is and how much it holds, and none of its words.
impl std::fmt::Debug for Line {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Line::Init {
                tools,
                exo_connected,
            } => f
                .debug_struct("Init")
                .field("tools", &format_args!("{} tools", tools.len()))
                .field("exo_connected", exo_connected)
                .finish(),
            Line::Text(text) => f
                .debug_tuple("Text")
                .field(&format_args!("{} characters", text.chars().count()))
                .finish(),
            Line::Result(Ok(answer)) => f
                .debug_tuple("Result")
                .field(&format_args!("{} characters", answer.chars().count()))
                .finish(),
            Line::Result(Err(error)) => f.debug_tuple("Result").field(error).finish(),
            Line::Other => f.write_str("Other"),
        }
    }
}

/// What `line`, one line Claude Code printed with `--output-format stream-json`, is.
pub(crate) fn claude(line: &[u8]) -> Line {
    let Ok(Value::Object(line)) = serde_json::from_slice::<Value>(line) else {
        return Line::Other;
    };
    let word = |name: &'static str| line.get(name).and_then(Value::as_str);
    match word("type") {
        Some("system") if word("subtype") == Some("init") => Line::Init {
            tools: tools(line.get("tools")),
            exo_connected: exo_connected(line.get("mcp_servers")),
        },
        Some("assistant") => text(line.get("message")).map_or(Line::Other, Line::Text),
        Some("result") => Line::Result(result(
            word("result"),
            line.get("is_error"),
            line.get("api_error_status"),
        )),
        _ => Line::Other,
    }
}

/// The answer in a result line, or why there isn't one, read as the one line Claude Code
/// answers a single request with is read (`tools::read_answer`): anything but a plain `false`
/// for `is_error` is a failure, and the result is then the reason.
fn result(
    result: Option<&str>,
    is_error: Option<&Value>,
    status: Option<&Value>,
) -> Result<String, AiError> {
    let choice = Choice::Tool(Tool::Claude);
    if is_error != Some(&Value::Bool(false)) {
        let status = status.and_then(Value::as_u64);
        return Err(failure(choice, result.and_then(first_line), status));
    }
    match result.map(str::trim) {
        Some(answer) if !answer.is_empty() => Ok(answer.to_owned()),
        _ => Err(failure(choice, None, None)),
    }
}

/// The tools an `init` line lists. A list that isn't one, or has something in it that isn't a
/// name, gives that as it was written, which is no tool of Exo's.
fn tools(listed: Option<&Value>) -> Vec<String> {
    match listed {
        Some(Value::Array(listed)) => listed
            .iter()
            .map(|tool| match tool {
                Value::String(name) => name.clone(),
                other => other.to_string(),
            })
            .collect(),
        Some(other) => vec![other.to_string()],
        None => vec!["null".to_owned()],
    }
}

/// Whether an `init` line's tool servers have Exo's among them, connected.
fn exo_connected(servers: Option<&Value>) -> bool {
    let Some(Value::Array(servers)) = servers else {
        return false;
    };
    servers.iter().any(|server| {
        server.get("name").and_then(Value::as_str) == Some(SERVER)
            && server.get("status").and_then(Value::as_str) == Some(CONNECTED)
    })
}

/// The text in an assistant's message: its text parts, a blank line between two. `None` for a
/// message with none, such as a tool call or thinking.
fn text(message: Option<&Value>) -> Option<String> {
    let parts = message?.get("content")?.as_array()?;
    let texts: Vec<&str> = parts
        .iter()
        .filter(|part| part.get("type").and_then(Value::as_str) == Some("text"))
        .filter_map(|part| part.get("text").and_then(Value::as_str))
        .filter(|text| !text.trim().is_empty())
        .collect();
    (!texts.is_empty()).then(|| texts.join("\n\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::NO_ANSWER;

    const CLAUDE: Choice = Choice::Tool(Tool::Claude);

    /// What Claude Code 2.1.337 printed for a run that searched four times and answered.
    const RECORDED: &str = include_str!("../../tests/fixtures/claude-stream.jsonl");

    /// What the recorded answer starts with.
    const ANSWER_START: &str = "One renewal email is unanswered:";

    #[test]
    fn the_recorded_run_reads_as_init_text_and_result() {
        let printed: Vec<&str> = RECORDED.lines().collect();
        let read: Vec<Line> = printed.iter().map(|line| claude(line.as_bytes())).collect();

        assert_eq!(
            read[0],
            Line::Init {
                tools: vec!["mcp__exo__search_mail".to_owned()],
                exo_connected: true,
            }
        );

        let texts: Vec<&String> = read
            .iter()
            .filter_map(|line| match line {
                Line::Text(text) => Some(text),
                _ => None,
            })
            .collect();
        assert_eq!(texts.len(), 1, "{read:?}");
        assert!(texts[0].starts_with(ANSWER_START));
        assert!(texts[0].ends_with("is already answered."));

        let Some(Line::Result(Ok(answer))) = read.last() else {
            panic!("the last line isn't an answer: {read:?}");
        };
        assert!(answer.starts_with(ANSWER_START));
        assert_eq!(answer, texts[0]);

        let mut passed_over = 0;
        for (printed, read) in printed.iter().zip(&read) {
            let is_step = ["tool_use", "tool_result", "thinking", "rate_limit_event"]
                .iter()
                .any(|kind| printed.contains(&format!("\"type\": \"{kind}\"")));
            if is_step {
                assert_eq!(*read, Line::Other, "{printed}");
                passed_over += 1;
            }
        }
        assert_eq!(passed_over, 10);
        assert_eq!(read.len(), 13);
    }

    #[test]
    fn a_result_line_is_found_whatever_its_key_order() {
        let first = br#"{"type":"result","subtype":"success","is_error":false,"result":"One renewal is waiting: [[thread:18c2a91f0b3d77e4]]","num_turns":2}"#;
        let last = br#"{"num_turns":2,"result":"  One renewal is waiting: [[thread:18c2a91f0b3d77e4]]\n","is_error":false,"subtype":"success","type":"result"}"#;
        let answer = Line::Result(Ok(
            "One renewal is waiting: [[thread:18c2a91f0b3d77e4]]".to_owned()
        ));
        assert_eq!(claude(first), answer);
        assert_eq!(claude(last), answer, "and its ends are trimmed");

        // A result with nothing in it is no answer.
        let no_answer = Line::Result(Err(AiError::Failed(CLAUDE, NO_ANSWER.to_owned())));
        assert_eq!(
            claude(br#"{"type":"result","is_error":false,"result":"  "}"#),
            no_answer
        );
        assert_eq!(claude(br#"{"type":"result","is_error":false}"#), no_answer);
    }

    #[test]
    fn a_line_that_is_not_json_or_of_an_unknown_type_is_other() {
        let lines: [&[u8]; 11] = [
            b"",
            b"a warning before the answer",
            b"{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"Your plan ren",
            b"[1, 2]",
            b"\"result\"",
            br#"{"type":"stream_event","event":{"type":"content_block_delta"}}"#,
            br#"{"type":"system","subtype":"compact_boundary"}"#,
            br#"{"type":"user","message":{"role":"user","content":[{"type":"text","text":"Your plan renews Dec 14"}]}}"#,
            br#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"  "}]}}"#,
            br#"{"result":"Your plan renews Dec 14","is_error":false}"#,
            b"\xff\xfe{\"type\":\"result\"}",
        ];
        for (number, line) in lines.into_iter().enumerate() {
            assert_eq!(claude(line), Line::Other, "line {number}");
        }
    }

    #[test]
    fn an_error_result_gives_its_first_line_and_401_is_not_signed_in() {
        let no_model = br#"{"type":"result","is_error":true,"subtype":"success","result":"There's an issue with the selected model (no-such-model-xyz).\nRun --model to pick a different model.","api_error_status":404}"#;
        assert_eq!(
            claude(no_model),
            Line::Result(Err(AiError::Failed(
                CLAUDE,
                "There's an issue with the selected model (no-such-model-xyz).".to_owned()
            )))
        );

        let not_signed_in = Line::Result(Err(AiError::NotSignedIn(CLAUDE)));
        let refused = br#"{"type":"result","is_error":true,"result":"API Error: the service refused the request","api_error_status":401}"#;
        assert_eq!(claude(refused), not_signed_in);
        let signed_out =
            r#"{"type":"result","is_error":true,"result":"Not logged in · Please run /login"}"#;
        assert_eq!(claude(signed_out.as_bytes()), not_signed_in);

        // A result that doesn't say it isn't an error is one, and one with no reason says so.
        assert_eq!(
            claude(br#"{"type":"result","subtype":"error_max_turns"}"#),
            Line::Result(Err(AiError::Failed(CLAUDE, NO_ANSWER.to_owned())))
        );
    }

    #[test]
    fn an_init_line_says_what_the_program_started_with() {
        let extra = br#"{"type":"system","subtype":"init","tools":["mcp__exo__search_mail","Bash"],"mcp_servers":[{"name":"exo","status":"connected"}]}"#;
        assert_eq!(
            claude(extra),
            Line::Init {
                tools: vec!["mcp__exo__search_mail".to_owned(), "Bash".to_owned()],
                exo_connected: true,
            }
        );

        for servers in [
            r#"[{"name":"exo","status":"failed"}]"#,
            r#"[{"name":"exo","status":"pending"}]"#,
            r#"[{"name":"github","status":"connected"}]"#,
            "[]",
            "null",
        ] {
            let line = format!(
                r#"{{"type":"system","subtype":"init","tools":[],"mcp_servers":{servers}}}"#
            );
            assert_eq!(
                claude(line.as_bytes()),
                Line::Init {
                    tools: Vec::new(),
                    exo_connected: false,
                },
                "{servers}"
            );
        }

        // Tools that aren't listed as names can't pass for none.
        for (tools, read) in [("", "null"), (r#""tools":{},"#, "{}")] {
            let line = format!(r#"{{"type":"system","subtype":"init",{tools}"mcp_servers":[]}}"#);
            let Line::Init { tools, .. } = claude(line.as_bytes()) else {
                panic!("{line} isn't an init line");
            };
            assert_eq!(tools, [read]);
        }
        let Line::Init { tools, .. } =
            claude(br#"{"type":"system","subtype":"init","tools":["mcp__exo__search_mail",7]}"#)
        else {
            panic!("not an init line");
        };
        assert_eq!(tools, ["mcp__exo__search_mail", "7"]);
    }

    #[test]
    fn a_line_s_debug_leaves_its_words_out() {
        let shown = format!(
            "{:?} {:?} {:?}",
            Line::Text("Your plan renews Dec 14".to_owned()),
            Line::Result(Ok("Figma renews on Dec 14".to_owned())),
            Line::Init {
                tools: vec!["mcp__exo__search_mail".to_owned()],
                exo_connected: true,
            },
        );
        for word in ["renews", "Figma", "Dec", "search_mail"] {
            assert!(!shown.contains(word), "{word} in {shown}");
        }
        assert!(shown.contains("23 characters"), "{shown}");
    }
}
