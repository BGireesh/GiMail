//! Stand-ins for the two AI services Exo can ask with an API key: Anthropic's Messages API under
//! `/ai/anthropic/` and OpenAI's Responses API under `/ai/openai/`, each at the provider's own
//! path and in its wire format.
//!
//! The answer repeats what was asked, `[anthropic] <system prompt> | <user text>`, so a test can
//! see that the two parts arrived apart. A word in the system prompt asks for something else:
//!
//! - `MOCK-403`, `MOCK-429` or `MOCK-500`: that status, with the provider's error body.
//! - `MOCK-GARBLED`: a 200 that isn't JSON.
//! - `MOCK-CUTOFF`: a 200 with the first half of the answer, stopped at the token limit as each
//!   provider says it (`stop_reason: "max_tokens"`, `status: "incomplete"`).
//! - `MOCK-REFUSAL`: a 200 with the first half of the answer and the provider's refusal
//!   (`stop_reason: "refusal"`, a `refusal` content part).
//! - `MOCK-HUGE`: a 200 with the whole answer and three megabytes of padding beside it.
//! - `MOCK-SLOW`: the usual answer, two seconds late.
//!
//! `/ai/redirect` sends the caller on to the Messages path, and `/__mock/ai/requests` says what
//! arrived where.

use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use serde::Serialize;
use serde_json::{Value, json};

/// The only key the mock's Anthropic accepts.
const ANTHROPIC_KEY: &str = "mock-anthropic-key";
/// The only key the mock's OpenAI accepts.
const OPENAI_KEY: &str = "mock-openai-key";

/// Where `/ai/redirect` sends its caller.
const MESSAGES: &str = "/ai/anthropic/v1/messages";

/// How late a `MOCK-SLOW` answer is.
const SLOW: Duration = Duration::from_secs(2);

/// How much padding a `MOCK-HUGE` answer carries, in bytes.
const HUGE: usize = 3 << 20;

/// What has arrived, as `/__mock/ai/requests` reports it.
#[derive(Debug, Default, Clone, Serialize)]
struct Seen {
    /// Requests to the Messages path, refused ones included.
    anthropic: u64,
    /// Requests to the Responses path, refused ones included.
    openai: u64,
    /// Requests to `/ai/redirect`.
    redirect: u64,
    /// The model each answered request named, oldest first.
    models: Vec<String>,
}

type Shared = State<Arc<Mutex<Seen>>>;

fn lock(seen: &Mutex<Seen>) -> MutexGuard<'_, Seen> {
    seen.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The AI stand-ins, with a count of their own. They take no Google or Microsoft token.
pub fn router() -> Router {
    Router::new()
        .route(MESSAGES, post(messages))
        .route("/ai/openai/v1/responses", post(responses))
        .route("/ai/redirect", post(redirect))
        .route("/__mock/ai/requests", get(requests))
        .with_state(Arc::new(Mutex::new(Seen::default())))
}

async fn requests(State(seen): Shared) -> axum::Json<Seen> {
    axum::Json(lock(&seen).clone())
}

/// A 307, which keeps the method and body, so a client that followed it would hand its key on.
async fn redirect(State(seen): Shared) -> Response {
    lock(&seen).redirect += 1;
    (
        StatusCode::TEMPORARY_REDIRECT,
        [(header::LOCATION, MESSAGES)],
    )
        .into_response()
}

