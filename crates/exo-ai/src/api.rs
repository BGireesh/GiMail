//! Asking a provider directly with an API key.
//!
//! One HTTPS request to the provider's own address, with the instructions as the system prompt and
//! the text as the user's message. The key goes in a header to that address and nowhere else: the
//! client follows no redirects. Nothing a provider answers ends up in an error or the log.

use std::time::Duration;

use reqwest::header::{AUTHORIZATION, HeaderValue};
use serde_json::{Value, json};
use url::Url;

use crate::run::MAX_ANSWER;
use crate::tools::NO_ANSWER;
use crate::{AiError, Choice, Provider, Request};

/// Anthropic's mid-priced model, from the model table of Anthropic's `claude-api` reference
/// (cached 2026-11-03), read 2026-12-05.
pub const ANTHROPIC_MODEL: &str = "claude-sonnet-5-5";

/// OpenAI's mid-priced model ("to balance intelligence and cost"), from the model list at
/// <https://developers.openai.com/api/docs/models>, read 2026-12-05.
pub const OPENAI_MODEL: &str = "gpt-6.2-sol";

/// The version of Anthropic's API the request is written for.
const ANTHROPIC_VERSION: &str = "2026-10-21";

/// The most an Anthropic answer may be, in tokens. Its thinking counts towards this. An answer
/// that needs more is cut off, and is then a failure, not an answer.
const MAX_TOKENS: u32 = 16_000;

/// The reason shown when the service stopped before the answer was whole.
pub const CUT_OFF: &str = "the answer was cut off";

/// The reason shown when the service refused the request.
pub const DECLINED: &str = "the service declined to answer";

/// How long a request gets, start to finish.
const LIMIT: Duration = Duration::from_secs(90);

/// The largest answer body read: the longest answer plus room for the JSON around it.
const MAX_BODY: usize = 2 * MAX_ANSWER;

/// Where each provider is asked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoints {
    /// Anthropic's Messages API.
    pub anthropic: Url,
    /// OpenAI's Responses API.
    pub openai: Url,
}

impl Endpoints {
    /// The providers' own addresses.
    pub fn real() -> Self {
        Self {
            anthropic: Url::parse("https://api.anthropic.com/v1/messages").expect("a fixed URL"),
            openai: Url::parse("https://api.openai.com/v1/responses").expect("a fixed URL"),
        }
    }

    /// The stand-ins `mock-servers` serves under `origin`, such as `http://127.0.0.1:52011`.
    ///
    /// # Panics
    /// When `origin` isn't the start of a URL.
    pub fn mock(origin: &str) -> Self {
        let origin = origin.trim_end_matches('/');
        let at = |path: &str| Url::parse(&format!("{origin}{path}")).expect("a mock origin");
        Self {
            anthropic: at("/ai/anthropic/v1/messages"),
            openai: at("/ai/openai/v1/responses"),
        }
    }
}

/// A client for [`ask`]: it follows no redirects, so a key is never sent on to another address,
/// and gives a request 90 seconds.
///
/// # Panics
/// When the TLS backend can't start.
pub fn client() -> reqwest::Client {
    client_with(LIMIT)
}

/// [`client`], giving a request `limit` in place of 90 seconds.
///
/// # Panics
/// When the TLS backend can't start.
pub fn client_with(limit: Duration) -> reqwest::Client {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(limit)
        .build()
        .expect("the HTTP client starts")
}

