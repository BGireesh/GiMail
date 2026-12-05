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

/// The most an Anthropic answer may be, in tokens. Its thinking counts towards this.
const MAX_TOKENS: u32 = 8192;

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
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(LIMIT)
        .build()
        .expect("the HTTP client starts")
}

/// Asks `provider` with `key` and returns its answer, trimmed. `model` replaces the provider's
/// default model. `client` must follow no redirects ([`client`] makes one).
///
/// # Errors
/// - [`AiError::NotSignedIn`] when the provider refuses the key (401 or 403), or the key can't be
///   one.
/// - [`AiError::TimedOut`] when the client's time limit passes.
/// - [`AiError::Failed`] for anything else: the service couldn't be reached, answered another
///   status, or answered something with no text in it. The reason never quotes the answer.
pub async fn ask(
    client: &reqwest::Client,
    endpoints: &Endpoints,
    provider: Provider,
    key: &str,
    model: Option<&str>,
    request: &Request,
) -> Result<String, AiError> {
    let choice = Choice::Key(provider);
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
        401 | 403 => return Err(AiError::NotSignedIn(choice)),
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
    answer(provider, &body).ok_or_else(|| failed(choice, NO_ANSWER))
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

/// The text in a provider's answer, trimmed. `None` when the body isn't the provider's JSON, has
/// no text, or has more than an answer may be.
fn answer(provider: Provider, body: &[u8]) -> Option<String> {
    let body: Value = serde_json::from_slice(body).ok()?;
    let text = match provider {
        // Messages: `content` is a list of blocks, and the answer is its `text` blocks.
        Provider::Anthropic => texts(body.get("content")?, "text"),
        // Responses: `output` is a list of items, and the answer is the `output_text` parts of
        // the items that have content.
        Provider::Openai => body
            .get("output")?
            .as_array()?
            .iter()
            .filter_map(|item| item.get("content"))
            .map(|content| texts(content, "output_text"))
            .collect(),
    };
    let text = text.trim();
    (!text.is_empty() && text.len() <= MAX_ANSWER).then(|| text.to_owned())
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
            Some("He and I go.")
        );
    }

    #[test]
    fn an_openai_answer_is_its_output_text() {
        let body = json!({
            "output": [
                { "type": "reasoning", "id": "rs", "summary": [] },
                { "type": "message", "role": "assistant", "content": [
                    { "type": "refusal", "refusal": "no" },
                    { "type": "output_text", "text": "He and I go.\n", "annotations": [] },
                ] },
                { "type": "message", "role": "assistant", "content": null },
            ],
        });
        assert_eq!(
            answer(Provider::Openai, body.to_string().as_bytes()).as_deref(),
            Some("He and I go.")
        );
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
                r#"{"content":"He and I go.","output":"He and I go."}"#,
                r#"{"content":[],"output":[]}"#,
                r#"{"content":[{"type":"text","text":"  "}],"output":[{"content":[{"type":"output_text","text":"\n"}]}]}"#,
                r#"{"content":[{"type":"text","text":7}],"output":[{"content":[{"type":"output_text"}]}]}"#,
                // The other provider's shape.
                r#"{"content":[{"type":"output_text","text":"He"}],"output":[{"content":[{"type":"text","text":"He"}]}]}"#,
            ] {
                assert_eq!(answer(provider, body.as_bytes()), None, "{body}");
            }
        }
    }

    #[test]
    fn an_answer_over_the_limit_is_no_answer() {
        let fits = json!({ "content": [{ "type": "text", "text": "a".repeat(MAX_ANSWER) }] });
        let answered = answer(Provider::Anthropic, fits.to_string().as_bytes());
        assert_eq!(answered.map(|text| text.len()), Some(MAX_ANSWER));
        let over = json!({ "content": [{ "type": "text", "text": "a".repeat(MAX_ANSWER + 1) }] });
        assert_eq!(
            answer(Provider::Anthropic, over.to_string().as_bytes()),
            None
        );
    }

    #[test]
    fn a_key_header_stays_out_of_debug() {
        let header = secret("Bearer sk-secret-0001").unwrap();
        assert!(!format!("{header:?}").contains("secret"));
        assert!(secret("sk-secret\n0001").is_none());
    }
}