/// Anthropic's `POST /v1/messages`.
async fn messages(State(seen): Shared, headers: HeaderMap, body: Bytes) -> Response {
    lock(&seen).anthropic += 1;
    let fail = |status: StatusCode, kind: &str, message: &str| {
        let error = json!({ "type": kind, "message": message });
        (
            status,
            axum::Json(json!({ "type": "error", "error": error })),
        )
            .into_response()
    };
    let key = headers.get("x-api-key").and_then(|key| key.to_str().ok());
    if key != Some(ANTHROPIC_KEY) {
        return fail(
            StatusCode::UNAUTHORIZED,
            "authentication_error",
            "invalid x-api-key",
        );
    }
    let invalid = |message: &str| fail(StatusCode::BAD_REQUEST, "invalid_request_error", message);
    if !headers.contains_key("anthropic-version") {
        return invalid("anthropic-version: header is required");
    }
    let Ok(body) = serde_json::from_slice::<Value>(&body) else {
        return invalid("The request body is not valid JSON");
    };
    let Some(model) = body["model"].as_str().filter(|model| !model.is_empty()) else {
        return invalid("model: Field required");
    };
    if !body["max_tokens"].is_u64() {
        return invalid("max_tokens: Field required");
    }
    let Some(text) = body["messages"]
        .as_array()
        .and_then(|messages| messages.iter().find(|message| message["role"] == "user"))
        .and_then(|message| first_text(&message["content"]))
    else {
        return invalid("messages: at least one message is required");
    };
    let system = body["system"].as_str().unwrap_or_default();
    let scripted = scripted(system);
    let whole = format!("[anthropic] {system} | {text}");
    // How the answer ends, what of it is there, and what else the body carries.
    let (stop_reason, text, extra) = match scripted {
        Some(Scripted::Garbled) => return garbled(),
        Some(Scripted::Forbidden) => {
            return fail(
                StatusCode::FORBIDDEN,
                "permission_error",
                "Your API key does not have permission to use the specified resource.",
            );
        }
        Some(Scripted::TooMany) => {
            return fail(
                StatusCode::TOO_MANY_REQUESTS,
                "rate_limit_error",
                "This request would exceed your organization's rate limit",
            );
        }
        Some(Scripted::Broken) => {
            return fail(
                StatusCode::INTERNAL_SERVER_ERROR,
                "api_error",
                "Internal server error",
            );
        }
        Some(Scripted::CutOff) => ("max_tokens", half(&whole), json!({})),
        Some(Scripted::Refusal) => (
            "refusal",
            half(&whole),
            json!({ "stop_details": {
                "type": "refusal",
                "category": null,
                "explanation": "The mock was asked to refuse.",
            } }),
        ),
        Some(Scripted::Huge) => ("end_turn", whole, json!({ "padding": "x".repeat(HUGE) })),
        Some(Scripted::Slow) => {
            tokio::time::sleep(SLOW).await;
            ("end_turn", whole, json!({}))
        }
        None => ("end_turn", whole, json!({})),
    };
    lock(&seen).models.push(model.to_owned());
    // A thinking block comes first, as it does from a model that thinks.
    let mut answer = json!({
        "id": "msg_mock",
        "type": "message",
        "role": "assistant",
        "model": model,
        "content": [
            { "type": "thinking", "thinking": "", "signature": "mock" },
            { "type": "text", "text": text },
        ],
        "stop_reason": stop_reason,
        "stop_sequence": null,
        "usage": { "input_tokens": 1, "output_tokens": 1 },
    });
    merge(&mut answer, extra);
    axum::Json(answer).into_response()
}

