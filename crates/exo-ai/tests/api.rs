//! The API-key path against `mock-servers`' stand-ins for Anthropic and OpenAI.

use std::time::{Duration, Instant};

use exo_ai::api::{self, Endpoints};
use exo_ai::tools::NO_ANSWER;
use exo_ai::{AiError, Choice, Provider, Request};
use mock_servers::{Config, MockServer};

/// The key the mock accepts for `provider`.
fn key(provider: Provider) -> &'static str {
    match provider {
        Provider::Anthropic => "mock-anthropic-key",
        Provider::Openai => "mock-openai-key",
    }
}

fn request(instructions: &str) -> Request {
    Request {
        instructions: instructions.into(),
        text: "dear maya".into(),
    }
}

async fn start() -> (MockServer, Endpoints) {
    let server = MockServer::start(Config::default()).await.unwrap();
    let endpoints = Endpoints::mock(server.url().as_str());
    (server, endpoints)
}

/// What the mock says has arrived: `anthropic`, `openai`, `redirect` and `models`.
async fn seen(server: &MockServer) -> serde_json::Value {
    let url = server.url().join("__mock/ai/requests").unwrap();
    let response = api::client().get(url).send().await.unwrap();
    response.json().await.unwrap()
}

async fn ask(endpoints: &Endpoints, provider: Provider, instructions: &str) -> AiError {
    let asked = api::ask(
        &api::client(),
        endpoints,
        provider,
        key(provider),
        None,
        &request(instructions),
    )
    .await;
    asked.expect_err("the mock was told to fail")
}

#[tokio::test]
async fn each_provider_gets_the_instructions_and_the_text_apart() {
    let (server, endpoints) = start().await;
    let client = api::client();
    for (provider, wanted) in [
        (Provider::Anthropic, "[anthropic] Fix grammar | dear maya"),
        (Provider::Openai, "[openai] Fix grammar | dear maya"),
    ] {
        let answer = api::ask(
            &client,
            &endpoints,
            provider,
            key(provider),
            None,
            &request("Fix grammar"),
        )
        .await;
        assert_eq!(answer.as_deref(), Ok(wanted));
    }
    assert_eq!(
        seen(&server).await["models"],
        serde_json::json!([api::ANTHROPIC_MODEL, api::OPENAI_MODEL])
    );
}

#[tokio::test]
async fn a_model_that_is_named_replaces_the_default() {
    let (server, endpoints) = start().await;
    let client = api::client();
    for provider in Provider::ALL {
        let answer = api::ask(
            &client,
            &endpoints,
            provider,
            key(provider),
            Some("another-model"),
            &request("Fix grammar"),
        )
        .await;
        assert!(answer.is_ok(), "{answer:?}");
    }
    assert_eq!(
        seen(&server).await["models"],
        serde_json::json!(["another-model", "another-model"])
    );
}

#[tokio::test]
async fn a_blank_model_name_means_the_default_model() {
    let (server, endpoints) = start().await;
    let client = api::client();
    for provider in Provider::ALL {
        for blank in ["", " \t\n"] {
            let answer = api::ask(
                &client,
                &endpoints,
                provider,
                key(provider),
                Some(blank),
                &request("Fix grammar"),
            )
            .await;
            assert!(answer.is_ok(), "{blank:?}: {answer:?}");
        }
    }
    assert_eq!(
        seen(&server).await["models"],
        serde_json::json!([
            api::ANTHROPIC_MODEL,
            api::ANTHROPIC_MODEL,
            api::OPENAI_MODEL,
            api::OPENAI_MODEL
        ])
    );
}

