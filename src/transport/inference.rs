use axum::{
    Json,
    body::Body,
    extract::{Json as JsonExtractor, State},
    http::{
        HeaderMap, HeaderValue, StatusCode,
        header::{CONTENT_TYPE, RETRY_AFTER},
    },
    response::{IntoResponse, Response},
};
use bytes::Bytes;
use futures::{Stream, StreamExt};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    convert::Infallible,
    pin::Pin,
    task::{Context, Poll},
};
use uuid::Uuid;

use crate::{
    AppState,
    application::inference::{AccountedEventStream, CacheStatus, InferenceFacadeError},
    domain::{
        identity::{ApiKeyIdempotency, ApiKeyScope, VerifiedIdentity},
        inference::{ChatRequest, ChatStreamEvent, CorrelationId, EmbeddingRequest, ProviderError},
        rate_limit::RateLimitKind,
    },
};

pub(crate) const IDEMPOTENCY_HEADER: &str = "idempotency-key";
pub(crate) const REQUEST_ID_HEADER: &str = "x-request-id";
pub(crate) const CHAT_PATH: &str = "/api/inference/v1/chat/completions";
pub(crate) const STREAM_PATH: &str = "/api/inference/v1/chat/completions/stream";
pub(crate) const EMBEDDINGS_PATH: &str = "/api/inference/v1/embeddings";
pub(crate) const IMAGE_GENERATIONS_PATH: &str = "/api/inference/v1/images/generations";
pub(crate) const TRANSCRIPTIONS_PATH: &str = "/api/inference/v1/audio/transcriptions";
pub(crate) const SPEECH_PATH: &str = "/api/inference/v1/audio/speech";
pub(crate) const MODELS_PATH: &str = "/api/inference/v1/models";
pub(crate) const MODEL_PATH: &str = "/api/inference/v1/models/{model}";
/// [`MODEL_PATH`] as routed: an alias may hold `/`, so the rest of the path
/// is the name.
pub(crate) const MODEL_ROUTE: &str = "/api/inference/v1/models/{*model}";
/// The least body a transcription's form may take (D-038): a 25 MB clip and
/// its fields, whatever `GATEWAY_INFERENCE_MAX_BODY_BYTES` says.
pub(crate) const TRANSCRIPTION_MAX_BODY_BYTES: usize = 26 * 1024 * 1024;
/// The longest text field of a transcription's form, in bytes.
const MAX_FORM_TEXT_BYTES: usize = 64 * 1024;
/// The response headers speech's usage is reported in (D-038): its body is
/// the audio. Each counter is left out where nothing was counted.
pub(crate) const USAGE_INPUT_TOKENS_HEADER: &str = "x-gateway-usage-input-tokens";
pub(crate) const USAGE_OUTPUT_TOKENS_HEADER: &str = "x-gateway-usage-output-tokens";
pub(crate) const USAGE_AUDIO_OUTPUT_TOKENS_HEADER: &str = "x-gateway-usage-audio-output-tokens";
pub(crate) const USAGE_CHARACTERS_HEADER: &str = "x-gateway-usage-characters";
pub(crate) const USAGE_QUALITY_HEADER: &str = "x-gateway-usage-quality";
pub(crate) const USAGE_COMPLETENESS_HEADER: &str = "x-gateway-usage-completeness";
use crate::domain::public_request::RequestBoundError;
pub use crate::domain::public_request::{ChatBody, EmbeddingBody, PublicMessage};
use crate::domain::public_request::{
    ChatBodyResponse, choice_response, embedding_response, usage_response,
};
#[cfg(test)]
use crate::domain::public_request::{MAX_MODEL_ALIAS_CHARS, MAX_TEXT_BYTES};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::inference::FinishReason;
    use axum::body::Body;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    #[tokio::test]
    async fn inference_routes_require_gw_bearer_keys() {
        let response = crate::transport::http::router(AppState::for_test())
            .oneshot(
                axum::http::Request::builder()
                    .method("POST")
                    .uri("/api/inference/v1/chat/completions")
                    .body(Body::from(r#"{"model":"chat-default","messages":[]}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(
            response
                .headers()
                .get(CONTENT_TYPE)
                .and_then(|value| value.to_str().ok()),
            Some("application/problem+json")
        );
        let body = response.into_body().collect().await.unwrap().to_bytes();
        let body: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(body["code"], "authentication_required");
        assert!(body.get("request_id").is_some());
    }

    #[test]
    fn sse_events_are_named_and_non_resumable() {
        let event = sse_event(
            Ok(ChatStreamEvent::ChoiceFinished(
                crate::domain::inference::ChoiceFinished::new(0, FinishReason::new("stop"))
                    .unwrap(),
            )),
            "chat-default",
        );
        assert!(event.starts_with("event: choice.finished\ndata: "));
        assert!(!event.contains("Last-Event-ID"));
    }

    #[test]
    fn public_dtos_are_strict_and_bounded() {
        assert!(
            serde_json::from_str::<ChatBody>(
                r#"{"model":"chat-default","messages":[],"provider":"openai"}"#
            )
            .is_err()
        );
        let body = |model: &str, max_tokens: &str| {
            serde_json::from_str::<ChatBody>(&format!(
                r#"{{"model":"{model}","messages":[{{"role":"user","content":"hello"}}]{max_tokens}}}"#
            ))
            .unwrap()
        };
        let chat_request = crate::domain::public_request::chat_request;
        assert!(chat_request(body("chat-default", r#","max_tokens":1048577"#)).is_err());
        assert!(chat_request(body("chat-default", r#","max_tokens":0"#)).is_err());
        // Coding agents ask for far more than 4096; the deployment's own
        // limit and the budget lower it (D-049).
        assert_eq!(
            chat_request(body("chat-default", r#","max_tokens":32000"#))
                .unwrap()
                .1
                .max_tokens,
            Some(32000)
        );
        // OpenAI's newer name is read as max_tokens; both is refused.
        assert_eq!(
            chat_request(body("chat-default", r#","max_completion_tokens":32000"#))
                .unwrap()
                .1
                .max_tokens,
            Some(32000)
        );
        assert_eq!(
            chat_request(body(
                "chat-default",
                r#","max_tokens":10,"max_completion_tokens":10"#
            ))
            .map(|_| ()),
            Err(RequestBoundError::MaxTokensInvalid)
        );
        // What OpenAI clients send with a stream is read, not refused.
        let streamed = body(
            "chat-default",
            r#","stream":true,"stream_options":{"include_usage":true}"#,
        );
        assert_eq!(streamed.stream, Some(true));
        assert_eq!(
            streamed
                .stream_options
                .as_ref()
                .and_then(|o| o.include_usage),
            Some(true)
        );
        assert!(chat_request(streamed).is_ok());
        assert!(
            serde_json::from_str::<ChatBody>(
                r#"{"model":"m","messages":[],"stream_options":{"unknown":1}}"#
            )
            .is_err()
        );
        assert_eq!(
            chat_request(body("catalog-alias", "")).unwrap().0,
            "catalog-alias"
        );
        assert_eq!(
            chat_request(body(&"a".repeat(MAX_MODEL_ALIAS_CHARS + 1), "")).map(|_| ()),
            Err(RequestBoundError::ChatRequestOutOfBounds)
        );
        assert!(
            crate::application::inference::PublicModelCatalog::for_tests(
                crate::application::AccountingPolicy::for_tests(),
            )
            .resolve(
                "chat-default",
                crate::application::inference::PublicOperation::Embeddings,
            )
            .is_none()
        );
    }

    #[test]
    fn an_unreadable_body_names_the_field() {
        let detail = body_error_detail(
            "Failed to deserialize the JSON body into the target type: top_p: unknown field `top_p`, expected one of `model`, `messages` at line 1 column 52",
        );
        assert_eq!(
            detail,
            "request body invalid: top_p: unknown field `top_p`, expected one of `model`, `messages`"
        );
        let long = body_error_detail(&"x".repeat(1000));
        assert!(long.chars().count() < 340);
        assert!(long.ends_with('…'));
    }

    #[tokio::test]
    async fn a_rejected_body_answers_with_the_field_in_detail() {
        use axum::{Router, routing::post};
        use http_body_util::BodyExt;
        use tower::ServiceExt;
        async fn handler(
            body: Result<JsonExtractor<ChatBody>, axum::extract::rejection::JsonRejection>,
        ) -> Response {
            match body {
                Ok(_) => StatusCode::OK.into_response(),
                Err(rejection) => body_rejection(rejection, CHAT_PATH, "id"),
            }
        }
        let app = Router::new().route("/", post(handler));
        let response = app
            .oneshot(
                axum::http::Request::post("/")
                    .header(CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        r#"{"model":"m","messages":[{"role":"user","content":"hi"}],"logit_bias":{}}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
        let body = response.into_body().collect().await.unwrap().to_bytes();
        let body: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(body["code"], "request_body_unprocessable");
        assert!(
            body["detail"].as_str().unwrap().contains("`logit_bias`"),
            "{body}"
        );
    }

    #[tokio::test]
    async fn a_route_that_cannot_take_a_sampling_option_answers_422_with_why() {
        use http_body_util::BodyExt;
        let response = accounting_error(
            InferenceFacadeError::SamplingUnsupported("top_k is not supported here"),
            CHAT_PATH,
            "id",
        );
        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
        let body = response.into_body().collect().await.unwrap().to_bytes();
        let body: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(body["code"], "sampling_unsupported");
        assert_eq!(body["detail"], "top_k is not supported here");
    }

    #[test]
    fn usage_quality_and_completeness_use_the_contract_values() {
        use crate::domain::inference::{TokenCounter, Usage};
        let spec: Value =
            serde_json::from_str(include_str!("../../openapi/inference-v1.json")).unwrap();
        let usage = &spec["components"]["schemas"]["Usage"]["properties"];
        let quality = usage["quality"]["enum"].as_array().unwrap();
        let completeness = usage["completeness"]["enum"].as_array().unwrap();
        let samples = [
            Usage::complete(
                TokenCounter::exact(1),
                TokenCounter::exact(2),
                None,
                None,
                None,
            )
            .unwrap(),
            Usage::complete(
                TokenCounter::estimated(1),
                TokenCounter::exact(2),
                None,
                None,
                None,
            )
            .unwrap(),
            Usage::partial(Some(TokenCounter::exact(1)), None, None, None, None),
            Usage::unavailable(),
        ];
        let mut seen_quality = std::collections::BTreeSet::new();
        let mut seen_completeness = std::collections::BTreeSet::new();
        for sample in samples {
            let body = serde_json::to_value(usage_response(sample)).unwrap();
            assert!(quality.contains(&body["quality"]), "{body}");
            assert!(completeness.contains(&body["completeness"]), "{body}");
            seen_quality.insert(body["quality"].as_str().unwrap().to_owned());
            seen_completeness.insert(body["completeness"].as_str().unwrap().to_owned());
        }
        assert_eq!(seen_quality.len(), 3, "{seen_quality:?}");
        assert_eq!(seen_completeness.len(), 3, "{seen_completeness:?}");
    }

    #[test]
    fn client_conformance_taxonomy_lists_every_problem_code() {
        // Exhaustive without a wildcard: a new ProblemCode fails to compile
        // here until it is added, and so to clients/conformance/errors.json.
        fn index(code: ProblemCode) -> usize {
            match code {
                ProblemCode::AuthenticationRequired => 0,
                ProblemCode::InvalidApiKey => 1,
                ProblemCode::InsufficientScope => 2,
                ProblemCode::StreamResumeUnsupported => 3,
                ProblemCode::IdempotencyKeyRequired => 4,
                ProblemCode::IdempotencyKeyInvalid => 5,
                ProblemCode::RequestTooLarge => 6,
                ProblemCode::UnsupportedMediaType => 7,
                ProblemCode::RequestBodyUnprocessable => 8,
                ProblemCode::InvalidRequestBody => 9,
                ProblemCode::ModelUnavailable => 10,
                ProblemCode::IdempotencyInProgress => 11,
                ProblemCode::IdempotencyConflict => 12,
                ProblemCode::IdempotencyTerminal => 13,
                ProblemCode::QuotaExceeded => 14,
                ProblemCode::RateLimitExceeded => 15,
                ProblemCode::ConcurrencyLimitExceeded => 16,
                ProblemCode::AccountingBoundExceeded => 17,
                ProblemCode::ProviderFailure => 18,
                ProblemCode::ProviderRateLimited => 19,
                ProblemCode::ProviderUnavailable => 20,
                ProblemCode::ProviderCircuitOpen => 21,
                ProblemCode::ProviderTimeout => 22,
                ProblemCode::ProviderInvalidRequest => 23,
                ProblemCode::InferenceUnavailable => 24,
                ProblemCode::AuthenticationUnavailable => 25,
                ProblemCode::ChatRequestOutOfBounds => 26,
                ProblemCode::ChatRoleInvalid => 27,
                ProblemCode::ChatInputBoundExceeded => 28,
                ProblemCode::TemperatureInvalid => 29,
                ProblemCode::MaxTokensInvalid => 30,
                ProblemCode::EmbeddingRequestOutOfBounds => 31,
                ProblemCode::EmbeddingInputBoundExceeded => 32,
                ProblemCode::FileNotFound => 33,
                ProblemCode::FilePurposeInvalid => 34,
                ProblemCode::BatchNotFound => 35,
                ProblemCode::BatchRequestInvalid => 36,
                ProblemCode::BatchValidationFailed => 37,
                ProblemCode::BatchStoreUnavailable => 38,
                ProblemCode::EndUserRequired => 39,
                ProblemCode::EndUserInvalid => 40,
                ProblemCode::EndUserNotRegistered => 41,
                ProblemCode::EndUserRevoked => 67,
                ProblemCode::AdmissionConstraintsInvalid => 68,
                ProblemCode::AdmissionConstraintsRequired => 69,
                ProblemCode::AdmissionConstraintsUnsupported => 70,
                ProblemCode::EndUserVersionConflict => 71,
                ProblemCode::AdmissionDeadlineExpired => 72,
                ProblemCode::IdentityRequestInvalid => 73,
                ProblemCode::IdentityUnavailable => 74,
                ProblemCode::RoutingPolicyDenied => 42,
                ProblemCode::ChatToolsInvalid => 43,
                ProblemCode::ToolsUnsupported => 44,
                ProblemCode::ChatContentInvalid => 45,
                ProblemCode::ImagesUnsupported => 46,
                ProblemCode::ImageOptionsUnsupported => 47,
                ProblemCode::ImageRequestInvalid => 48,
                ProblemCode::AudioRequestInvalid => 49,
                ProblemCode::AudioOptionsUnsupported => 50,
                ProblemCode::AudioInputUnsupported => 51,
                ProblemCode::RealtimeUnsupported => 52,
                ProblemCode::RealtimeSecretInvalid => 53,
                ProblemCode::RealtimeRequestInvalid => 54,
                ProblemCode::ResponseFormatInvalid => 55,
                ProblemCode::StructuredOutputUnsupported => 56,
                ProblemCode::ReasoningEffortInvalid => 57,
                ProblemCode::ReasoningEffortUnsupported => 58,
                ProblemCode::BrowserCredentialRefused => 59,
                ProblemCode::McpServerNotFound => 60,
                ProblemCode::McpSessionRequired => 61,
                ProblemCode::McpSessionNotFound => 62,
                ProblemCode::McpRequestInvalid => 63,
                ProblemCode::McpServerUnavailable => 64,
                ProblemCode::McpServerTimeout => 65,
                ProblemCode::McpServerNotPermitted => 66,
                ProblemCode::ModelRestricted => 75,
                ProblemCode::ModelNotPermitted => 76,
                ProblemCode::SamplingInvalid => 77,
                ProblemCode::SamplingUnsupported => 78,
            }
        }
        let all = [
            ProblemCode::AuthenticationRequired,
            ProblemCode::InvalidApiKey,
            ProblemCode::InsufficientScope,
            ProblemCode::StreamResumeUnsupported,
            ProblemCode::IdempotencyKeyRequired,
            ProblemCode::IdempotencyKeyInvalid,
            ProblemCode::RequestTooLarge,
            ProblemCode::UnsupportedMediaType,
            ProblemCode::RequestBodyUnprocessable,
            ProblemCode::InvalidRequestBody,
            ProblemCode::ModelUnavailable,
            ProblemCode::IdempotencyInProgress,
            ProblemCode::IdempotencyConflict,
            ProblemCode::IdempotencyTerminal,
            ProblemCode::QuotaExceeded,
            ProblemCode::RateLimitExceeded,
            ProblemCode::ConcurrencyLimitExceeded,
            ProblemCode::AccountingBoundExceeded,
            ProblemCode::ProviderFailure,
            ProblemCode::ProviderRateLimited,
            ProblemCode::ProviderUnavailable,
            ProblemCode::ProviderCircuitOpen,
            ProblemCode::ProviderTimeout,
            ProblemCode::ProviderInvalidRequest,
            ProblemCode::InferenceUnavailable,
            ProblemCode::AuthenticationUnavailable,
            ProblemCode::ChatRequestOutOfBounds,
            ProblemCode::ChatRoleInvalid,
            ProblemCode::ChatInputBoundExceeded,
            ProblemCode::TemperatureInvalid,
            ProblemCode::MaxTokensInvalid,
            ProblemCode::EmbeddingRequestOutOfBounds,
            ProblemCode::EmbeddingInputBoundExceeded,
            ProblemCode::FileNotFound,
            ProblemCode::FilePurposeInvalid,
            ProblemCode::BatchNotFound,
            ProblemCode::BatchRequestInvalid,
            ProblemCode::BatchValidationFailed,
            ProblemCode::BatchStoreUnavailable,
            ProblemCode::EndUserRequired,
            ProblemCode::EndUserInvalid,
            ProblemCode::EndUserNotRegistered,
            ProblemCode::RoutingPolicyDenied,
            ProblemCode::ChatToolsInvalid,
            ProblemCode::ToolsUnsupported,
            ProblemCode::ChatContentInvalid,
            ProblemCode::ImagesUnsupported,
            ProblemCode::ImageOptionsUnsupported,
            ProblemCode::ImageRequestInvalid,
            ProblemCode::AudioRequestInvalid,
            ProblemCode::AudioOptionsUnsupported,
            ProblemCode::AudioInputUnsupported,
            ProblemCode::RealtimeUnsupported,
            ProblemCode::RealtimeSecretInvalid,
            ProblemCode::RealtimeRequestInvalid,
            ProblemCode::ResponseFormatInvalid,
            ProblemCode::StructuredOutputUnsupported,
            ProblemCode::ReasoningEffortInvalid,
            ProblemCode::ReasoningEffortUnsupported,
            ProblemCode::BrowserCredentialRefused,
            ProblemCode::McpServerNotFound,
            ProblemCode::McpSessionRequired,
            ProblemCode::McpSessionNotFound,
            ProblemCode::McpRequestInvalid,
            ProblemCode::McpServerUnavailable,
            ProblemCode::McpServerTimeout,
            ProblemCode::McpServerNotPermitted,
            ProblemCode::EndUserRevoked,
            ProblemCode::AdmissionConstraintsInvalid,
            ProblemCode::AdmissionConstraintsRequired,
            ProblemCode::AdmissionConstraintsUnsupported,
            ProblemCode::EndUserVersionConflict,
            ProblemCode::AdmissionDeadlineExpired,
            ProblemCode::IdentityRequestInvalid,
            ProblemCode::IdentityUnavailable,
            ProblemCode::ModelRestricted,
            ProblemCode::ModelNotPermitted,
            ProblemCode::SamplingInvalid,
            ProblemCode::SamplingUnsupported,
        ];
        for (position, code) in all.iter().enumerate() {
            assert_eq!(index(*code), position);
        }
        let taxonomy: Value =
            serde_json::from_str(include_str!("../../clients/conformance/errors.json")).unwrap();
        let listed: std::collections::BTreeSet<&str> = taxonomy["codes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| entry["code"].as_str().unwrap())
            .collect();
        let served: std::collections::BTreeSet<&str> = all.iter().map(|code| code.code()).collect();
        assert_eq!(
            listed, served,
            "clients/conformance/errors.json is out of step"
        );
    }

    #[test]
    fn checked_sse_fixture_contains_only_named_events() {
        let fixture = include_str!("../../openapi/fixtures/sse/chat-completed.sse");
        assert!(!fixture.contains("id:"));
        for line in fixture.lines().filter(|line| line.starts_with("data: ")) {
            serde_json::from_str::<Value>(line.trim_start_matches("data: ")).unwrap();
        }
    }

    #[test]
    fn checked_openapi_paths_match_transport_routes() {
        let spec: Value =
            serde_json::from_str(include_str!("../../openapi/inference-v1.json")).unwrap();
        let paths = spec["paths"].as_object().unwrap();
        for request in [
            "ChatRequest",
            "EmbeddingRequest",
            "ImageGenerationRequest",
            "TranscriptionRequest",
            "SpeechRequest",
            "RealtimeClientSecretRequest",
        ] {
            let model = &spec["components"]["schemas"][request]["properties"]["model"];
            assert_eq!(model["type"], "string");
            assert_eq!(model["minLength"], 1);
            assert_eq!(model["maxLength"], MAX_MODEL_ALIAS_CHARS);
            assert!(model.get("enum").is_none());
        }
        let expected = [
            CHAT_PATH,
            STREAM_PATH,
            EMBEDDINGS_PATH,
            IMAGE_GENERATIONS_PATH,
            TRANSCRIPTIONS_PATH,
            SPEECH_PATH,
        ];
        let batches = [
            crate::transport::batches::FILES_PATH,
            crate::transport::batches::FILE_PATH,
            crate::transport::batches::FILE_CONTENT_PATH,
            crate::transport::batches::BATCHES_PATH,
            crate::transport::batches::BATCH_PATH,
            crate::transport::batches::BATCH_CANCEL_PATH,
        ];
        let realtime = [
            (crate::transport::realtime::REALTIME_PATH, "get"),
            (crate::transport::realtime::CLIENT_SECRETS_PATH, "post"),
            (crate::transport::browser::CLIENT_SECRETS_PATH, "post"),
        ];
        let models = [MODELS_PATH, MODEL_PATH];
        assert_eq!(
            paths.len(),
            expected.len() + batches.len() + realtime.len() + models.len() + 2
        );
        let native = &paths[crate::transport::native_stream::PATH]["post"];
        assert_eq!(
            native["security"][0]["gatewayApiKey"],
            serde_json::json!([])
        );
        assert_eq!(
            native["requestBody"]["content"]["application/json"]["schema"]["$ref"],
            "#/components/schemas/NativeBoundStreamRequest"
        );
        let identity = &paths[crate::transport::inference_identity::PATH]["get"];
        assert_eq!(
            identity["security"][0]["gatewayApiKey"],
            serde_json::json!([])
        );
        assert!(identity.get("requestBody").is_none());
        for path in models {
            assert!(paths.contains_key(path), "missing OpenAPI path {path}");
            assert!(paths[path].get("get").is_some(), "{path} is a GET");
        }
        for (path, method) in realtime {
            assert!(paths.contains_key(path), "missing OpenAPI path {path}");
            assert_eq!(
                paths[path][method]["responses"]["404"]["$ref"],
                "#/components/responses/Problem404"
            );
        }
        for path in batches {
            assert!(paths.contains_key(path), "missing OpenAPI path {path}");
        }
        for path in expected {
            assert!(paths.contains_key(path), "missing OpenAPI path {path}");
            assert_eq!(
                paths[path]["post"]["security"][0]["gatewayApiKey"],
                Value::Array(vec![])
            );
            assert_eq!(
                paths[path]["post"]["responses"]["404"]["$ref"],
                "#/components/responses/Problem404"
            );
        }
        for event in paths[STREAM_PATH]["post"]["x-sse-events"]
            .as_array()
            .unwrap()
        {
            let reference = event["schema"]["$ref"].as_str().unwrap();
            let schema_name = reference.rsplit('/').next().unwrap();
            assert!(spec["components"]["schemas"].get(schema_name).is_some());
        }
    }

    #[tokio::test]
    async fn unknown_catalog_alias_is_a_not_found_problem() {
        let response =
            accounting_error(InferenceFacadeError::UnknownModel, CHAT_PATH, "request-id");
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert_eq!(
            response
                .headers()
                .get(CONTENT_TYPE)
                .and_then(|value| value.to_str().ok()),
            Some("application/problem+json")
        );

        let body = response.into_body().collect().await.unwrap().to_bytes();
        let body: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(body["code"], "model_unavailable");
        assert_eq!(body["status"], 404);
        assert_eq!(body["request_id"], "request-id");
    }

    #[tokio::test]
    async fn open_circuit_is_service_unavailable_with_retry_after() {
        let response = accounting_error(
            InferenceFacadeError::CircuitOpen {
                retry_after_seconds: 30,
            },
            CHAT_PATH,
            "request-id",
        );
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(response.headers().get(RETRY_AFTER).unwrap(), "30");
        let body = response.into_body().collect().await.unwrap().to_bytes();
        let body: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(body["code"], "provider_circuit_open");
    }

    #[tokio::test]
    async fn limit_breaches_are_too_many_requests_with_retry_after() {
        for (kind, scope, seconds, code, detail) in [
            (
                RateLimitKind::RequestsPerMinute,
                "organization",
                17,
                "rate_limit_exceeded",
                "the organization's requests_per_minute limit is reached",
            ),
            (
                RateLimitKind::Concurrency,
                "team",
                1,
                "concurrency_limit_exceeded",
                "the team's max_concurrent limit is reached",
            ),
            (
                RateLimitKind::TokensPerMinute,
                "api-key",
                23,
                "rate_limit_exceeded",
                "the API key's tokens_per_minute limit is reached",
            ),
        ] {
            let breach = crate::persistence::rate_limits::RateLimitBreach {
                kind,
                scope,
                retry_after_seconds: seconds,
                never_fits: false,
            };
            let response = rate_limited(breach, CHAT_PATH, "request-id");
            assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
            assert_eq!(
                response.headers().get(RETRY_AFTER).unwrap(),
                &seconds.to_string()
            );
            let body = response.into_body().collect().await.unwrap().to_bytes();
            let body: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(body["code"], code);
            assert_eq!(body["status"], 429);
            assert_eq!(body["scope"], scope);
            assert_eq!(body["limit"], kind.as_str());
            assert_eq!(body["detail"], detail);
            assert!(body.get("end_user").is_none());
        }
        let never = crate::persistence::rate_limits::RateLimitBreach {
            kind: RateLimitKind::TokensPerMinute,
            scope: "service-account",
            retry_after_seconds: 60,
            never_fits: true,
        };
        let response = rate_limited(never, CHAT_PATH, "request-id");
        let body = response.into_body().collect().await.unwrap().to_bytes();
        let body: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(
            body["detail"],
            "the fewest tokens the request can be served with (its input, any reasoning allowance and, for chat, one output token) are more than the service account's tokens_per_minute limit"
        );
    }

    #[tokio::test]
    async fn an_end_users_rate_limit_names_them_and_the_limit_with_retry_after() {
        let refusal = crate::domain::end_user::EndUserRateRefusal {
            end_user: "user-42".into(),
            limit: crate::domain::end_user::EndUserRateLimitKind::TokensPerMinute,
            retry_after_seconds: 23,
            never_fits: false,
        };
        let response = end_user_rate_limited(&refusal, CHAT_PATH, "request-id");
        assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(response.headers().get(RETRY_AFTER).unwrap(), "23");
        assert_eq!(
            response.headers().get(CONTENT_TYPE).unwrap(),
            "application/problem+json"
        );
        let body = response.into_body().collect().await.unwrap().to_bytes();
        let body: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(body["code"], "rate_limit_exceeded");
        assert_eq!(body["end_user"], "user-42");
        assert_eq!(body["limit"], "tokens_per_minute");
        assert_eq!(body["status"], 429);
        // Their plan's concurrency is a concurrency limit, as a policy's.
        let refusal = crate::domain::end_user::EndUserRateRefusal {
            limit: crate::domain::end_user::EndUserRateLimitKind::Concurrency,
            retry_after_seconds: 1,
            ..refusal
        };
        let response = end_user_rate_limited(&refusal, CHAT_PATH, "request-id");
        assert_eq!(response.headers().get(RETRY_AFTER).unwrap(), "1");
        let body = response.into_body().collect().await.unwrap().to_bytes();
        let body: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(body["code"], "concurrency_limit_exceeded");
        assert_eq!(body["limit"], "max_concurrent");
    }

    #[tokio::test]
    async fn catalog_store_failure_is_a_retryable_service_unavailable_problem() {
        let response = accounting_error(
            InferenceFacadeError::Catalog(crate::persistence::catalog::CatalogStoreError::Graph),
            CHAT_PATH,
            "request-id",
        );
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(
            response
                .headers()
                .get(CONTENT_TYPE)
                .and_then(|value| value.to_str().ok()),
            Some("application/problem+json")
        );

        let body = response.into_body().collect().await.unwrap().to_bytes();
        let body: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(body["code"], "inference_unavailable");
        assert_eq!(body["status"], 503);
        assert_eq!(body["request_id"], "request-id");
    }

    #[test]
    fn canonical_problem_codes_cover_scope_and_embedding_bounds() {
        assert_eq!(ProblemCode::InsufficientScope.code(), "insufficient_scope");
        assert_eq!(
            ProblemCode::InsufficientScope.detail(),
            "API key does not grant capability"
        );
        let oversized = EmbeddingBody {
            model: "catalog-alias".into(),
            input: vec!["x".repeat(MAX_TEXT_BYTES + 1)],
            user: None,
        };
        assert_eq!(
            embedding_request(oversized),
            Err(ProblemCode::EmbeddingInputBoundExceeded)
        );
        assert_eq!(
            ProblemCode::EmbeddingInputBoundExceeded.code(),
            "embedding_input_bound_exceeded"
        );
    }

    #[tokio::test]
    async fn retained_acceptance_is_a_fixed_terminal_refusal_not_a_retry_or_proof() {
        let response = accounting_error(
            InferenceFacadeError::Accounting(crate::application::AccountingServiceError::Store(
                crate::persistence::AccountingStoreError::AdmissionReceiptRetained,
            )),
            CHAT_PATH,
            "request-id",
        );
        assert_eq!(response.status(), StatusCode::CONFLICT);
        assert!(!response.headers().contains_key("retry-after"));
        let body = response.into_body().collect().await.unwrap().to_bytes();
        let body: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(body["code"], "idempotency_terminal");
        assert_eq!(body["status"], 409);
        assert_eq!(body["detail"], "idempotent request is already terminal");
        assert!(body.get("request_fingerprint").is_none());
        assert!(body.get("admitted").is_none());
        assert!(body.get("nonadmitted").is_none());
    }

    #[tokio::test]
    async fn receipt_capacity_is_a_redacted_operational_failure_not_a_billing_or_admission_verdict()
    {
        for store in [
            crate::persistence::AccountingStoreError::AdmissionReceiptCapacity,
            crate::persistence::AccountingStoreError::Database(sqlx::Error::Protocol(
                "private-counter-detail".into(),
            )),
        ] {
            let response = accounting_error(
                InferenceFacadeError::Accounting(
                    crate::application::AccountingServiceError::Store(store),
                ),
                CHAT_PATH,
                "request-id",
            );
            assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
            let bytes = response.into_body().collect().await.unwrap().to_bytes();
            let body: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(body["code"], "inference_unavailable");
            assert_eq!(body["detail"], "inference service unavailable");
            assert!(!String::from_utf8_lossy(&bytes).contains("private-counter-detail"));
            assert!(body.get("admitted").is_none());
            assert!(body.get("nonadmitted").is_none());
        }
    }

    #[tokio::test]
    async fn accounting_input_bound_exceeded_is_an_unprocessable_problem() {
        let response = accounting_error(
            InferenceFacadeError::Accounting(
                crate::application::AccountingServiceError::InputBoundExceeded,
            ),
            CHAT_PATH,
            "request-id",
        );
        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);

        let body = response.into_body().collect().await.unwrap().to_bytes();
        let body: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(body["code"], "accounting_bound_exceeded");
        assert_eq!(body["status"], 422);
        assert_eq!(body["request_id"], "request-id");
    }

    #[tokio::test]
    async fn empty_embedding_strings_are_rejected_before_accounting() {
        let rejected = EmbeddingBody {
            model: "catalog-alias".into(),
            input: vec!["valid".into(), String::new()],
            user: None,
        };
        assert_eq!(
            embedding_request(rejected),
            Err(ProblemCode::EmbeddingRequestOutOfBounds)
        );

        let response = problem(
            StatusCode::UNPROCESSABLE_ENTITY,
            ProblemCode::EmbeddingRequestOutOfBounds,
            EMBEDDINGS_PATH,
            "request-id",
        );
        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(
            response
                .headers()
                .get(CONTENT_TYPE)
                .and_then(|value| value.to_str().ok()),
            Some("application/problem+json")
        );
        let body = response.into_body().collect().await.unwrap().to_bytes();
        let body: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(body["code"], "embedding_request_out_of_bounds");
        assert_eq!(body["status"], 422);

        let whitespace = EmbeddingBody {
            model: "catalog-alias".into(),
            input: vec!["   ".into()],
            user: None,
        };
        assert!(embedding_request(whitespace).is_ok());
    }
}

#[derive(Debug, Serialize)]
struct ProblemBody {
    #[serde(rename = "type")]
    kind: String,
    code: &'static str,
    title: &'static str,
    status: u16,
    detail: std::borrow::Cow<'static, str>,
    instance: String,
    request_id: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ProblemCode {
    AuthenticationRequired,
    InvalidApiKey,
    InsufficientScope,
    StreamResumeUnsupported,
    IdempotencyKeyRequired,
    IdempotencyKeyInvalid,
    RequestTooLarge,
    UnsupportedMediaType,
    RequestBodyUnprocessable,
    InvalidRequestBody,
    ModelUnavailable,
    IdempotencyInProgress,
    IdempotencyConflict,
    IdempotencyTerminal,
    QuotaExceeded,
    RateLimitExceeded,
    ConcurrencyLimitExceeded,
    AccountingBoundExceeded,
    ProviderFailure,
    ProviderRateLimited,
    ProviderUnavailable,
    ProviderCircuitOpen,
    ProviderTimeout,
    ProviderInvalidRequest,
    InferenceUnavailable,
    AuthenticationUnavailable,
    IdentityRequestInvalid,
    IdentityUnavailable,
    ChatRequestOutOfBounds,
    ChatRoleInvalid,
    ChatInputBoundExceeded,
    TemperatureInvalid,
    MaxTokensInvalid,
    EmbeddingRequestOutOfBounds,
    EmbeddingInputBoundExceeded,
    FileNotFound,
    FilePurposeInvalid,
    BatchNotFound,
    BatchRequestInvalid,
    BatchValidationFailed,
    BatchStoreUnavailable,
    /// The service account requires `Gateway-End-User` (D-028).
    EndUserRequired,
    /// `Gateway-End-User` (or `user`) is not a valid end-user ID.
    EndUserInvalid,
    /// The end user has no plan and the service account has no default.
    EndUserNotRegistered,
    /// The organization's routing policy permits none of the alias's
    /// deployments (D-023).
    RoutingPolicyDenied,
    /// The organization restricted the model of every deployment the alias
    /// may reach (D-052).
    ModelRestricted,
    /// The identity's model access lists do not permit the alias (D-056).
    ModelNotPermitted,
    /// A `top_p`, `top_k`, `stop` or `seed` out of bounds or of the wrong
    /// type (D-057).
    SamplingInvalid,
    /// A deployment the alias's route may reach cannot take a sampling
    /// option the request sets (D-057).
    SamplingUnsupported,
    /// Tools, tool choice, tool calls or results that break D-032's rules.
    ChatToolsInvalid,
    /// The alias's route does not take tools, or its provider cannot honour
    /// a tool option the request asks for (D-032).
    ToolsUnsupported,
    /// A message's content parts break D-036's rules: an image that is not
    /// a base64 `data:` URL, unreadable, too large, or not on a user message.
    ChatContentInvalid,
    /// The alias's route does not take images (D-036).
    ImagesUnsupported,
    /// No size and quality the alias's route generates matches the image
    /// request's, or a deployment cannot generate it as asked (D-037).
    ImageOptionsUnsupported,
    /// An image generation request body breaks D-037's bounds; the detail
    /// says which.
    ImageRequestInvalid,
    /// A transcription or speech request breaks D-038's bounds: an audio
    /// file that is unreadable, too large or of no supported format, or a
    /// field out of range; the detail says which.
    AudioRequestInvalid,
    /// A deployment the alias routes to cannot serve the speech request as
    /// asked (D-038); the detail says what.
    AudioOptionsUnsupported,
    /// The alias's route does not take audio in chat (D-038).
    AudioInputUnsupported,
    /// The alias has no realtime route (D-039).
    RealtimeUnsupported,
    /// The realtime client secret is unknown, spent, expired, bound to
    /// another alias, or its key is no longer active (D-039).
    RealtimeSecretInvalid,
    /// A realtime request breaks D-039's rules: not a WebSocket upgrade, no
    /// `model`, or a client secret request out of bounds; the detail says
    /// which.
    RealtimeRequestInvalid,
    /// A `response_format` that breaks D-040's rules; the detail says
    /// which.
    ResponseFormatInvalid,
    /// The alias's route does not take structured output (D-040).
    StructuredOutputUnsupported,
    /// A `reasoning_effort` that is not one of D-041's levels.
    ReasoningEffortInvalid,
    /// The alias's route does not take the reasoning effort asked for
    /// (D-041).
    ReasoningEffortUnsupported,
    /// A browser's credential is refused (D-042): a gateway key sent from a
    /// page, or a browser client secret sent from another origin or for
    /// another alias.
    BrowserCredentialRefused,
    /// The served catalog release has no MCP server of that name (D-043).
    McpServerNotFound,
    /// A request other than `initialize` came without `Mcp-Session-Id`.
    McpSessionRequired,
    /// The `Mcp-Session-Id` is unknown, ended, expired, or another key's.
    McpSessionNotFound,
    /// The MCP request is not one JSON-RPC message the gateway forwards.
    McpRequestInvalid,
    /// The MCP server could not be reached or used before a session
    /// existed: refused by the egress guard, its credential missing, or it
    /// failed.
    McpServerUnavailable,
    /// The MCP server did not answer within the gateway's timeout.
    McpServerTimeout,
    /// The server's access policy does not name the key's service account
    /// or its team (D-044).
    McpServerNotPermitted,
    /// This service account permanently revoked the end user.
    EndUserRevoked,
    AdmissionConstraintsInvalid,
    AdmissionConstraintsRequired,
    AdmissionConstraintsUnsupported,
    EndUserVersionConflict,
    AdmissionDeadlineExpired,
}

impl ProblemCode {
    pub(crate) const fn code(self) -> &'static str {
        match self {
            Self::AuthenticationRequired => "authentication_required",
            Self::InvalidApiKey => "invalid_api_key",
            Self::InsufficientScope => "insufficient_scope",
            Self::StreamResumeUnsupported => "stream_resume_unsupported",
            Self::IdempotencyKeyRequired => "idempotency_key_required",
            Self::IdempotencyKeyInvalid => "idempotency_key_invalid",
            Self::RequestTooLarge => "request_too_large",
            Self::UnsupportedMediaType => "unsupported_media_type",
            Self::RequestBodyUnprocessable => "request_body_unprocessable",
            Self::InvalidRequestBody => "invalid_request_body",
            Self::ModelUnavailable => "model_unavailable",
            Self::IdempotencyInProgress => "idempotency_in_progress",
            Self::IdempotencyConflict => "idempotency_conflict",
            Self::IdempotencyTerminal => "idempotency_terminal",
            Self::QuotaExceeded => "quota_exceeded",
            Self::RateLimitExceeded => "rate_limit_exceeded",
            Self::ConcurrencyLimitExceeded => "concurrency_limit_exceeded",
            Self::AccountingBoundExceeded => "accounting_bound_exceeded",
            Self::ProviderFailure => "provider_failure",
            Self::ProviderRateLimited => "provider_rate_limited",
            Self::ProviderUnavailable => "provider_unavailable",
            Self::ProviderCircuitOpen => "provider_circuit_open",
            Self::ProviderTimeout => "provider_timeout",
            Self::ProviderInvalidRequest => "provider_invalid_request",
            Self::InferenceUnavailable => "inference_unavailable",
            Self::AuthenticationUnavailable => "authentication_unavailable",
            Self::IdentityRequestInvalid => "identity_request_invalid",
            Self::IdentityUnavailable => "identity_unavailable",
            Self::ChatRequestOutOfBounds => "chat_request_out_of_bounds",
            Self::ChatRoleInvalid => "chat_role_invalid",
            Self::ChatInputBoundExceeded => "chat_input_bound_exceeded",
            Self::TemperatureInvalid => "temperature_invalid",
            Self::MaxTokensInvalid => "max_tokens_invalid",
            Self::EmbeddingRequestOutOfBounds => "embedding_request_out_of_bounds",
            Self::EmbeddingInputBoundExceeded => "embedding_input_bound_exceeded",
            Self::FileNotFound => "file_not_found",
            Self::FilePurposeInvalid => "file_purpose_invalid",
            Self::BatchNotFound => "batch_not_found",
            Self::BatchRequestInvalid => "batch_request_invalid",
            Self::BatchValidationFailed => "batch_validation_failed",
            Self::BatchStoreUnavailable => "batch_store_unavailable",
            Self::EndUserRequired => "end_user_required",
            Self::EndUserInvalid => "end_user_invalid",
            Self::EndUserNotRegistered => "end_user_not_registered",
            Self::EndUserRevoked => "end_user_revoked",
            Self::AdmissionConstraintsInvalid => "admission_constraints_invalid",
            Self::AdmissionConstraintsRequired => "admission_constraints_required",
            Self::AdmissionConstraintsUnsupported => "admission_constraints_unsupported",
            Self::EndUserVersionConflict => "end_user_version_conflict",
            Self::AdmissionDeadlineExpired => "admission_deadline_expired",
            Self::RoutingPolicyDenied => "routing_policy_denied",
            Self::ModelRestricted => "model_restricted",
            Self::ModelNotPermitted => "model_not_permitted",
            Self::SamplingInvalid => "sampling_invalid",
            Self::SamplingUnsupported => "sampling_unsupported",
            Self::ChatToolsInvalid => "chat_tools_invalid",
            Self::ToolsUnsupported => "tools_unsupported",
            Self::ChatContentInvalid => "chat_content_invalid",
            Self::ImagesUnsupported => "images_unsupported",
            Self::ImageOptionsUnsupported => "image_options_unsupported",
            Self::ImageRequestInvalid => "image_request_invalid",
            Self::AudioRequestInvalid => "audio_request_invalid",
            Self::AudioOptionsUnsupported => "audio_options_unsupported",
            Self::AudioInputUnsupported => "audio_input_unsupported",
            Self::RealtimeUnsupported => "realtime_unsupported",
            Self::RealtimeSecretInvalid => "realtime_secret_invalid",
            Self::RealtimeRequestInvalid => "realtime_request_invalid",
            Self::ResponseFormatInvalid => "response_format_invalid",
            Self::StructuredOutputUnsupported => "structured_output_unsupported",
            Self::ReasoningEffortInvalid => "reasoning_effort_invalid",
            Self::ReasoningEffortUnsupported => "reasoning_effort_unsupported",
            Self::BrowserCredentialRefused => "browser_credential_refused",
            Self::McpServerNotFound => "mcp_server_not_found",
            Self::McpSessionRequired => "mcp_session_required",
            Self::McpSessionNotFound => "mcp_session_not_found",
            Self::McpRequestInvalid => "mcp_request_invalid",
            Self::McpServerUnavailable => "mcp_server_unavailable",
            Self::McpServerTimeout => "mcp_server_timeout",
            Self::McpServerNotPermitted => "mcp_server_not_permitted",
        }
    }

    pub(crate) const fn detail(self) -> &'static str {
        match self {
            Self::AuthenticationRequired => "bearer authentication is required",
            Self::InvalidApiKey => "invalid API key",
            Self::InsufficientScope => "API key does not grant capability",
            Self::StreamResumeUnsupported => "stream resumption is not supported",
            Self::IdempotencyKeyRequired => "Idempotency-Key header is required",
            Self::IdempotencyKeyInvalid => "Idempotency-Key header is invalid",
            Self::RequestTooLarge
            | Self::UnsupportedMediaType
            | Self::RequestBodyUnprocessable
            | Self::InvalidRequestBody => "request body invalid",
            Self::ModelUnavailable => "model alias is not available for this operation",
            Self::IdempotencyInProgress => "idempotent request is already in progress",
            Self::IdempotencyConflict => "Idempotency-Key conflicts with a different request",
            Self::IdempotencyTerminal => "idempotent request is already terminal",
            Self::QuotaExceeded => {
                "the budgets covering this request cannot cover its largest possible cost"
            }
            Self::RateLimitExceeded => "request rate limit exceeded",
            Self::ConcurrencyLimitExceeded => "concurrent request limit exceeded",
            Self::AccountingBoundExceeded => "provider usage exceeded the configured route bound",
            Self::ProviderFailure => "provider request failed",
            Self::ProviderRateLimited => "provider rate limit",
            Self::ProviderUnavailable => "provider unavailable",
            Self::ProviderCircuitOpen => "provider deployment is failing; retry later",
            Self::ProviderTimeout => "provider timeout",
            Self::ProviderInvalidRequest => "provider rejected request",
            Self::InferenceUnavailable => "inference service unavailable",
            Self::AuthenticationUnavailable => "authentication service unavailable",
            Self::IdentityRequestInvalid => "identity requests take no query parameters",
            Self::IdentityUnavailable => "identity metadata unavailable",
            Self::ChatRequestOutOfBounds => "chat request is outside the supported bounds",
            Self::ChatRoleInvalid => "chat message role is invalid",
            Self::ChatInputBoundExceeded => "chat request exceeds the input bound",
            Self::TemperatureInvalid => "temperature is invalid",
            Self::MaxTokensInvalid => "max_tokens is invalid",
            Self::EmbeddingRequestOutOfBounds => {
                "embedding request is outside the supported bounds"
            }
            Self::EmbeddingInputBoundExceeded => "embedding request exceeds input bound",
            Self::FileNotFound => "file not found",
            Self::FilePurposeInvalid => "file purpose must be batch",
            Self::BatchNotFound => "batch not found",
            Self::BatchRequestInvalid => "endpoint, completion_window or metadata is invalid",
            Self::BatchValidationFailed => "the input file failed validation; see errors",
            Self::BatchStoreUnavailable => "the batch file store is not configured",
            Self::EndUserRequired => {
                "this service account requires the Gateway-End-User header naming the app's user"
            }
            Self::EndUserInvalid => {
                "the end-user ID must be 1 to 256 bytes of visible UTF-8, with no surrounding whitespace"
            }
            Self::EndUserRevoked => "the end user is revoked; new requests are not admitted",
            Self::AdmissionConstraintsInvalid => {
                "paired canonical admission constraints and an explicit end-user header are required"
            }
            Self::AdmissionConstraintsRequired => {
                "this service account requires end-user admission constraints"
            }
            Self::AdmissionConstraintsUnsupported => {
                "this operation does not support end-user admission constraints"
            }
            Self::EndUserVersionConflict => "the end-user version changed before admission",
            Self::AdmissionDeadlineExpired => {
                "the admission deadline expired or exceeds the permitted window"
            }
            Self::EndUserNotRegistered => {
                "the end user has no plan and this service account has no default plan"
            }
            Self::RoutingPolicyDenied => {
                "the organization's routing policy permits none of this model alias's deployments"
            }
            Self::SamplingInvalid => "the request's sampling options are invalid",
            Self::SamplingUnsupported => {
                "a deployment this model alias routes to cannot take a sampling option the request sets"
            }
            Self::ModelRestricted => {
                "the organization restricted the model behind this model alias: an administrator approves it again first"
            }
            Self::ModelNotPermitted => {
                "this credential may not call this model alias: an administrator changes its model access first"
            }
            Self::ChatToolsInvalid => "the request's tools, tool calls or tool results are invalid",
            Self::ToolsUnsupported => {
                "this model alias does not take tools: not every deployment it routes to is set to take them"
            }
            Self::ChatContentInvalid => "a message's content parts are invalid",
            Self::ImagesUnsupported => {
                "this model alias does not take images: not every deployment it routes to is set to take them"
            }
            Self::ImageOptionsUnsupported => {
                "this model alias does not generate images of the size and quality asked for on every deployment it routes to"
            }
            Self::ImageRequestInvalid => "the image generation request is invalid",
            Self::AudioRequestInvalid => "the audio request is invalid",
            Self::AudioOptionsUnsupported => {
                "a deployment this model alias routes to cannot serve the audio request as asked"
            }
            Self::AudioInputUnsupported => {
                "this model alias does not take audio: not every deployment it routes to is set to take it"
            }
            Self::RealtimeUnsupported => "this model alias has no realtime route",
            Self::RealtimeSecretInvalid => {
                "the realtime client secret is unknown, already used, expired, bound to another model alias, or its API key is no longer active"
            }
            Self::RealtimeRequestInvalid => "the realtime request is invalid",
            Self::ResponseFormatInvalid => "the request's response_format is invalid",
            Self::StructuredOutputUnsupported => {
                "this model alias does not take structured output: not every deployment it routes to is set to take it"
            }
            Self::ReasoningEffortInvalid => {
                "reasoning_effort must be none, minimal, low, medium, high, xhigh or max"
            }
            Self::ReasoningEffortUnsupported => {
                "this model alias does not take this reasoning_effort: not every deployment it routes to is set to take it"
            }
            Self::BrowserCredentialRefused => {
                "a request from a web page must use a browser client secret minted for this model alias and this page's origin"
            }
            Self::McpServerNotFound => "the organization's catalog has no MCP server of this name",
            Self::McpSessionRequired => {
                "the Mcp-Session-Id header is required: send initialize first and use the session id it returns"
            }
            Self::McpSessionNotFound => {
                "the MCP session is unknown, ended or expired, or was opened by another API key; send initialize again"
            }
            Self::McpRequestInvalid => "the MCP request must be one JSON-RPC 2.0 message",
            Self::McpServerUnavailable => "the MCP server could not be reached",
            Self::McpServerTimeout => "the MCP server did not answer in time",
            Self::McpServerNotPermitted => {
                "this MCP server's access policy does not let this API key's service account use it"
            }
        }
    }
}

pub(crate) fn request_id(headers: &HeaderMap) -> String {
    headers
        .get(REQUEST_ID_HEADER)
        .and_then(|value| value.to_str().ok())
        .filter(|value| value.len() <= 128 && !value.trim().is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| Uuid::new_v4().to_string())
}

pub(crate) fn correlation(value: &str) -> CorrelationId {
    Uuid::parse_str(value)
        .map(CorrelationId)
        .unwrap_or_else(|_| CorrelationId::new())
}

/// The detail of `quota_exceeded` when the key's own budget is what refuses
/// the request: its service account's budgets still have room.
pub(crate) const API_KEY_BUDGET_DETAIL: &str = "this API key's budget cannot cover the request; an organization administrator raises it in the admin console (Policies, Budgets)";

/// The detail of `quota_exceeded` when no budget covers the request.
pub(crate) const NO_BUDGET_DETAIL: &str = "no budget covers this request; an organization administrator adds one in the admin console (Policies, Budgets)";

pub(crate) fn problem(status: StatusCode, problem: ProblemCode, path: &str, id: &str) -> Response {
    problem_with_detail(status, problem, problem.detail(), path, id)
}

/// A problem whose detail is more specific than its code's usual one.
pub(crate) fn problem_with_detail(
    status: StatusCode,
    problem: ProblemCode,
    detail: &'static str,
    path: &str,
    id: &str,
) -> Response {
    problem_with_owned_detail(status, problem, detail.into(), path, id)
}

/// [`problem_with_detail`], with a detail made for the request (the field
/// a body could not be read at).
pub(crate) fn problem_with_owned_detail(
    status: StatusCode,
    problem: ProblemCode,
    detail: std::borrow::Cow<'static, str>,
    path: &str,
    id: &str,
) -> Response {
    let code = problem.code();
    let body = ProblemBody {
        kind: format!("https://gateway.invalid/problems/{code}"),
        code,
        title: status.canonical_reason().unwrap_or("Request failed"),
        status: status.as_u16(),
        detail,
        instance: path.to_owned(),
        request_id: id.to_owned(),
    };
    let mut response = (status, Json(body)).into_response();
    // The outcome label of the inference request metrics.
    response
        .extensions_mut()
        .insert(crate::metrics::ProblemCode(code));
    response.headers_mut().insert(
        CONTENT_TYPE,
        HeaderValue::from_static("application/problem+json"),
    );
    response.headers_mut().insert(
        REQUEST_ID_HEADER,
        HeaderValue::from_str(id).unwrap_or_else(|_| HeaderValue::from_static("invalid")),
    );
    response
}

/// 429 `quota_exceeded` on the end user's account (D-028): the detail names
/// the user, and `end_user`, `allowance_remaining`, `credit_balance` and
/// `currency` let the app offer an upgrade or a purchase.
pub(crate) fn end_user_quota_exceeded(
    refusal: &crate::domain::end_user::EndUserRefusal,
    path: &str,
    id: &str,
) -> Response {
    let status = StatusCode::TOO_MANY_REQUESTS;
    let code = ProblemCode::QuotaExceeded.code();
    let body = serde_json::json!({
        "type": format!("https://gateway.invalid/problems/{code}"),
        "code": code,
        "title": status.canonical_reason().unwrap_or("Request failed"),
        "status": status.as_u16(),
        "detail": format!(
            "end user {:?} has used this month's allowance and has no credits that cover this request",
            refusal.end_user
        ),
        "instance": path,
        "request_id": id,
        "end_user": refusal.end_user,
        "allowance_remaining": refusal.allowance_remaining,
        "credit_balance": refusal.credit_balance,
        "currency": refusal.currency,
    });
    let mut response = (status, Json(body)).into_response();
    response
        .extensions_mut()
        .insert(crate::metrics::ProblemCode(code));
    response.headers_mut().insert(
        CONTENT_TYPE,
        HeaderValue::from_static("application/problem+json"),
    );
    response.headers_mut().insert(
        REQUEST_ID_HEADER,
        HeaderValue::from_str(id).unwrap_or_else(|_| HeaderValue::from_static("invalid")),
    );
    response
}

/// 429 `rate_limit_exceeded` with `Retry-After`, naming the end user and
/// which of their plan's limits refused the request (D-028), so the app can
/// tell it from the organization's limits, which name no end user.
pub(crate) fn end_user_rate_limited(
    refusal: &crate::domain::end_user::EndUserRateRefusal,
    path: &str,
    id: &str,
) -> Response {
    let status = StatusCode::TOO_MANY_REQUESTS;
    let code = match refusal.limit {
        crate::domain::end_user::EndUserRateLimitKind::Concurrency => {
            ProblemCode::ConcurrencyLimitExceeded.code()
        }
        _ => ProblemCode::RateLimitExceeded.code(),
    };
    let detail = if refusal.never_fits {
        format!(
            "the fewest tokens the request can be served with (its input, any reasoning allowance and, for chat, one output token) are more than end user {:?}'s {} limit",
            refusal.end_user,
            refusal.limit.as_str()
        )
    } else {
        format!(
            "end user {:?} has reached their plan's {} limit",
            refusal.end_user,
            refusal.limit.as_str()
        )
    };
    let body = serde_json::json!({
        "type": format!("https://gateway.invalid/problems/{code}"),
        "code": code,
        "title": status.canonical_reason().unwrap_or("Request failed"),
        "status": status.as_u16(),
        "detail": detail,
        "instance": path,
        "request_id": id,
        "end_user": refusal.end_user,
        "limit": refusal.limit.as_str(),
    });
    let mut response = (status, Json(body)).into_response();
    response
        .extensions_mut()
        .insert(crate::metrics::ProblemCode(code));
    let headers = response.headers_mut();
    headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("application/problem+json"),
    );
    headers.insert(
        REQUEST_ID_HEADER,
        HeaderValue::from_str(id).unwrap_or_else(|_| HeaderValue::from_static("invalid")),
    );
    headers.insert(RETRY_AFTER, HeaderValue::from(refusal.retry_after_seconds));
    response
}

/// The request's end user (D-028): `Gateway-End-User`, or else the body's
/// `user`; the header wins where both are sent.
pub(crate) fn end_user(
    headers: &HeaderMap,
    body_user: Option<&str>,
    path: &str,
    id: &str,
) -> Result<Option<String>, Response> {
    let invalid = || {
        problem(
            StatusCode::BAD_REQUEST,
            ProblemCode::EndUserInvalid,
            path,
            id,
        )
    };
    let value = match headers.get(crate::domain::end_user::END_USER_HEADER) {
        Some(value) => Some(std::str::from_utf8(value.as_bytes()).map_err(|_| invalid())?),
        None => body_user,
    };
    value
        .map(|value| crate::domain::end_user::parse_end_user_id(value).map_err(|_| invalid()))
        .transpose()
}

/// 429 with `Retry-After`: the whole seconds until the gateway would admit
/// the request. `scope` names the level of the policy that refused it
/// (`organization`, `team`, `service-account` or `api-key`) and `limit`
/// which of its limits (`requests_per_minute`, `tokens_per_minute` or
/// `max_concurrent`), as an end user's refusal names their plan's.
pub(crate) fn rate_limited(
    breach: crate::persistence::rate_limits::RateLimitBreach,
    path: &str,
    id: &str,
) -> Response {
    let code = match breach.kind {
        RateLimitKind::RequestsPerMinute | RateLimitKind::TokensPerMinute => {
            ProblemCode::RateLimitExceeded
        }
        RateLimitKind::Concurrency => ProblemCode::ConcurrencyLimitExceeded,
    };
    let level = match breach.scope {
        "team" => "the team's",
        "service-account" => "the service account's",
        "api-key" => "the API key's",
        _ => "the organization's",
    };
    let detail = if breach.never_fits {
        format!(
            "the fewest tokens the request can be served with (its input, any reasoning allowance and, for chat, one output token) are more than {level} {} limit",
            breach.kind.as_str()
        )
    } else {
        format!("{level} {} limit is reached", breach.kind.as_str())
    };
    let status = StatusCode::TOO_MANY_REQUESTS;
    let body = serde_json::json!({
        "type": format!("https://gateway.invalid/problems/{}", code.code()),
        "code": code.code(),
        "title": status.canonical_reason().unwrap_or("Request failed"),
        "status": status.as_u16(),
        "detail": detail,
        "instance": path,
        "request_id": id,
        "scope": breach.scope,
        "limit": breach.kind.as_str(),
    });
    let mut response = (status, Json(body)).into_response();
    response
        .extensions_mut()
        .insert(crate::metrics::ProblemCode(code.code()));
    let headers = response.headers_mut();
    headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("application/problem+json"),
    );
    headers.insert(
        REQUEST_ID_HEADER,
        HeaderValue::from_str(id).unwrap_or_else(|_| HeaderValue::from_static("invalid")),
    );
    headers.insert(RETRY_AFTER, HeaderValue::from(breach.retry_after_seconds));
    response
}

pub(crate) fn body_rejection(
    rejection: axum::extract::rejection::JsonRejection,
    path: &str,
    id: &str,
) -> Response {
    let status = rejection.status();
    let code = match status {
        StatusCode::PAYLOAD_TOO_LARGE => ProblemCode::RequestTooLarge,
        StatusCode::UNSUPPORTED_MEDIA_TYPE => ProblemCode::UnsupportedMediaType,
        StatusCode::UNPROCESSABLE_ENTITY => ProblemCode::RequestBodyUnprocessable,
        _ => ProblemCode::InvalidRequestBody,
    };
    match rejection {
        axum::extract::rejection::JsonRejection::JsonDataError(error) => problem_with_owned_detail(
            status,
            code,
            body_error_detail(&error.body_text()).into(),
            path,
            id,
        ),
        _ => problem(status, code, path, id),
    }
}

/// The most of a body's deserialization error a problem's detail repeats.
const MAX_BODY_ERROR_DETAIL_CHARS: usize = 300;

/// What a JSON body that parsed but did not fit the request says, naming
/// the field (`messages[0]: unknown field \`name\` …`), so a client learns
/// which field it sent that the gateway cannot take (D-049). The error
/// names fields and types; it may quote a value the caller sent, so it is
/// bounded, and only the caller sees it.
pub(crate) fn body_error_detail(text: &str) -> String {
    let text = text
        .strip_prefix("Failed to deserialize the JSON body into the target type: ")
        .unwrap_or(text);
    let text = text.split(" at line ").next().unwrap_or(text);
    let mut detail = String::from("request body invalid: ");
    if text.chars().count() > MAX_BODY_ERROR_DETAIL_CHARS {
        detail.extend(text.chars().take(MAX_BODY_ERROR_DETAIL_CHARS));
        detail.push('…');
    } else {
        detail.push_str(text);
    }
    detail
}
fn provider_problem(error: &ProviderError, path: &str, id: &str) -> Response {
    let (status, code) = match error.category() {
        crate::domain::inference::ProviderErrorCategory::RateLimited => (
            StatusCode::TOO_MANY_REQUESTS,
            ProblemCode::ProviderRateLimited,
        ),
        crate::domain::inference::ProviderErrorCategory::Unavailable => (
            StatusCode::SERVICE_UNAVAILABLE,
            ProblemCode::ProviderUnavailable,
        ),
        crate::domain::inference::ProviderErrorCategory::Timeout => {
            (StatusCode::GATEWAY_TIMEOUT, ProblemCode::ProviderTimeout)
        }
        crate::domain::inference::ProviderErrorCategory::InvalidRequest => (
            StatusCode::UNPROCESSABLE_ENTITY,
            ProblemCode::ProviderInvalidRequest,
        ),
        _ => (StatusCode::BAD_GATEWAY, ProblemCode::ProviderFailure),
    };
    let mut response = problem(status, code, path, id);
    // Pass on the provider's requested wait, in whole seconds rounded up.
    if matches!(
        status,
        StatusCode::TOO_MANY_REQUESTS | StatusCode::SERVICE_UNAVAILABLE
    ) && let Some(wait) = error.retry_after()
    {
        let seconds = wait.as_secs() + u64::from(wait.subsec_nanos() > 0);
        response
            .headers_mut()
            .insert(RETRY_AFTER, HeaderValue::from(seconds.max(1)));
    }
    response
}
#[cfg(test)]
#[tokio::test]
async fn no_budget_keeps_quota_exceeded_and_says_why() {
    use crate::application::AccountingServiceError;
    use crate::persistence::AccountingStoreError;
    let body = |error| async move {
        let response = accounting_error(
            InferenceFacadeError::Accounting(AccountingServiceError::Store(error)),
            CHAT_PATH,
            "id",
        );
        assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        serde_json::from_slice::<serde_json::Value>(&bytes).unwrap()
    };
    let none = body(AccountingStoreError::NoBudget).await;
    assert_eq!(none["code"], "quota_exceeded");
    assert_eq!(none["detail"], NO_BUDGET_DETAIL);
    let spent = body(AccountingStoreError::QuotaExceeded).await;
    assert_eq!(spent["code"], "quota_exceeded");
    assert_ne!(spent["detail"], NO_BUDGET_DETAIL);
    let key = body(AccountingStoreError::ApiKeyBudgetExceeded).await;
    assert_eq!(key["code"], "quota_exceeded");
    assert_eq!(key["detail"], API_KEY_BUDGET_DETAIL);
}

#[cfg(test)]
#[test]
fn provider_problems_pass_on_retry_after() {
    use crate::domain::inference::ProviderErrorCategory;
    let error = |category, wait: Option<std::time::Duration>| {
        ProviderError::from_parts(category, None, None, Some(429), None, wait, None).unwrap()
    };
    let response = provider_problem(
        &error(
            ProviderErrorCategory::RateLimited,
            Some(std::time::Duration::from_millis(2_500)),
        ),
        CHAT_PATH,
        "id",
    );
    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(response.headers()[RETRY_AFTER], "3");
    let response = provider_problem(
        &error(ProviderErrorCategory::RateLimited, None),
        CHAT_PATH,
        "id",
    );
    assert!(response.headers().get(RETRY_AFTER).is_none());
    let response = provider_problem(
        &error(
            ProviderErrorCategory::InvalidRequest,
            Some(std::time::Duration::from_secs(5)),
        ),
        CHAT_PATH,
        "id",
    );
    assert!(response.headers().get(RETRY_AFTER).is_none());
}

pub(crate) fn provider_event_code(
    category: crate::domain::inference::ProviderErrorCategory,
) -> (&'static str, u16) {
    match category {
        crate::domain::inference::ProviderErrorCategory::RateLimited => (
            "provider_rate_limited",
            StatusCode::TOO_MANY_REQUESTS.as_u16(),
        ),
        crate::domain::inference::ProviderErrorCategory::Unavailable => (
            "provider_unavailable",
            StatusCode::SERVICE_UNAVAILABLE.as_u16(),
        ),
        crate::domain::inference::ProviderErrorCategory::Timeout => {
            ("provider_timeout", StatusCode::GATEWAY_TIMEOUT.as_u16())
        }
        crate::domain::inference::ProviderErrorCategory::InvalidRequest => (
            "provider_invalid_request",
            StatusCode::UNPROCESSABLE_ENTITY.as_u16(),
        ),
        _ => ("provider_failure", StatusCode::BAD_GATEWAY.as_u16()),
    }
}

pub(crate) fn unauthorized(code: ProblemCode, path: &str, id: &str) -> Response {
    let mut response = problem(StatusCode::UNAUTHORIZED, code, path, id);
    response
        .headers_mut()
        .insert("www-authenticate", HeaderValue::from_static("Bearer"));
    response
}
pub(crate) async fn authenticate(
    state: &AppState,
    headers: &HeaderMap,
    scopes: &[ApiKeyScope],
    id: &str,
    path: &str,
) -> Result<VerifiedIdentity, Response> {
    let mut identity = authenticate_bearer(state, headers, scopes, id, path).await?;
    identity.admission_constraints = admission_constraints(headers, path, id)?;
    Ok(identity)
}

pub(crate) async fn authenticate_bearer(
    state: &AppState,
    headers: &HeaderMap,
    scopes: &[ApiKeyScope],
    id: &str,
    path: &str,
) -> Result<VerifiedIdentity, Response> {
    let Some(value) = headers
        .get("authorization")
        .and_then(|value| value.to_str().ok())
    else {
        return Err(unauthorized(ProblemCode::AuthenticationRequired, path, id));
    };
    let Some((scheme, token)) = value.split_once(char::is_whitespace) else {
        return Err(unauthorized(ProblemCode::AuthenticationRequired, path, id));
    };
    if !scheme.eq_ignore_ascii_case("Bearer")
        || token.is_empty()
        || token.chars().any(char::is_whitespace)
        || !token.starts_with("gw_")
    {
        return Err(unauthorized(ProblemCode::InvalidApiKey, path, id));
    }
    match state.identity().authenticate_bearer_key(token).await {
        Ok(Some(identity)) if scopes.iter().any(|scope| identity.scopes.contains(scope)) => {
            Ok(identity)
        }
        Ok(Some(_identity)) => Err(problem(
            StatusCode::FORBIDDEN,
            ProblemCode::InsufficientScope,
            path,
            id,
        )),
        Ok(None) => Err(unauthorized(ProblemCode::InvalidApiKey, path, id)),
        Err(_) => Err(problem(
            StatusCode::SERVICE_UNAVAILABLE,
            ProblemCode::AuthenticationUnavailable,
            path,
            id,
        )),
    }
}
/// Optional on these native operations only. Other protocols fail closed when
/// constraints are requested instead of silently dropping the request binding.
pub(crate) fn admission_constraints(
    headers: &HeaderMap,
    path: &str,
    id: &str,
) -> Result<Option<crate::domain::end_user::EndUserAdmissionConstraints>, Response> {
    use crate::domain::end_user::{
        ADMISSION_DEADLINE_HEADER, END_USER_HEADER, END_USER_VERSION_HEADER,
        EndUserAdmissionConstraints,
    };
    if !headers.contains_key(END_USER_VERSION_HEADER)
        && !headers.contains_key(ADMISSION_DEADLINE_HEADER)
    {
        return Ok(None);
    }
    if ![CHAT_PATH, STREAM_PATH, EMBEDDINGS_PATH].contains(&path) {
        return Err(problem(
            StatusCode::UNPROCESSABLE_ENTITY,
            ProblemCode::AdmissionConstraintsUnsupported,
            path,
            id,
        ));
    }
    let invalid = || {
        problem(
            StatusCode::BAD_REQUEST,
            ProblemCode::AdmissionConstraintsInvalid,
            path,
            id,
        )
    };
    if headers.get_all(END_USER_VERSION_HEADER).iter().count() != 1
        || headers.get_all(ADMISSION_DEADLINE_HEADER).iter().count() != 1
        || headers.get_all(END_USER_HEADER).iter().count() != 1
    {
        return Err(invalid());
    }
    end_user(headers, None, path, id)?.ok_or_else(invalid)?;
    let version = headers
        .get(END_USER_VERSION_HEADER)
        .and_then(|v| v.to_str().ok())
        .ok_or_else(invalid)?;
    let deadline = headers
        .get(ADMISSION_DEADLINE_HEADER)
        .and_then(|v| v.to_str().ok())
        .ok_or_else(invalid)?;
    EndUserAdmissionConstraints::parse(version, deadline)
        .map(Some)
        .ok_or_else(invalid)
}

#[cfg(test)]
mod admission_constraint_tests {
    use super::*;
    use crate::domain::end_user::{ADMISSION_DEADLINE_HEADER, END_USER_VERSION_HEADER};
    #[test]
    fn constraints_are_paired_explicit_and_not_accepted_on_unsupported_protocols() {
        let mut headers = HeaderMap::new();
        assert_eq!(
            admission_constraints(&headers, CHAT_PATH, "r").unwrap(),
            None
        );
        headers.insert(END_USER_VERSION_HEADER, HeaderValue::from_static("1"));
        assert_eq!(
            admission_constraints(&headers, CHAT_PATH, "r")
                .unwrap_err()
                .status(),
            400
        );
        headers.insert(
            ADMISSION_DEADLINE_HEADER,
            HeaderValue::from_static("1796760000000"),
        );
        assert_eq!(
            admission_constraints(&headers, CHAT_PATH, "r")
                .unwrap_err()
                .status(),
            400
        );
        headers.insert("gateway-end-user", HeaderValue::from_static("opaque-user"));
        assert_eq!(
            admission_constraints(&headers, CHAT_PATH, "r")
                .unwrap()
                .unwrap()
                .expected_version,
            1
        );
        assert!(
            admission_constraints(&headers, STREAM_PATH, "r")
                .unwrap()
                .is_some()
        );
        assert!(
            admission_constraints(&headers, EMBEDDINGS_PATH, "r")
                .unwrap()
                .is_some()
        );
        assert_eq!(
            admission_constraints(&headers, IMAGE_GENERATIONS_PATH, "r")
                .unwrap_err()
                .status(),
            422
        );
        headers.append(END_USER_VERSION_HEADER, HeaderValue::from_static("1"));
        assert_eq!(
            admission_constraints(&headers, CHAT_PATH, "r")
                .unwrap_err()
                .status(),
            400
        );
    }
}
/// The request's idempotency key: the `Idempotency-Key` header, or, when it
/// is missing and `identity`'s key generates one (D-048), `auto-<uuid v4>`,
/// so the request (and any retry of it) is served as a new request.
pub(crate) fn idempotency(
    headers: &HeaderMap,
    identity: &VerifiedIdentity,
    id: &str,
    path: &str,
) -> Result<String, Response> {
    idempotency_key(headers, identity.idempotency, id, path)
}

/// [`idempotency`] for a key's `setting`. A key the client sends is always
/// validated and honored: an empty or over-255-byte one is refused, never
/// replaced.
pub(crate) fn idempotency_key(
    headers: &HeaderMap,
    setting: ApiKeyIdempotency,
    id: &str,
    path: &str,
) -> Result<String, Response> {
    let Some(value) = headers.get(IDEMPOTENCY_HEADER) else {
        return match setting {
            ApiKeyIdempotency::Generated => Ok(format!("auto-{}", Uuid::new_v4())),
            ApiKeyIdempotency::Required => Err(problem(
                StatusCode::BAD_REQUEST,
                ProblemCode::IdempotencyKeyRequired,
                path,
                id,
            )),
        };
    };
    let Ok(value) = value.to_str() else {
        return Err(problem(
            StatusCode::BAD_REQUEST,
            ProblemCode::IdempotencyKeyRequired,
            path,
            id,
        ));
    };
    if value.trim().is_empty() || value.len() > 255 {
        return Err(problem(
            StatusCode::BAD_REQUEST,
            ProblemCode::IdempotencyKeyInvalid,
            path,
            id,
        ));
    }
    Ok(value.to_owned())
}

#[cfg(test)]
mod idempotency_tests {
    use super::*;
    use crate::domain::identity::{OrganizationId, ServiceAccountId};
    use http_body_util::BodyExt;

    fn identity(setting: ApiKeyIdempotency) -> VerifiedIdentity {
        VerifiedIdentity {
            admission_constraints: None,
            model_access: Default::default(),
            organization_id: OrganizationId::new(),
            service_account_id: ServiceAccountId::new(),
            team_id: None,
            api_key_id: None,
            scopes: vec![ApiKeyScope::Inference],
            end_user: None,
            idempotency: setting,
        }
    }

    /// The status and problem code of a refusal.
    async fn refusal(response: Response) -> (StatusCode, String) {
        let status = response.status();
        let body = response.into_body().collect().await.unwrap().to_bytes();
        let body: Value = serde_json::from_slice(&body).unwrap();
        (status, body["code"].as_str().unwrap_or_default().to_owned())
    }

    fn with_key(value: HeaderValue) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(IDEMPOTENCY_HEADER, value);
        headers
    }

    #[tokio::test]
    async fn a_required_key_still_refuses_a_missing_header() {
        let refused = idempotency(
            &HeaderMap::new(),
            &identity(ApiKeyIdempotency::Required),
            "r",
            CHAT_PATH,
        )
        .unwrap_err();
        assert_eq!(
            refusal(refused).await,
            (StatusCode::BAD_REQUEST, "idempotency_key_required".into())
        );
        // A header that is not visible ASCII reads as missing, as before.
        let unreadable = with_key(HeaderValue::from_bytes(b"caf\xe9").unwrap());
        let refused =
            idempotency_key(&unreadable, ApiKeyIdempotency::Required, "r", CHAT_PATH).unwrap_err();
        assert_eq!(
            refusal(refused).await,
            (StatusCode::BAD_REQUEST, "idempotency_key_required".into())
        );
    }

    #[test]
    fn a_generating_key_makes_a_fresh_auto_key_when_none_is_sent() {
        let identity = identity(ApiKeyIdempotency::Generated);
        let first = idempotency(&HeaderMap::new(), &identity, "r", CHAT_PATH).unwrap();
        let second = idempotency(&HeaderMap::new(), &identity, "r", CHAT_PATH).unwrap();
        assert_ne!(first, second);
        let uuid = first.strip_prefix("auto-").expect("an auto- key");
        assert_eq!(Uuid::parse_str(uuid).unwrap().get_version_num(), 4);
    }

    #[tokio::test]
    async fn a_sent_key_is_honored_and_validated_whatever_the_setting() {
        for setting in [ApiKeyIdempotency::Required, ApiKeyIdempotency::Generated] {
            let sent = with_key(HeaderValue::from_static("client-key-1"));
            assert_eq!(
                idempotency_key(&sent, setting, "r", CHAT_PATH).unwrap(),
                "client-key-1"
            );
            let longest = with_key(HeaderValue::from_str(&"k".repeat(255)).unwrap());
            assert_eq!(
                idempotency_key(&longest, setting, "r", CHAT_PATH)
                    .unwrap()
                    .len(),
                255
            );
            for invalid in [" ".to_owned(), "k".repeat(256)] {
                let headers = with_key(HeaderValue::from_str(&invalid).unwrap());
                let refused = idempotency_key(&headers, setting, "r", CHAT_PATH).unwrap_err();
                assert_eq!(
                    refusal(refused).await,
                    (StatusCode::BAD_REQUEST, "idempotency_key_invalid".into())
                );
            }
        }
    }
}

impl From<RequestBoundError> for ProblemCode {
    fn from(error: RequestBoundError) -> Self {
        match error {
            RequestBoundError::ChatRequestOutOfBounds => Self::ChatRequestOutOfBounds,
            RequestBoundError::ChatRoleInvalid => Self::ChatRoleInvalid,
            RequestBoundError::ChatInputBoundExceeded => Self::ChatInputBoundExceeded,
            RequestBoundError::TemperatureInvalid => Self::TemperatureInvalid,
            RequestBoundError::MaxTokensInvalid => Self::MaxTokensInvalid,
            RequestBoundError::EmbeddingRequestOutOfBounds => Self::EmbeddingRequestOutOfBounds,
            RequestBoundError::EmbeddingInputBoundExceeded => Self::EmbeddingInputBoundExceeded,
            RequestBoundError::ChatToolsInvalid(_) => Self::ChatToolsInvalid,
            RequestBoundError::ChatContentInvalid(_) => Self::ChatContentInvalid,
            RequestBoundError::ResponseFormatInvalid(_) => Self::ResponseFormatInvalid,
            RequestBoundError::SamplingInvalid(_) => Self::SamplingInvalid,
            RequestBoundError::ReasoningEffortInvalid => Self::ReasoningEffortInvalid,
        }
    }
}

/// The request `body` asks for, or the 422 problem that says why it is out
/// of bounds.
pub(crate) fn chat_request(
    body: ChatBody,
    path: &str,
    id: &str,
) -> Result<(String, ChatRequest), Response> {
    crate::domain::public_request::chat_request(body).map_err(|error| match error {
        RequestBoundError::ChatToolsInvalid(detail) => problem_with_detail(
            StatusCode::UNPROCESSABLE_ENTITY,
            ProblemCode::ChatToolsInvalid,
            detail,
            path,
            id,
        ),
        RequestBoundError::ChatContentInvalid(detail) => problem_with_detail(
            StatusCode::UNPROCESSABLE_ENTITY,
            ProblemCode::ChatContentInvalid,
            detail,
            path,
            id,
        ),
        RequestBoundError::ResponseFormatInvalid(detail) => problem_with_detail(
            StatusCode::UNPROCESSABLE_ENTITY,
            ProblemCode::ResponseFormatInvalid,
            detail,
            path,
            id,
        ),
        RequestBoundError::SamplingInvalid(detail) => problem_with_detail(
            StatusCode::UNPROCESSABLE_ENTITY,
            ProblemCode::SamplingInvalid,
            detail,
            path,
            id,
        ),
        other => problem(StatusCode::UNPROCESSABLE_ENTITY, other.into(), path, id),
    })
}

pub(crate) fn embedding_request(
    body: EmbeddingBody,
) -> Result<(String, EmbeddingRequest), ProblemCode> {
    crate::domain::public_request::embedding_request(body).map_err(Into::into)
}

pub(crate) fn accounting_error(error: InferenceFacadeError, path: &str, id: &str) -> Response {
    match error {
        InferenceFacadeError::CircuitOpen {
            retry_after_seconds,
        } => {
            let mut response = problem(
                StatusCode::SERVICE_UNAVAILABLE,
                ProblemCode::ProviderCircuitOpen,
                path,
                id,
            );
            response
                .headers_mut()
                .insert(RETRY_AFTER, HeaderValue::from(retry_after_seconds));
            response
        }
        InferenceFacadeError::UnknownModel => problem(
            StatusCode::NOT_FOUND,
            ProblemCode::ModelUnavailable,
            path,
            id,
        ),
        InferenceFacadeError::ToolsUnsupported(detail) => problem_with_detail(
            StatusCode::UNPROCESSABLE_ENTITY,
            ProblemCode::ToolsUnsupported,
            detail,
            path,
            id,
        ),
        InferenceFacadeError::SamplingUnsupported(detail) => problem_with_detail(
            StatusCode::UNPROCESSABLE_ENTITY,
            ProblemCode::SamplingUnsupported,
            detail,
            path,
            id,
        ),
        InferenceFacadeError::ImagesUnsupported => problem(
            StatusCode::UNPROCESSABLE_ENTITY,
            ProblemCode::ImagesUnsupported,
            path,
            id,
        ),
        InferenceFacadeError::StructuredOutputUnsupported => problem(
            StatusCode::UNPROCESSABLE_ENTITY,
            ProblemCode::StructuredOutputUnsupported,
            path,
            id,
        ),
        InferenceFacadeError::ReasoningEffortUnsupported => problem(
            StatusCode::UNPROCESSABLE_ENTITY,
            ProblemCode::ReasoningEffortUnsupported,
            path,
            id,
        ),
        InferenceFacadeError::ImageOptionsUnsupported => problem(
            StatusCode::UNPROCESSABLE_ENTITY,
            ProblemCode::ImageOptionsUnsupported,
            path,
            id,
        ),
        InferenceFacadeError::AudioInputUnsupported => problem(
            StatusCode::UNPROCESSABLE_ENTITY,
            ProblemCode::AudioInputUnsupported,
            path,
            id,
        ),
        InferenceFacadeError::AudioOptionsUnsupported(detail) => problem_with_detail(
            StatusCode::UNPROCESSABLE_ENTITY,
            ProblemCode::AudioOptionsUnsupported,
            detail,
            path,
            id,
        ),
        InferenceFacadeError::RoutingPolicyDenied => problem(
            StatusCode::FORBIDDEN,
            ProblemCode::RoutingPolicyDenied,
            path,
            id,
        ),
        InferenceFacadeError::ModelRestricted => problem(
            StatusCode::FORBIDDEN,
            ProblemCode::ModelRestricted,
            path,
            id,
        ),
        // Names the alias the request asked for, never the lists (D-056).
        InferenceFacadeError::ModelNotPermitted(alias) => problem_with_owned_detail(
            StatusCode::FORBIDDEN,
            ProblemCode::ModelNotPermitted,
            format!(
                "this credential may not call model alias {}: an administrator changes its model access first",
                alias.chars().take(128).collect::<String>()
            )
            .into(),
            path,
            id,
        ),
        InferenceFacadeError::InsufficientScope => problem(
            StatusCode::FORBIDDEN,
            ProblemCode::InsufficientScope,
            path,
            id,
        ),
        InferenceFacadeError::Catalog(_) => problem(
            StatusCode::SERVICE_UNAVAILABLE,
            ProblemCode::InferenceUnavailable,
            path,
            id,
        ),
        InferenceFacadeError::Accounting(
            crate::application::AccountingServiceError::AlreadyClaimed,
        ) => problem(
            StatusCode::CONFLICT,
            ProblemCode::IdempotencyInProgress,
            path,
            id,
        ),
        InferenceFacadeError::Accounting(crate::application::AccountingServiceError::Store(
            crate::persistence::AccountingStoreError::IdempotencyConflict,
        )) => problem(
            StatusCode::CONFLICT,
            ProblemCode::IdempotencyConflict,
            path,
            id,
        ),
        InferenceFacadeError::Accounting(crate::application::AccountingServiceError::Store(
            crate::persistence::AccountingStoreError::NotClaimable
            | crate::persistence::AccountingStoreError::AdmissionReceiptRetained,
        )) => problem(
            StatusCode::CONFLICT,
            ProblemCode::IdempotencyTerminal,
            path,
            id,
        ),
        InferenceFacadeError::Accounting(crate::application::AccountingServiceError::Store(
            crate::persistence::AccountingStoreError::RateLimited(breach),
        )) => rate_limited(breach, path, id),
        InferenceFacadeError::Accounting(crate::application::AccountingServiceError::Store(
            crate::persistence::AccountingStoreError::EndUserRequired,
        )) => problem(
            StatusCode::BAD_REQUEST,
            ProblemCode::EndUserRequired,
            path,
            id,
        ),
        InferenceFacadeError::Accounting(crate::application::AccountingServiceError::Store(
            crate::persistence::AccountingStoreError::EndUserRevoked,
        )) => problem(StatusCode::FORBIDDEN, ProblemCode::EndUserRevoked, path, id),
        InferenceFacadeError::Accounting(crate::application::AccountingServiceError::Store(
            crate::persistence::AccountingStoreError::AdmissionConstraintsRequired,
        )) => problem(
            StatusCode::FORBIDDEN,
            ProblemCode::AdmissionConstraintsRequired,
            path,
            id,
        ),
        InferenceFacadeError::Accounting(crate::application::AccountingServiceError::Store(
            crate::persistence::AccountingStoreError::EndUserVersionConflict,
        )) => problem(
            StatusCode::CONFLICT,
            ProblemCode::EndUserVersionConflict,
            path,
            id,
        ),
        InferenceFacadeError::Accounting(crate::application::AccountingServiceError::Store(
            crate::persistence::AccountingStoreError::AdmissionDeadlineExpired,
        )) => problem(
            StatusCode::CONFLICT,
            ProblemCode::AdmissionDeadlineExpired,
            path,
            id,
        ),
        InferenceFacadeError::Accounting(crate::application::AccountingServiceError::Store(
            crate::persistence::AccountingStoreError::EndUserNotRegistered,
        )) => problem(
            StatusCode::FORBIDDEN,
            ProblemCode::EndUserNotRegistered,
            path,
            id,
        ),
        InferenceFacadeError::Accounting(crate::application::AccountingServiceError::Store(
            crate::persistence::AccountingStoreError::EndUserQuotaExceeded(refusal),
        )) => end_user_quota_exceeded(&refusal, path, id),
        InferenceFacadeError::Accounting(crate::application::AccountingServiceError::Store(
            crate::persistence::AccountingStoreError::EndUserRateLimited(refusal),
        )) => end_user_rate_limited(&refusal, path, id),
        InferenceFacadeError::Accounting(crate::application::AccountingServiceError::Store(
            crate::persistence::AccountingStoreError::QuotaExceeded,
        )) => problem(
            StatusCode::TOO_MANY_REQUESTS,
            ProblemCode::QuotaExceeded,
            path,
            id,
        ),
        InferenceFacadeError::Accounting(crate::application::AccountingServiceError::Store(
            crate::persistence::AccountingStoreError::ApiKeyBudgetExceeded,
        )) => problem_with_detail(
            StatusCode::TOO_MANY_REQUESTS,
            ProblemCode::QuotaExceeded,
            API_KEY_BUDGET_DETAIL,
            path,
            id,
        ),
        // The same code (a budget cannot cover the request), with the
        // reason: a new organization has none until an administrator adds
        // one.
        InferenceFacadeError::Accounting(crate::application::AccountingServiceError::Store(
            crate::persistence::AccountingStoreError::NoBudget,
        )) => problem_with_detail(
            StatusCode::TOO_MANY_REQUESTS,
            ProblemCode::QuotaExceeded,
            NO_BUDGET_DETAIL,
            path,
            id,
        ),
        InferenceFacadeError::Accounting(
            crate::application::AccountingServiceError::InputBoundExceeded,
        ) => problem(
            StatusCode::UNPROCESSABLE_ENTITY,
            ProblemCode::AccountingBoundExceeded,
            path,
            id,
        ),
        InferenceFacadeError::Accounting(crate::application::AccountingServiceError::Store(
            crate::persistence::AccountingStoreError::BoundExceeded,
        )) => problem(
            StatusCode::UNPROCESSABLE_ENTITY,
            ProblemCode::AccountingBoundExceeded,
            path,
            id,
        ),
        InferenceFacadeError::Accounting(crate::application::AccountingServiceError::Provider(
            error,
        )) => provider_problem(&error, path, id),
        InferenceFacadeError::Accounting(_) => problem(
            StatusCode::SERVICE_UNAVAILABLE,
            ProblemCode::InferenceUnavailable,
            path,
            id,
        ),
    }
}

/// One model in OpenAI's listing shape, with what the gateway adds.
#[derive(Serialize)]
struct ModelResponse {
    id: String,
    object: &'static str,
    /// OpenAI's field; the gateway has no creation time for an alias.
    created: i64,
    owned_by: &'static str,
    /// The operations the alias serves for this key (gateway extension).
    operations: Vec<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_output_tokens: Option<u32>,
}

impl From<crate::application::inference::ListedModel> for ModelResponse {
    fn from(model: crate::application::inference::ListedModel) -> Self {
        Self {
            id: model.name,
            object: "model",
            created: 0,
            owned_by: "gateway",
            operations: model.operations,
            max_output_tokens: model.max_output_tokens,
        }
    }
}

#[derive(Serialize)]
struct ModelListResponse {
    object: &'static str,
    data: Vec<ModelResponse>,
}

/// `GET /api/inference/v1/models`: the aliases the key may call, in
/// OpenAI's list shape. Nothing is held or charged.
pub async fn models(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let id = request_id(&headers);
    let identity = match authenticate(
        &state,
        &headers,
        &[ApiKeyScope::Inference, ApiKeyScope::Embeddings],
        &id,
        MODELS_PATH,
    )
    .await
    {
        Ok(identity) => identity,
        Err(response) => return response,
    };
    let data = state
        .inference()
        .models(&identity)
        .await
        .into_iter()
        .map(ModelResponse::from)
        .collect();
    with_id(
        Json(ModelListResponse {
            object: "list",
            data,
        })
        .into_response(),
        &id,
    )
}

/// `GET /api/inference/v1/models/{model}`: one alias the key may call.
pub async fn model(
    State(state): State<AppState>,
    axum::extract::Path(name): axum::extract::Path<String>,
    headers: HeaderMap,
) -> Response {
    let id = request_id(&headers);
    let identity = match authenticate(
        &state,
        &headers,
        &[ApiKeyScope::Inference, ApiKeyScope::Embeddings],
        &id,
        MODEL_PATH,
    )
    .await
    {
        Ok(identity) => identity,
        Err(response) => return response,
    };
    match state
        .inference()
        .models(&identity)
        .await
        .into_iter()
        .find(|model| model.name == name)
    {
        Some(model) => with_id(Json(ModelResponse::from(model)).into_response(), &id),
        None => problem(
            StatusCode::NOT_FOUND,
            ProblemCode::ModelUnavailable,
            MODEL_PATH,
            &id,
        ),
    }
}

fn with_id(mut response: Response, id: &str) -> Response {
    if let Ok(value) = HeaderValue::from_str(id) {
        response.headers_mut().insert(REQUEST_ID_HEADER, value);
    }
    response
}

pub async fn chat(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Result<JsonExtractor<ChatBody>, axum::extract::rejection::JsonRejection>,
) -> Response {
    let id = request_id(&headers);
    let path = CHAT_PATH;
    let identity = match authenticate(&state, &headers, &[ApiKeyScope::Inference], &id, path).await
    {
        Ok(identity) => identity,
        Err(response) => return response,
    };
    let key = match idempotency(&headers, &identity, &id, path) {
        Ok(key) => key,
        Err(response) => return response,
    };
    let body = match body {
        Ok(Json(body)) => body,
        Err(rejection) => return body_rejection(rejection, path, &id),
    };
    let identity = match end_user(&headers, body.user.as_deref(), path, &id) {
        Ok(end_user) => VerifiedIdentity {
            end_user,
            ..identity
        },
        Err(response) => return response,
    };
    // `stream: true` answers in OpenAI's streaming format (D-049).
    let openai_stream = body.stream.unwrap_or(false).then(|| {
        body.stream_options
            .as_ref()
            .and_then(|options| options.include_usage)
            .unwrap_or(false)
    });
    let (alias, request) = match chat_request(body, path, &id) {
        Ok(value) => value,
        Err(response) => return response,
    };
    if let Some(include_usage) = openai_stream {
        let (stream, cache) = match state
            .inference()
            .chat_stream_cached(
                &identity,
                &alias,
                request,
                &key,
                correlation(&id),
                cache_allowed(&headers),
            )
            .await
        {
            Ok(value) => value,
            Err(error) => return accounting_error(error, path, &id),
        };
        let mut chunks = super::openai_stream::OpenAiChunks::new(&id, alias, include_usage);
        let stream = CountedStream::new(stream)
            .map(move |event| Ok::<Bytes, Infallible>(Bytes::from(chunks.event(event))));
        let mut response = event_stream_response(Body::from_stream(stream), &id);
        set_cache_header(&mut response, &cache);
        // The stream counts its own outcome when it ends (CountedStream);
        // naming the operation keeps the HTTP tracker from counting a chat.
        response
            .extensions_mut()
            .insert(crate::metrics::InferenceOperation("chat_stream"));
        return response;
    }
    match state
        .inference()
        .chat_cached(
            &identity,
            &alias,
            request,
            &key,
            correlation(&id),
            cache_allowed(&headers),
        )
        .await
    {
        Ok((response, cache)) => {
            let payload = ChatBodyResponse {
                id: id.clone(),
                object: "chat.completion",
                created: chrono::Utc::now().timestamp(),
                model: alias,
                choices: response.choices().iter().map(choice_response).collect(),
                usage: response.usage().map(|value| usage_response(value.usage())),
                cache: match &cache {
                    CacheStatus::Hit(hit) => Some(hit.clone()),
                    _ => None,
                },
            };
            let mut result = Json(payload).into_response();
            result
                .headers_mut()
                .insert(REQUEST_ID_HEADER, HeaderValue::from_str(&id).unwrap());
            set_cache_header(&mut result, &cache);
            result
        }
        Err(error) => accounting_error(error, path, &id),
    }
}

pub async fn embeddings(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Result<JsonExtractor<EmbeddingBody>, axum::extract::rejection::JsonRejection>,
) -> Response {
    let id = request_id(&headers);
    let path = EMBEDDINGS_PATH;
    let identity = match authenticate(&state, &headers, &[ApiKeyScope::Embeddings], &id, path).await
    {
        Ok(identity) => identity,
        Err(response) => return response,
    };
    let key = match idempotency(&headers, &identity, &id, path) {
        Ok(key) => key,
        Err(response) => return response,
    };
    let body = match body {
        Ok(Json(body)) => body,
        Err(rejection) => return body_rejection(rejection, path, &id),
    };
    let identity = match end_user(&headers, body.user.as_deref(), path, &id) {
        Ok(end_user) => VerifiedIdentity {
            end_user,
            ..identity
        },
        Err(response) => return response,
    };
    let (alias, request) = match embedding_request(body) {
        Ok(value) => value,
        Err(code) => return problem(StatusCode::UNPROCESSABLE_ENTITY, code, path, &id),
    };
    match state
        .inference()
        .embeddings(&identity, &alias, request, &key, correlation(&id))
        .await
    {
        Ok(response) => {
            let payload = embedding_response(response, &alias);
            let mut result = Json(payload).into_response();
            result
                .headers_mut()
                .insert(REQUEST_ID_HEADER, HeaderValue::from_str(&id).unwrap());
            result
        }
        Err(error) => accounting_error(error, path, &id),
    }
}

/// The detail of `image_options_unsupported` when a deployment refused the
/// request as asked before anything was sent (D-037).
const IMAGE_REQUEST_UNSUPPORTED_DETAIL: &str = "a deployment this model alias routes to cannot generate the request as asked (DALL·E 3 and Gemini image models make one image per call; DALL·E, Gemini image models and Bedrock write PNG only; Imagen writes PNG or JPEG)";

/// `POST /api/inference/v1/images/generations` (D-037): images from a
/// prompt, as base64, served with an `inference` key.
pub async fn image_generations(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Result<
        JsonExtractor<crate::domain::public_request::ImageGenerationBody>,
        axum::extract::rejection::JsonRejection,
    >,
) -> Response {
    let id = request_id(&headers);
    let path = IMAGE_GENERATIONS_PATH;
    let identity = match authenticate(&state, &headers, &[ApiKeyScope::Inference], &id, path).await
    {
        Ok(identity) => identity,
        Err(response) => return response,
    };
    let key = match idempotency(&headers, &identity, &id, path) {
        Ok(key) => key,
        Err(response) => return response,
    };
    let body = match body {
        Ok(Json(body)) => body,
        Err(rejection) => return body_rejection(rejection, path, &id),
    };
    let identity = match end_user(&headers, body.user.as_deref(), path, &id) {
        Ok(end_user) => VerifiedIdentity {
            end_user,
            ..identity
        },
        Err(response) => return response,
    };
    let (alias, request) = match crate::domain::public_request::image_generation_request(body) {
        Ok(value) => value,
        Err(detail) => return image_invalid(detail, path, &id),
    };
    match state
        .inference()
        .generate_images(&identity, &alias, request, &key, correlation(&id))
        .await
    {
        Ok(response) => {
            let payload =
                crate::domain::public_request::image_generation_response(response, &alias);
            let mut result = Json(payload).into_response();
            result
                .headers_mut()
                .insert(REQUEST_ID_HEADER, HeaderValue::from_str(&id).unwrap());
            result
        }
        Err(error) => image_error(error, path, &id),
    }
}

/// An image request's body that fails its bounds (D-037).
pub(crate) fn image_invalid(detail: &'static str, path: &str, id: &str) -> Response {
    problem_with_detail(
        StatusCode::UNPROCESSABLE_ENTITY,
        ProblemCode::ImageRequestInvalid,
        detail,
        path,
        id,
    )
}

/// An image generation's failure: a deployment's refusal before anything
/// was sent is `image_options_unsupported`, the rest as for any request.
pub(crate) fn image_error(error: InferenceFacadeError, path: &str, id: &str) -> Response {
    match error {
        InferenceFacadeError::Accounting(crate::application::AccountingServiceError::Provider(
            error,
        )) if error.category()
            == crate::domain::inference::ProviderErrorCategory::UnsupportedFeature
            && error.was_not_sent() =>
        {
            problem_with_detail(
                StatusCode::UNPROCESSABLE_ENTITY,
                ProblemCode::ImageOptionsUnsupported,
                IMAGE_REQUEST_UNSUPPORTED_DETAIL,
                path,
                id,
            )
        }
        error => accounting_error(error, path, id),
    }
}

/// The detail of `audio_options_unsupported` when a deployment refused the
/// request as asked before anything was sent (D-038).
const AUDIO_REQUEST_UNSUPPORTED_DETAIL: &str =
    "a deployment this model alias routes to cannot serve the audio request as asked";

fn audio_invalid(detail: &'static str, path: &str, id: &str) -> Response {
    problem_with_detail(
        StatusCode::UNPROCESSABLE_ENTITY,
        ProblemCode::AudioRequestInvalid,
        detail,
        path,
        id,
    )
}

/// An audio operation's failure: a deployment's refusal before anything
/// was sent is `audio_options_unsupported`, the rest as for any request.
fn audio_error(error: InferenceFacadeError, path: &str, id: &str) -> Response {
    match error {
        InferenceFacadeError::Accounting(crate::application::AccountingServiceError::Provider(
            error,
        )) if error.category()
            == crate::domain::inference::ProviderErrorCategory::UnsupportedFeature
            && error.was_not_sent() =>
        {
            problem_with_detail(
                StatusCode::UNPROCESSABLE_ENTITY,
                ProblemCode::AudioOptionsUnsupported,
                AUDIO_REQUEST_UNSUPPORTED_DETAIL,
                path,
                id,
            )
        }
        error => accounting_error(error, path, id),
    }
}

/// A transcription's form read into its fields (D-038), or the problem:
/// each field at most once, the file no larger than the body limit lets
/// it be (a clip over 25 MB is refused when it is checked), a text field
/// at most [`MAX_FORM_TEXT_BYTES`].
async fn transcription_fields(
    mut form: axum::extract::Multipart,
    path: &str,
    id: &str,
) -> Result<crate::domain::public_request::TranscriptionFields, Response> {
    use axum::extract::multipart::MultipartError;
    let read_error = |error: MultipartError| {
        let status = error.status();
        let code = match status {
            StatusCode::PAYLOAD_TOO_LARGE => ProblemCode::RequestTooLarge,
            _ => ProblemCode::InvalidRequestBody,
        };
        problem(status, code, path, id)
    };
    let mut fields = crate::domain::public_request::TranscriptionFields::default();
    while let Some(field) = form.next_field().await.map_err(read_error)? {
        let name = field.name().unwrap_or_default().to_owned();
        if name == "file" {
            if fields.file.is_some() {
                return Err(audio_invalid("file is given more than once", path, id));
            }
            fields.file = Some(field.bytes().await.map_err(read_error)?.to_vec());
            continue;
        }
        let slot = match name.as_str() {
            "model" => &mut fields.model,
            "language" => &mut fields.language,
            "prompt" => &mut fields.prompt,
            "temperature" => &mut fields.temperature,
            "response_format" => &mut fields.response_format,
            "user" => &mut fields.user,
            _ => {
                return Err(audio_invalid(
                    "the form takes only file, model, language, prompt, temperature, response_format and user",
                    path,
                    id,
                ));
            }
        };
        if slot.is_some() {
            return Err(audio_invalid(
                "each form field is given at most once",
                path,
                id,
            ));
        }
        let bytes = field.bytes().await.map_err(read_error)?;
        if bytes.len() > MAX_FORM_TEXT_BYTES {
            return Err(audio_invalid(
                "a form text field is at most 64 KiB",
                path,
                id,
            ));
        }
        let Ok(text) = String::from_utf8(bytes.to_vec()) else {
            return Err(audio_invalid("a form text field must be UTF-8", path, id));
        };
        *slot = Some(text);
    }
    Ok(fields)
}

/// `POST /api/inference/v1/audio/transcriptions` (D-038): text from an
/// audio clip, sent as a multipart form, served with an `inference` key.
pub async fn transcriptions(
    State(state): State<AppState>,
    headers: HeaderMap,
    form: Result<axum::extract::Multipart, axum::extract::multipart::MultipartRejection>,
) -> Response {
    let id = request_id(&headers);
    let path = TRANSCRIPTIONS_PATH;
    let identity = match authenticate(&state, &headers, &[ApiKeyScope::Inference], &id, path).await
    {
        Ok(identity) => identity,
        Err(response) => return response,
    };
    let key = match idempotency(&headers, &identity, &id, path) {
        Ok(key) => key,
        Err(response) => return response,
    };
    let form = match form {
        Ok(form) => form,
        Err(rejection) => {
            let status = rejection.status();
            let code = match status {
                StatusCode::UNSUPPORTED_MEDIA_TYPE => ProblemCode::UnsupportedMediaType,
                StatusCode::PAYLOAD_TOO_LARGE => ProblemCode::RequestTooLarge,
                _ => ProblemCode::InvalidRequestBody,
            };
            return problem(status, code, path, &id);
        }
    };
    let fields = match transcription_fields(form, path, &id).await {
        Ok(fields) => fields,
        Err(response) => return response,
    };
    let identity = match end_user(&headers, fields.user.as_deref(), path, &id) {
        Ok(end_user) => VerifiedIdentity {
            end_user,
            ..identity
        },
        Err(response) => return response,
    };
    let (alias, request, format) =
        match crate::domain::public_request::transcription_request(fields) {
            Ok(value) => value,
            Err(detail) => return audio_invalid(detail, path, &id),
        };
    // What `verbose_json` states besides the provider's answer.
    let language = request.language.clone();
    let duration_ms = (request.audio.duration_source()
        == crate::domain::media::DurationSource::Container)
        .then(|| request.audio.duration_ms());
    match state
        .inference()
        .transcribe(&identity, &alias, request, &key, correlation(&id))
        .await
    {
        Ok(response) => {
            let mut result = match format {
                crate::domain::public_request::TranscriptFormat::Json => Json(
                    crate::domain::public_request::transcription_response(&response),
                )
                .into_response(),
                crate::domain::public_request::TranscriptFormat::VerboseJson => Json(
                    crate::domain::public_request::verbose_transcription_response(
                        &response,
                        language.as_deref(),
                        duration_ms,
                    ),
                )
                .into_response(),
                crate::domain::public_request::TranscriptFormat::Text => (
                    [(CONTENT_TYPE, "text/plain; charset=utf-8")],
                    response.text().to_owned(),
                )
                    .into_response(),
            };
            result
                .headers_mut()
                .insert(REQUEST_ID_HEADER, HeaderValue::from_str(&id).unwrap());
            result
        }
        Err(error) => audio_error(error, path, &id),
    }
}

/// `POST /api/inference/v1/audio/speech` (D-038): audio from text, the
/// body the audio in the format asked for and its usage in
/// `X-Gateway-Usage-*` headers, served with an `inference` key.
pub async fn speech(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Result<
        JsonExtractor<crate::domain::public_request::SpeechBody>,
        axum::extract::rejection::JsonRejection,
    >,
) -> Response {
    let id = request_id(&headers);
    let path = SPEECH_PATH;
    let identity = match authenticate(&state, &headers, &[ApiKeyScope::Inference], &id, path).await
    {
        Ok(identity) => identity,
        Err(response) => return response,
    };
    let key = match idempotency(&headers, &identity, &id, path) {
        Ok(key) => key,
        Err(response) => return response,
    };
    let body = match body {
        Ok(Json(body)) => body,
        Err(rejection) => return body_rejection(rejection, path, &id),
    };
    let identity = match end_user(&headers, body.user.as_deref(), path, &id) {
        Ok(end_user) => VerifiedIdentity {
            end_user,
            ..identity
        },
        Err(response) => return response,
    };
    let (alias, request) = match crate::domain::public_request::speech_request(body) {
        Ok(value) => value,
        Err(detail) => return audio_invalid(detail, path, &id),
    };
    match state
        .inference()
        .speak(&identity, &alias, request, &key, correlation(&id))
        .await
    {
        Ok(response) => speech_response(&response, &id),
        Err(error) => audio_error(error, path, &id),
    }
}

/// Speech's response (D-038): the audio, its type, and its usage in
/// headers.
fn speech_response(response: &crate::domain::inference::SpeechResponse, id: &str) -> Response {
    let mut result = (
        [(CONTENT_TYPE, response.format().media_type())],
        Body::from(response.audio().clone()),
    )
        .into_response();
    let headers = result.headers_mut();
    headers.insert(REQUEST_ID_HEADER, HeaderValue::from_str(id).unwrap());
    if let Some(usage) = response.usage() {
        let usage = crate::domain::public_request::usage_response(usage.usage());
        for (name, value) in [
            (USAGE_INPUT_TOKENS_HEADER, usage.input_tokens),
            (USAGE_OUTPUT_TOKENS_HEADER, usage.output_tokens),
            (USAGE_AUDIO_OUTPUT_TOKENS_HEADER, usage.audio_output_tokens),
            (USAGE_CHARACTERS_HEADER, usage.characters),
        ] {
            if let Some(value) = value {
                headers.insert(name, HeaderValue::from(value));
            }
        }
        headers.insert(
            USAGE_QUALITY_HEADER,
            HeaderValue::from_static(usage.quality),
        );
        headers.insert(
            USAGE_COMPLETENESS_HEADER,
            HeaderValue::from_static(usage.completeness),
        );
    }
    result
}

pub async fn chat_stream(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Result<JsonExtractor<ChatBody>, axum::extract::rejection::JsonRejection>,
) -> Response {
    let id = request_id(&headers);
    let path = STREAM_PATH;
    let identity = match authenticate(&state, &headers, &[ApiKeyScope::Inference], &id, path).await
    {
        Ok(identity) => identity,
        Err(response) => return response,
    };
    if headers.contains_key("last-event-id") {
        return problem(
            StatusCode::CONFLICT,
            ProblemCode::StreamResumeUnsupported,
            path,
            &id,
        );
    }
    let key = match idempotency(&headers, &identity, &id, path) {
        Ok(key) => key,
        Err(response) => return response,
    };
    let body = match body {
        Ok(Json(body)) => body,
        Err(rejection) => return body_rejection(rejection, path, &id),
    };
    let identity = match end_user(&headers, body.user.as_deref(), path, &id) {
        Ok(end_user) => VerifiedIdentity {
            end_user,
            ..identity
        },
        Err(response) => return response,
    };
    let (alias, request) = match chat_request(body, path, &id) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let (stream, cache) = match state
        .inference()
        .chat_stream_cached(
            &identity,
            &alias,
            request,
            &key,
            correlation(&id),
            cache_allowed(&headers),
        )
        .await
    {
        Ok(value) => value,
        Err(error) => return accounting_error(error, path, &id),
    };
    let hit = match &cache {
        CacheStatus::Hit(hit) => Some(hit.clone()),
        _ => None,
    };
    let stream = CountedStream {
        inner: stream,
        counted: false,
    }
    .map(move |event| {
        Ok::<Bytes, Infallible>(Bytes::from(sse_event_with(event, &alias, hit.as_ref())))
    });
    let mut response = Response::new(Body::from_stream(stream));
    response
        .headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static("text/event-stream"));
    response
        .headers_mut()
        .insert("cache-control", HeaderValue::from_static("no-store"));
    response
        .headers_mut()
        .insert(REQUEST_ID_HEADER, HeaderValue::from_str(&id).unwrap());
    set_cache_header(&mut response, &cache);
    response
}

/// A `text/event-stream` response, not stored by caches, with the request id.
fn event_stream_response(body: Body, id: &str) -> Response {
    let mut response = Response::new(body);
    response
        .headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static("text/event-stream"));
    response
        .headers_mut()
        .insert("cache-control", HeaderValue::from_static("no-store"));
    if let Ok(value) = HeaderValue::from_str(id) {
        response.headers_mut().insert(REQUEST_ID_HEADER, value);
    }
    response
}

pub(crate) fn native_stream_response(
    stream: crate::application::inference::AccountedEventStream,
    alias: String,
    id: String,
) -> Response {
    let stream = CountedStream {
        inner: stream,
        counted: false,
    }
    .map(move |event| Ok::<Bytes, Infallible>(Bytes::from(sse_event_with(event, &alias, None))));
    let mut response = Response::new(Body::from_stream(stream));
    response
        .headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static("text/event-stream"));
    response
        .headers_mut()
        .insert("cache-control", HeaderValue::from_static("no-store"));
    response
        .headers_mut()
        .insert(REQUEST_ID_HEADER, HeaderValue::from_str(&id).unwrap());
    response
}

/// Whether the request may use the response cache: unless it sends
/// `Gateway-Cache: off` (D-045). Other values are ignored.
pub(crate) fn cache_allowed(headers: &HeaderMap) -> bool {
    !headers
        .get(crate::domain::semantic_cache::CACHE_HEADER)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.trim().eq_ignore_ascii_case("off"))
}

/// `Gateway-Cache: hit` or `miss` on a cached alias's response (D-045);
/// nothing where the cache was not used.
fn set_cache_header(response: &mut Response, cache: &CacheStatus) {
    let value = match cache {
        CacheStatus::Hit(_) => "hit",
        CacheStatus::Miss => "miss",
        CacheStatus::Off => return,
    };
    response.headers_mut().insert(
        crate::domain::semantic_cache::CACHE_HEADER,
        HeaderValue::from_static(value),
    );
}

/// Counts a started stream's inference outcome once it is known: `ok` when
/// the response completes, the error event's code when it fails,
/// `incomplete` when it ends otherwise, and `abandoned` when the client
/// leaves first. Requests refused before streaming are counted by the HTTP
/// metrics layer.
pub(crate) struct CountedStream {
    inner: AccountedEventStream,
    counted: bool,
}

impl CountedStream {
    pub(crate) fn new(inner: AccountedEventStream) -> Self {
        Self {
            inner,
            counted: false,
        }
    }

    fn record(&mut self, outcome: &'static str) {
        if !self.counted {
            self.counted = true;
            crate::metrics::global().inc(
                &crate::metrics::INFERENCE_REQUESTS,
                &["chat_stream", outcome],
            );
        }
    }
}

impl Stream for CountedStream {
    type Item = Result<ChatStreamEvent, ProviderError>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let item = self.inner.as_mut().poll_next(cx);
        match &item {
            Poll::Ready(Some(Ok(ChatStreamEvent::ResponseCompleted(_)))) => self.record("ok"),
            Poll::Ready(Some(Err(error))) => self.record(provider_event_code(error.category()).0),
            Poll::Ready(None) => self.record("incomplete"),
            _ => {}
        }
        item
    }
}

impl Drop for CountedStream {
    fn drop(&mut self) {
        self.record("abandoned");
    }
}

#[cfg(test)]
fn sse_event(event: Result<ChatStreamEvent, ProviderError>, public_model: &str) -> String {
    sse_event_with(event, public_model, None)
}

/// [`sse_event`], with `cache` (the hit that answered the request, D-045)
/// on `response.completed`.
fn sse_event_with(
    event: Result<ChatStreamEvent, ProviderError>,
    public_model: &str,
    cache: Option<&crate::domain::semantic_cache::CacheHitView>,
) -> String {
    let (name, mut data): (&str, Value) = match event {
        // Reasoning goes only to the OpenAI-format stream (D-049); the
        // native stream is unchanged.
        Ok(ChatStreamEvent::ChoiceDelta(value)) if value.is_reasoning_only() => {
            return String::new();
        }
        Ok(ChatStreamEvent::ResponseStarted(_value)) => {
            ("response.started", json!({"model": public_model}))
        }
        Ok(ChatStreamEvent::ChoiceDelta(value)) => (
            "choice.delta",
            json!({"choice_index": value.choice_index, "content_delta": value.content_delta, "refusal_delta": value.refusal_delta, "annotations": value.annotations}),
        ),
        Ok(ChatStreamEvent::ToolCallDelta(value)) => (
            "tool_call.delta",
            json!({"choice_index": value.choice_index, "tool_call_index": value.tool_call_index, "id": value.id, "name": value.name, "arguments_delta": value.arguments_delta}),
        ),
        Ok(ChatStreamEvent::ChoiceFinished(value)) => (
            "choice.finished",
            json!({"choice_index": value.choice_index(), "finish_reason": value.finish_reason().as_str()}),
        ),
        Ok(ChatStreamEvent::Usage(value)) => ("usage", json!(usage_response(value.usage()))),
        Ok(ChatStreamEvent::ResponseCompleted(value)) => (
            "response.completed",
            json!({
                "model": public_model,
                "usage": value
                    .usage()
                    .map(|snapshot| usage_response(snapshot.usage()))
            }),
        ),
        Ok(ChatStreamEvent::SafetyAnnotation(value)) => ("safety.annotation", json!(value)),
        Err(error) => {
            let (code, status) = provider_event_code(error.category());
            ("error", json!({"code": code, "status": status}))
        }
    };
    if let (Some(cache), "response.completed", Value::Object(fields)) = (cache, name, &mut data) {
        fields.insert("cache".into(), json!(cache));
    }
    format!(
        "event: {name}\ndata: {}\n\n",
        serde_json::to_string(&data).unwrap_or_else(|_| "{}".into())
    )
}

#[cfg(test)]
mod stream_outcome_tests {
    use super::*;
    use crate::domain::inference::{ProviderErrorCategory, ResponseCompletion};
    use crate::metrics::{INFERENCE_REQUESTS, global as metrics};

    fn counted(events: Vec<Result<ChatStreamEvent, ProviderError>>) -> CountedStream {
        CountedStream {
            inner: Box::pin(futures::stream::iter(events)),
            counted: false,
        }
    }

    fn outcomes(outcome: &str) -> i64 {
        metrics()
            .value(&INFERENCE_REQUESTS, &["chat_stream", outcome])
            .unwrap_or(0)
    }

    // Other tests stream concurrently, so counts are checked as lower bounds.
    #[tokio::test]
    async fn a_started_stream_is_counted_once_when_it_ends() {
        let completed = || {
            Ok(ChatStreamEvent::ResponseCompleted(
                ResponseCompletion::new(None, "model".to_owned(), None).unwrap(),
            ))
        };
        let before = outcomes("ok");
        let events: Vec<_> = counted(vec![completed()]).collect().await;
        assert_eq!(events.len(), 1);
        assert!(outcomes("ok") > before);

        let before = outcomes("provider_timeout");
        let failed = counted(vec![Err(ProviderError::new(
            ProviderErrorCategory::Timeout,
        ))]);
        let _: Vec<_> = failed.collect().await;
        assert!(outcomes("provider_timeout") > before);

        let before = outcomes("incomplete");
        let _: Vec<_> = counted(vec![]).collect().await;
        assert!(outcomes("incomplete") > before);

        let before = outcomes("abandoned");
        drop(counted(vec![completed()]));
        assert!(outcomes("abandoned") > before);
    }
}