/// OpenAI's `POST /v1/responses`.
async fn responses(State(seen): Shared, headers: HeaderMap, body: Bytes) -> Response {
    lock(&seen).openai += 1;
    let fail = |status: StatusCode, kind: &str, code: Option<&str>, message: &str| {
        let error = json!({ "message": message, "type": kind, "param": null, "code": code });
        (status, axum::Json(json!({ "error": error }))).into_response()
    };
    if crate::oauth::bearer(&headers) != Some(OPENAI_KEY) {
        return fail(
            StatusCode::UNAUTHORIZED,
            "invalid_request_error",
            Some("invalid_api_key"),
            "Incorrect API key provided.",
        );
    }
    let invalid = |message: &str| {
        fail(
            StatusCode::BAD_REQUEST,
            "invalid_request_error",
            None,
            message,
        )
    };
    let Ok(body) = serde_json::from_slice::<Value>(&body) else {
        return invalid("We could not parse the JSON body of your request.");
    };
    let Some(model) = body["model"].as_str().filter(|model| !model.is_empty()) else {
        return invalid("Missing required parameter: 'model'.");
    };
    let Some(text) = body["input"].as_str() else {
        return invalid("Missing required parameter: 'input'.");
    };
    let instructions = body["instructions"].as_str().unwrap_or_default();
    let scripted = scripted(instructions);
    let whole = format!("[openai] {instructions} | {text}");
    let said = |text: String| json!({ "type": "output_text", "text": text, "annotations": [] });
    // How the response ends, the parts of its message, and what else the body carries.
    let (status, content, extra) = match scripted {
        Some(Scripted::Garbled) => return garbled(),
        Some(Scripted::Forbidden) => {
            return fail(
                StatusCode::FORBIDDEN,
                "request_forbidden",
                Some("unsupported_country_region_territory"),
                "Country, region, or territory not supported",
            );
        }
        Some(Scripted::TooMany) => {
            return fail(
                StatusCode::TOO_MANY_REQUESTS,
                "requests",
                Some("rate_limit_exceeded"),
                "Rate limit reached.",
            );
        }
        Some(Scripted::Broken) => {
            return fail(
                StatusCode::INTERNAL_SERVER_ERROR,
                "server_error",
                None,
                "The server had an error while processing your request.",
            );
        }
        Some(Scripted::CutOff) => (
            "incomplete",
            vec![said(half(&whole))],
            json!({ "incomplete_details": { "reason": "max_output_tokens" } }),
        ),
        // A refusal comes in a response that completed.
        Some(Scripted::Refusal) => (
            "completed",
            vec![
                said(half(&whole)),
                json!({ "type": "refusal", "refusal": "The mock was asked to refuse." }),
            ],
            json!({}),
        ),
        Some(Scripted::Huge) => (
            "completed",
            vec![said(whole)],
            json!({ "padding": "x".repeat(HUGE) }),
        ),
        Some(Scripted::Slow) => {
            tokio::time::sleep(SLOW).await;
            ("completed", vec![said(whole)], json!({}))
        }
        None => ("completed", vec![said(whole)], json!({})),
    };
    lock(&seen).models.push(model.to_owned());
    // A reasoning item comes first, as it does from a model that reasons.
    let mut answer = json!({
        "id": "resp_mock",
        "object": "response",
        "status": status,
        "model": model,
        "output": [
            { "type": "reasoning", "id": "rs_mock", "summary": [] },
            {
                "type": "message",
                "id": "msg_mock",
                "status": status,
                "role": "assistant",
                "content": content,
            },
        ],
        "usage": { "input_tokens": 1, "output_tokens": 1, "total_tokens": 2 },
    });
    merge(&mut answer, extra);
    axum::Json(answer).into_response()
}

/// What a system prompt can ask the mock to answer with in place of the usual answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Scripted {
    /// A 403.
    Forbidden,
    /// A 429.
    TooMany,
    /// A 500.
    Broken,
    /// A 200 that isn't JSON.
    Garbled,
    /// A 200 with half the answer, stopped at the token limit.
    CutOff,
    /// A 200 with half the answer and a refusal.
    Refusal,
    /// A 200 with the answer and megabytes of padding.
    Huge,
    /// The usual answer, late.
    Slow,
}

/// The words that script an answer, and what each asks for.
const SCRIPTS: [(&str, Scripted); 8] = [
    ("MOCK-403", Scripted::Forbidden),
    ("MOCK-429", Scripted::TooMany),
    ("MOCK-500", Scripted::Broken),
    ("MOCK-GARBLED", Scripted::Garbled),
    ("MOCK-CUTOFF", Scripted::CutOff),
    ("MOCK-REFUSAL", Scripted::Refusal),
    ("MOCK-HUGE", Scripted::Huge),
    ("MOCK-SLOW", Scripted::Slow),
];