#[tokio::test]
async fn a_refused_key_is_not_signed_in() {
    let (server, endpoints) = start().await;
    let client = api::client();
    for provider in Provider::ALL {
        // A wrong key, and the other provider's key.
        let other = match provider {
            Provider::Anthropic => Provider::Openai,
            Provider::Openai => Provider::Anthropic,
        };
        for refused in ["wrong", key(other)] {
            let answer = api::ask(
                &client,
                &endpoints,
                provider,
                refused,
                None,
                &request("Fix grammar"),
            )
            .await;
            assert_eq!(answer, Err(AiError::NotSignedIn(Choice::Key(provider))));
        }
    }
    let seen = seen(&server).await;
    assert_eq!(seen["anthropic"], 2);
    assert_eq!(seen["openai"], 2);
    assert_eq!(seen["models"], serde_json::json!([]));
}

#[tokio::test]
async fn a_key_that_can_t_be_sent_is_refused_without_asking() {
    let (server, endpoints) = start().await;
    for provider in Provider::ALL {
        let answer = api::ask(
            &api::client(),
            &endpoints,
            provider,
            "mock-key\r\nx-other: 1",
            None,
            &request("Fix grammar"),
        )
        .await;
        assert_eq!(answer, Err(AiError::NotSignedIn(Choice::Key(provider))));
    }
    let seen = seen(&server).await;
    assert_eq!(seen["anthropic"], 0);
    assert_eq!(seen["openai"], 0);
}

#[tokio::test]
async fn too_many_requests_and_server_errors_are_failures_with_the_status() {
    let (_server, endpoints) = start().await;
    for provider in Provider::ALL {
        let choice = Choice::Key(provider);
        assert_eq!(
            ask(&endpoints, provider, "Fix grammar MOCK-429").await,
            AiError::Failed(choice, "too many requests (429)".into())
        );
        assert_eq!(
            ask(&endpoints, provider, "Fix grammar MOCK-500").await,
            AiError::Failed(choice, "the service answered 500".into())
        );
    }
}

#[tokio::test]
async fn forbidden_is_a_failure_with_the_status_and_not_a_refused_key() {
    // The key is the right one. What it may not do is another matter than replacing it.
    let (server, endpoints) = start().await;
    for provider in Provider::ALL {
        let error = ask(&endpoints, provider, "Fix grammar MOCK-403").await;
        assert_eq!(
            error,
            AiError::Failed(Choice::Key(provider), "the service answered 403".into())
        );
        let shown = format!("{error} {error:?}").to_lowercase();
        // Words from the mock's error bodies.
        for leaked in ["permission", "country", "territory"] {
            assert!(!shown.contains(leaked), "{shown}");
        }
    }
    let seen = seen(&server).await;
    assert_eq!(seen["anthropic"], 1);
    assert_eq!(seen["openai"], 1);
}

#[tokio::test]
async fn an_answer_that_was_cut_off_is_a_failure_and_not_half_an_answer() {
    let (_server, endpoints) = start().await;
    for provider in Provider::ALL {
        let error = ask(&endpoints, provider, "Fix grammar MOCK-CUTOFF").await;
        assert_eq!(
            error,
            AiError::Failed(Choice::Key(provider), "the answer was cut off".into())
        );
        assert_eq!(
            error.to_string(),
            format!("{} API key failed: the answer was cut off", provider.name())
        );
        // None of the half that did arrive is in it.
        assert!(!format!("{error} {error:?}").contains("Fix"));
    }
}

#[tokio::test]
async fn an_answer_the_service_declined_is_a_failure() {
    let (_server, endpoints) = start().await;
    for provider in Provider::ALL {
        let error = ask(&endpoints, provider, "Fix grammar MOCK-REFUSAL").await;
        assert_eq!(
            error,
            AiError::Failed(
                Choice::Key(provider),
                "the service declined to answer".into()
            )
        );
        // Neither the half that arrived nor the mock's own refusal is in it.
        let shown = format!("{error} {error:?}");
        assert!(!shown.contains("Fix") && !shown.contains("mock"), "{shown}");
    }
}

#[tokio::test]
async fn an_answer_in_a_body_over_the_limit_is_a_failure() {
    // The answer itself is short and whole. The body around it is three megabytes, more than is
    // read.
    let (_server, endpoints) = start().await;
    for provider in Provider::ALL {
        let error = ask(&endpoints, provider, "Fix grammar MOCK-HUGE").await;
        assert_eq!(
            error,
            AiError::Failed(Choice::Key(provider), NO_ANSWER.into())
        );
    }
}