/// Asks `provider` with `key` and returns its answer, trimmed. `model` replaces the provider's
/// default model, unless it is blank. `client` must follow no redirects ([`client`] makes one).
///
/// Only an answer the service says it finished is returned. One it cut off or refused is a
/// failure, and the part that did arrive is dropped.
///
/// # Errors
/// - [`AiError::NotSignedIn`] when the provider refuses the key (401), or the key can't be one.
/// - [`AiError::TimedOut`] when the client's time limit passes.
/// - [`AiError::Failed`] for anything else: the service couldn't be reached, answered another
///   status (403 among them: a key that is known and not allowed something isn't a wrong key),
///   cut its answer off, declined, or answered something with no text in it. The reason never
///   quotes the answer.
pub async fn ask(
    client: &reqwest::Client,
    endpoints: &Endpoints,
    provider: Provider,
    key: &str,
    model: Option<&str>,
    request: &Request,
) -> Result<String, AiError> {
    let choice = Choice::Key(provider);
    let model = model.filter(|model| !model.trim().is_empty());
    let sending = match provider {
        Provider::Anthropic => {
            let key = secret(key).ok_or(AiError::NotSignedIn(choice))?;
            client
                .post(endpoints.anthropic.clone())
                .header("x-api-key", key)
                .header("anthropic-version", ANTHROPIC_VERSION)
                .json(&json!({
                    "model": model.unwrap_or(ANTHROPIC_MODEL),
                    "max_tokens": MAX_TOKENS,
                    "system": request.instructions,
                    "messages": [{ "role": "user", "content": request.text }],
                }))
        }
        Provider::Openai => {
            let key = secret(&format!("Bearer {key}")).ok_or(AiError::NotSignedIn(choice))?;
            client
                .post(endpoints.openai.clone())
                .header(AUTHORIZATION, key)
                .json(&json!({
                    "model": model.unwrap_or(OPENAI_MODEL),
                    "instructions": request.instructions,
                    "input": request.text,
                    // OpenAI keeps what it is sent for later reading unless told not to.
                    "store": false,
                }))
        }
    };
    let mut response = sending
        .send()
        .await
        .map_err(|error| unanswered(choice, &error))?;

    let status = response.status();
    match status.as_u16() {
        401 => return Err(AiError::NotSignedIn(choice)),
        429 => return Err(failed(choice, "too many requests (429)")),
        code if !status.is_success() => {
            return Err(failed(choice, &format!("the service answered {code}")));
        }
        _ => {}
    }

    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| unanswered(choice, &error))?
    {
        if body.len() + chunk.len() > MAX_BODY {
            return Err(failed(choice, NO_ANSWER));
        }
        body.extend_from_slice(&chunk);
    }
    answer(provider, &body).map_err(|why| failed(choice, why))
}

/// `value` as a header that `Debug` won't print. `None` when it can't be a header at all.
fn secret(value: &str) -> Option<HeaderValue> {
    let mut header = HeaderValue::from_str(value).ok()?;
    header.set_sensitive(true);
    Some(header)
}

fn failed(choice: Choice, why: &str) -> AiError {
    AiError::Failed(choice, why.to_owned())
}

/// The error for a request that got no whole answer. What `error` says is left out: it can name
/// addresses, and nothing of it helps the user.
fn unanswered(choice: Choice, error: &reqwest::Error) -> AiError {
    if error.is_timeout() {
        AiError::TimedOut(choice)
    } else {
        failed(choice, "couldn't reach the service")
    }
}

/// The text in a provider's answer, trimmed, when the provider says the answer is whole.
/// Otherwise the reason for the user: [`CUT_OFF`] when it stopped at a limit, [`DECLINED`] when
/// it refused, and [`NO_ANSWER`] when the body isn't the provider's JSON, ended any other way,
/// has no text, or has more than an answer may be.
fn answer(provider: Provider, body: &[u8]) -> Result<String, &'static str> {
    let body: Value = serde_json::from_slice(body).map_err(|_| NO_ANSWER)?;
    let text = match provider {
        // Messages: `stop_reason` says how the answer ended, `content` is a list of blocks, and
        // the answer is its `text` blocks.
        Provider::Anthropic => {
            match body.get("stop_reason").and_then(Value::as_str) {
                Some("end_turn" | "stop_sequence") => {}
                Some("max_tokens") => return Err(CUT_OFF),
                Some("refusal") => return Err(DECLINED),
                // A stop to use a tool or to be asked again, or one Exo doesn't know.
                _ => return Err(NO_ANSWER),
            }
            texts(body.get("content").ok_or(NO_ANSWER)?, "text")
        }
        // Responses: `status` says how the answer ended, `output` is a list of items, and the
        // answer is the `output_text` parts of the items that have content. A `refusal` part
        // means the model declined, even in a response that completed.
        Provider::Openai => {
            let contents: Vec<&Value> = body
                .get("output")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|item| item.get("content"))
                .collect();
            let refused = contents.iter().any(|content| {
                let mut parts = content.as_array().into_iter().flatten();
                parts.any(|part| part.get("type").and_then(Value::as_str) == Some("refusal"))
            });
            if refused {
                return Err(DECLINED);
            }
            match body.get("status").and_then(Value::as_str) {
                Some("completed") => {}
                Some("incomplete") => return Err(CUT_OFF),
                _ => return Err(NO_ANSWER),
            }
            contents
                .into_iter()
                .map(|content| texts(content, "output_text"))
                .collect()
        }
    };
    let text = text.trim();
    if text.is_empty() || text.len() > MAX_ANSWER {
        return Err(NO_ANSWER);
    }
    Ok(text.to_owned())
}