fn scripted(system: &str) -> Option<Scripted> {
    SCRIPTS
        .into_iter()
        .find(|(word, _)| system.contains(word))
        .map(|(_, scripted)| scripted)
}

/// The first half of `text`, by characters.
fn half(text: &str) -> String {
    text.chars().take(text.chars().count() / 2).collect()
}

/// Adds the fields of `extra`, a JSON object, to `answer`, another.
fn merge(answer: &mut Value, extra: Value) {
    if let (Value::Object(answer), Value::Object(extra)) = (answer, extra) {
        answer.extend(extra);
    }
}

fn garbled() -> Response {
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "application/json")],
        "not json",
    )
        .into_response()
}

/// A message's text: all of it when the content is a string, else its first text block.
fn first_text(content: &Value) -> Option<&str> {
    match content {
        Value::String(text) => Some(text),
        Value::Array(blocks) => blocks
            .iter()
            .find(|block| block["type"] == "text")
            .and_then(|block| block["text"].as_str()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use axum::body::{Body, to_bytes};
    use axum::http::Request;
    use tower::ServiceExt;

    use super::*;

    async fn send(router: &Router, request: Request<Body>) -> (u16, String) {
        let response = router.clone().oneshot(request).await.unwrap();
        let status = response.status().as_u16();
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        (status, String::from_utf8(body.to_vec()).unwrap())
    }

    fn ask(path: &str, key: (&str, &str), body: &Value) -> Request<Body> {
        Request::post(path)
            .header(key.0, key.1)
            .header("anthropic-version", "2026-10-21")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .unwrap()
    }

    #[tokio::test]
    async fn each_stand_in_wants_its_key_and_repeats_what_was_asked() {
        // Mounted as the whole mock mounts it.
        let router = crate::router(&crate::Config::default());
        let messages = json!({
            "model": "claude-mock",
            "max_tokens": 64,
            "system": "Fix grammar",
            "messages": [{ "role": "user", "content": "dear maya" }],
        });
        let responses = json!({
            "model": "gpt-mock",
            "instructions": "Fix grammar",
            "input": "dear maya",
        });

        let (status, _) = send(&router, ask(MESSAGES, ("x-api-key", "wrong"), &messages)).await;
        assert_eq!(status, 401);
        // The other provider's key is no key.
        let bearer = format!("Bearer {ANTHROPIC_KEY}");
        let wrong = ask(
            "/ai/openai/v1/responses",
            ("authorization", bearer.as_str()),
            &responses,
        );
        assert_eq!(send(&router, wrong).await.0, 401);

        let (status, body) = send(
            &router,
            ask(MESSAGES, ("x-api-key", ANTHROPIC_KEY), &messages),
        )
        .await;
        assert_eq!(status, 200, "{body}");
        let body: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(
            body["content"][1]["text"],
            "[anthropic] Fix grammar | dear maya"
        );

        let bearer = format!("Bearer {OPENAI_KEY}");
        let (status, body) = send(
            &router,
            ask(
                "/ai/openai/v1/responses",
                ("authorization", bearer.as_str()),
                &responses,
            ),
        )
        .await;
        assert_eq!(status, 200, "{body}");
        let body: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(
            body["output"][1]["content"][0]["text"],
            "[openai] Fix grammar | dear maya"
        );

        let seen = Request::get("/__mock/ai/requests")
            .body(Body::empty())
            .unwrap();
        let (_, seen) = send(&router, seen).await;
        let seen: Value = serde_json::from_str(&seen).unwrap();
        assert_eq!(seen["anthropic"], 2);
        assert_eq!(seen["openai"], 2);
        assert_eq!(seen["redirect"], 0);
        assert_eq!(seen["models"], json!(["claude-mock", "gpt-mock"]));
    }

    #[tokio::test]
    async fn a_scripted_system_prompt_gets_its_status() {
        let router = router();
        for (word, wanted) in [
            ("MOCK-403", 403),
            ("MOCK-429", 429),
            ("MOCK-500", 500),
            ("MOCK-GARBLED", 200),
        ] {
            let messages = json!({
                "model": "claude-mock",
                "max_tokens": 64,
                "system": format!("Fix grammar {word}"),
                "messages": [{ "role": "user", "content": [{ "type": "text", "text": "hi" }] }],
            });
            let (status, body) = send(
                &router,
                ask(MESSAGES, ("x-api-key", ANTHROPIC_KEY), &messages),
            )
            .await;
            assert_eq!(status, wanted, "{word}");
            assert_eq!(body == "not json", word == "MOCK-GARBLED", "{word}");
        }
    }

    #[tokio::test]
    async fn the_redirect_points_at_the_messages_path() {
        let router = router();
        let request = Request::post("/ai/redirect").body(Body::empty()).unwrap();
        let response = router.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::TEMPORARY_REDIRECT);
        assert_eq!(response.headers()[header::LOCATION], MESSAGES);
    }

    /// Asks both stand-ins with `word` in the system prompt and returns their 200 answers.
    async fn scripted_answers(word: &str) -> (Value, Value) {
        let router = router();
        let messages = json!({
            "model": "claude-mock",
            "max_tokens": 64,
            "system": format!("Fix grammar {word}"),
            "messages": [{ "role": "user", "content": "dear maya" }],
        });
        let (status, anthropic) = send(
            &router,
            ask(MESSAGES, ("x-api-key", ANTHROPIC_KEY), &messages),
        )
        .await;
        assert_eq!(status, 200, "{word}");
        let responses = json!({
            "model": "gpt-mock",
            "instructions": format!("Fix grammar {word}"),
            "input": "dear maya",
        });
        let bearer = format!("Bearer {OPENAI_KEY}");
        let (status, openai) = send(
            &router,
            ask(
                "/ai/openai/v1/responses",
                ("authorization", bearer.as_str()),
                &responses,
            ),
        )
        .await;
        assert_eq!(status, 200, "{word}");
        (
            serde_json::from_str(&anthropic).unwrap(),
            serde_json::from_str(&openai).unwrap(),
        )
    }

    #[tokio::test]
    async fn a_cut_off_answer_is_half_the_text_and_says_so() {
        let (anthropic, openai) = scripted_answers("MOCK-CUTOFF").await;
        assert_eq!(anthropic["stop_reason"], "max_tokens");
        assert_eq!(anthropic["content"][1]["text"], "[anthropic] Fix grammar");
        assert_eq!(openai["status"], "incomplete");
        assert_eq!(openai["incomplete_details"]["reason"], "max_output_tokens");
        assert_eq!(openai["output"][1]["status"], "incomplete");
        assert_eq!(
            openai["output"][1]["content"][0]["text"],
            "[openai] Fix grammar M"
        );
    }

    #[tokio::test]
    async fn a_refusal_is_in_each_provider_s_own_shape() {
        let (anthropic, openai) = scripted_answers("MOCK-REFUSAL").await;
        assert_eq!(anthropic["stop_reason"], "refusal");
        assert_eq!(anthropic["stop_details"]["type"], "refusal");
        assert_eq!(anthropic["content"][1]["text"], "[anthropic] Fix grammar ");
        assert_eq!(openai["status"], "completed");
        let content = &openai["output"][1]["content"];
        assert_eq!(content[0]["type"], "output_text");
        assert_eq!(content[1]["type"], "refusal");
        assert!(content[1]["refusal"].is_string());
    }

    #[tokio::test]
    async fn a_huge_answer_is_whole_with_padding_beside_it() {
        let (anthropic, openai) = scripted_answers("MOCK-HUGE").await;
        assert_eq!(anthropic["stop_reason"], "end_turn");
        assert_eq!(
            anthropic["content"][1]["text"],
            "[anthropic] Fix grammar MOCK-HUGE | dear maya"
        );
        assert_eq!(openai["status"], "completed");
        for answer in [anthropic, openai] {
            assert_eq!(answer["padding"].as_str().map(str::len), Some(HUGE));
        }
    }
}