#[tokio::test]
async fn a_service_slower_than_the_client_s_limit_is_timed_out() {
    let (_server, endpoints) = start().await;
    // The mock answers two seconds late.
    let impatient = api::client_with(Duration::from_millis(300));
    for provider in Provider::ALL {
        let started = Instant::now();
        let asked = api::ask(
            &impatient,
            &endpoints,
            provider,
            key(provider),
            None,
            &request("Fix grammar MOCK-SLOW"),
        )
        .await;
        assert_eq!(asked, Err(AiError::TimedOut(Choice::Key(provider))));
        assert!(started.elapsed() < Duration::from_millis(1900));
    }

    // Given the time, the same request is answered.
    let patient = api::client_with(Duration::from_secs(30));
    let asked = api::ask(
        &patient,
        &endpoints,
        Provider::Anthropic,
        key(Provider::Anthropic),
        None,
        &request("Fix grammar MOCK-SLOW"),
    )
    .await;
    assert_eq!(
        asked.as_deref(),
        Ok("[anthropic] Fix grammar MOCK-SLOW | dear maya")
    );
}

#[tokio::test]
async fn an_error_s_body_stays_out_of_the_failure() {
    let (_server, endpoints) = start().await;
    for provider in Provider::ALL {
        for word in ["MOCK-429", "MOCK-500"] {
            let error = ask(&endpoints, provider, word).await;
            let shown = format!("{error} {error:?}").to_lowercase();
            // Words from the mock's error bodies.
            for leaked in ["rate limit", "server error", "had an error", "api_error"] {
                assert!(!shown.contains(leaked), "{shown}");
            }
        }
    }
}

#[tokio::test]
async fn a_garbled_answer_is_a_failure_without_its_body() {
    let (_server, endpoints) = start().await;
    for provider in Provider::ALL {
        let error = ask(&endpoints, provider, "Fix grammar MOCK-GARBLED").await;
        assert_eq!(
            error,
            AiError::Failed(Choice::Key(provider), NO_ANSWER.into())
        );
        assert!(!format!("{error} {error:?}").contains("not json"));
    }
}

#[tokio::test]
async fn an_unreachable_service_is_a_failure() {
    let endpoints = Endpoints::mock("http://127.0.0.1:1");
    for provider in Provider::ALL {
        let error = ask(&endpoints, provider, "Fix grammar").await;
        assert_eq!(
            error,
            AiError::Failed(Choice::Key(provider), "couldn't reach the service".into())
        );
        let shown = format!("{error} {error:?}");
        assert!(
            !shown.contains("127.0.0.1") && !shown.contains("mock-"),
            "{shown}"
        );
    }
}

#[tokio::test]
async fn a_redirect_is_not_followed() {
    let (server, real) = start().await;
    // Both providers are asked at a path that answers 307 to the Messages path. A client that
    // followed it would hand the key on and, for Anthropic, come back with an answer.
    let redirect = server.url().join("ai/redirect").unwrap();
    let endpoints = Endpoints {
        anthropic: redirect.clone(),
        openai: redirect,
    };
    for provider in Provider::ALL {
        assert_eq!(
            ask(&endpoints, provider, "Fix grammar").await,
            AiError::Failed(Choice::Key(provider), "the service answered 307".into())
        );
    }
    let seen = seen(&server).await;
    assert_eq!(seen["redirect"], 2);
    assert_eq!(seen["anthropic"], 0);
    assert_eq!(seen["openai"], 0);

    // The Messages path does answer when asked directly, so the zeros above mean something.
    let direct = api::ask(
        &api::client(),
        &real,
        Provider::Anthropic,
        key(Provider::Anthropic),
        None,
        &request("Fix grammar"),
    )
    .await;
    assert!(direct.is_ok(), "{direct:?}");
}