/// The `text` of every block of `kind` in `blocks`, joined. Empty when `blocks` isn't a list.
fn texts(blocks: &Value, kind: &str) -> String {
    blocks
        .as_array()
        .into_iter()
        .flatten()
        .filter(|block| block.get("type").and_then(Value::as_str) == Some(kind))
        .filter_map(|block| block.get("text").and_then(Value::as_str))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_real_addresses_are_the_providers_own() {
        let real = Endpoints::real();
        assert_eq!(
            real.anthropic.as_str(),
            "https://api.anthropic.com/v1/messages"
        );
        assert_eq!(real.openai.as_str(), "https://api.openai.com/v1/responses");
    }

    #[test]
    fn a_mock_origin_may_end_in_a_slash() {
        let mock = Endpoints::mock("http://127.0.0.1:52011/");
        assert_eq!(mock, Endpoints::mock("http://127.0.0.1:52011"));
        assert_eq!(
            mock.anthropic.as_str(),
            "http://127.0.0.1:52011/ai/anthropic/v1/messages"
        );
        assert_eq!(
            mock.openai.as_str(),
            "http://127.0.0.1:52011/ai/openai/v1/responses"
        );
    }

    #[test]
    fn an_anthropic_answer_is_its_text_blocks() {
        let body = json!({
            "content": [
                { "type": "thinking", "thinking": "", "signature": "x" },
                { "type": "text", "text": " He and I" },
                { "type": "tool_use", "id": "t", "name": "n", "input": { "text": "no" } },
                { "type": "text", "text": " go. \n" },
            ],
            "stop_reason": "end_turn",
        });
        assert_eq!(
            answer(Provider::Anthropic, body.to_string().as_bytes()).as_deref(),
            Ok("He and I go.")
        );
    }

    #[test]
    fn an_anthropic_answer_counts_only_when_it_ended_on_its_own() {
        let ended = |stop_reason: Value| {
            let body = json!({
                "content": [{ "type": "text", "text": "He and I g" }],
                "stop_reason": stop_reason,
            });
            answer(Provider::Anthropic, body.to_string().as_bytes())
        };
        assert_eq!(ended(json!("end_turn")).as_deref(), Ok("He and I g"));
        assert_eq!(ended(json!("stop_sequence")).as_deref(), Ok("He and I g"));
        assert_eq!(ended(json!("max_tokens")), Err(CUT_OFF));
        assert_eq!(ended(json!("refusal")), Err(DECLINED));
        for other in [
            json!("tool_use"),
            json!("pause_turn"),
            json!("model_context_window_exceeded"),
            json!("something new"),
            json!(null),
            json!(7),
        ] {
            assert_eq!(ended(other.clone()), Err(NO_ANSWER), "{other}");
        }
        // No `stop_reason` at all.
        let body = json!({ "content": [{ "type": "text", "text": "He and I g" }] });
        assert_eq!(
            answer(Provider::Anthropic, body.to_string().as_bytes()),
            Err(NO_ANSWER)
        );
    }

    #[test]
    fn an_openai_answer_is_its_output_text() {
        let body = json!({
            "status": "completed",
            "output": [
                { "type": "reasoning", "id": "rs", "summary": [] },
                { "type": "message", "role": "assistant", "content": [
                    { "type": "output_text", "text": "He and I ", "annotations": [] },
                    { "type": "output_text", "text": "go.\n", "annotations": [] },
                ] },
                { "type": "message", "role": "assistant", "content": null },
            ],
        });
        assert_eq!(
            answer(Provider::Openai, body.to_string().as_bytes()).as_deref(),
            Ok("He and I go.")
        );
    }

    #[test]
    fn an_openai_answer_counts_only_when_it_completed() {
        let ended = |status: Value| {
            let body = json!({
                "status": status,
                "output": [{ "type": "message", "role": "assistant", "content": [
                    { "type": "output_text", "text": "He and I g", "annotations": [] },
                ] }],
            });
            answer(Provider::Openai, body.to_string().as_bytes())
        };
        assert_eq!(ended(json!("completed")).as_deref(), Ok("He and I g"));
        assert_eq!(ended(json!("incomplete")), Err(CUT_OFF));
        for other in [
            json!("failed"),
            json!("in_progress"),
            json!("cancelled"),
            json!("queued"),
            json!(null),
        ] {
            assert_eq!(ended(other.clone()), Err(NO_ANSWER), "{other}");
        }
        // No `status` at all.
        let body = json!({
            "output": [{ "content": [{ "type": "output_text", "text": "He and I g" }] }],
        });
        assert_eq!(
            answer(Provider::Openai, body.to_string().as_bytes()),
            Err(NO_ANSWER)
        );
    }

    #[test]
    fn an_openai_refusal_is_declined_whatever_else_is_there() {
        for status in ["completed", "incomplete"] {
            let body = json!({
                "status": status,
                "output": [
                    { "type": "reasoning", "id": "rs", "summary": [] },
                    { "type": "message", "role": "assistant", "content": [
                        { "type": "output_text", "text": "He and I go.\n", "annotations": [] },
                    ] },
                    { "type": "message", "role": "assistant", "content": [
                        { "type": "refusal", "refusal": "no" },
                    ] },
                ],
            });
            assert_eq!(
                answer(Provider::Openai, body.to_string().as_bytes()),
                Err(DECLINED),
                "{status}"
            );
        }
    }

    #[test]
    fn an_answer_of_another_shape_is_no_answer() {
        for provider in Provider::ALL {
            for body in [
                "not json",
                "",
                "[]",
                "\"He and I go.\"",
                "{}",
                r#"{"stop_reason":"end_turn","status":"completed"}"#,
                r#"{"stop_reason":"end_turn","status":"completed","content":"He and I go.","output":"He and I go."}"#,
                r#"{"stop_reason":"end_turn","status":"completed","content":[],"output":[]}"#,
                r#"{"stop_reason":"end_turn","status":"completed","content":[{"type":"text","text":"  "}],"output":[{"content":[{"type":"output_text","text":"\n"}]}]}"#,
                r#"{"stop_reason":"end_turn","status":"completed","content":[{"type":"text","text":7}],"output":[{"content":[{"type":"output_text"}]}]}"#,
                // The other provider's shape.
                r#"{"stop_reason":"end_turn","status":"completed","content":[{"type":"output_text","text":"He"}],"output":[{"content":[{"type":"text","text":"He"}]}]}"#,
            ] {
                assert_eq!(answer(provider, body.as_bytes()), Err(NO_ANSWER), "{body}");
            }
        }
    }

    #[test]
    fn an_answer_over_the_limit_is_no_answer() {
        let whole = |text: String| {
            let body = json!({
                "content": [{ "type": "text", "text": text }],
                "stop_reason": "end_turn",
            });
            answer(Provider::Anthropic, body.to_string().as_bytes())
        };
        let answered = whole("a".repeat(MAX_ANSWER));
        assert_eq!(answered.map(|text| text.len()), Ok(MAX_ANSWER));
        assert_eq!(whole("a".repeat(MAX_ANSWER + 1)), Err(NO_ANSWER));
    }

    #[test]
    fn a_key_header_stays_out_of_debug() {
        let header = secret("Bearer sk-secret-0001").unwrap();
        assert!(!format!("{header:?}").contains("secret"));
        assert!(secret("sk-secret\n0001").is_none());
    }
}
