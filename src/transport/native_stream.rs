//! Default-off strict native v2 ingress. Hash raw bytes before DTO normalization.
use super::inference::{self, ProblemCode};
use crate::{
    application::AppState,
    domain::{
        end_user::{
            ADMISSION_DEADLINE_HEADER, END_USER_HEADER, END_USER_VERSION_HEADER,
            EndUserAdmissionConstraints,
        },
        identity::ApiKeyScope,
        inference::{ChatMessage, ChatRequest, ChatRole},
        native_binding::NativeBindingInput,
        native_request::NativeRequestBinding,
    },
    persistence::admission_receipts::{NativePreflight, native_preflight},
};
use axum::{
    body::{Body, to_bytes},
    extract::{Request, State},
    http::{HeaderMap, StatusCode},
    response::Response,
};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{error::Error, sync::Arc, time::Duration};

pub const PATH: &str = "/api/inference/v2/bound/chat/completions/stream";
pub const MAX_BODY: usize = 65_536;
const VERSION_HEADER: &str = "gateway-native-binding-version";
const BODY_HEADER: &str = "gateway-native-body-sha256";
const FRAME_HEADER: &str = "gateway-native-frame-sha256";
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    admission_contract: Contract,
    request: TextRequest,
}
#[derive(Deserialize)]
enum Contract {
    #[serde(rename = "native-binding-v1")]
    V1,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TextRequest {
    model: String,
    messages: Vec<TextMessage>,
    temperature: f64,
    max_tokens: u32,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TextMessage {
    role: String,
    content: String,
}
fn single(headers: &HeaderMap, name: &str) -> Option<String> {
    if headers.get_all(name).iter().count() != 1 {
        return None;
    }
    headers.get(name)?.to_str().ok().map(str::to_owned)
}
fn json_media_type(value: &str) -> bool {
    let mut parts = value.split(';');
    if !parts
        .next()
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("application/json"))
    {
        return false;
    }
    match parts.next() {
        None => true,
        Some(parameter) => {
            let Some((name, value)) = parameter.split_once('=') else {
                return false;
            };
            name.trim().eq_ignore_ascii_case("charset")
                && (value.trim().eq_ignore_ascii_case("utf-8")
                    || value.trim().eq_ignore_ascii_case("\"utf-8\""))
                && parts.next().is_none()
        }
    }
}
fn digest(value: &str) -> Option<[u8; 32]> {
    if value.len() != 64
        || !value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return None;
    }
    let mut out = [0u8; 32];
    for (slot, [high, low]) in out.iter_mut().zip(value.as_bytes().as_chunks::<2>().0) {
        let digit = |b: u8| if b <= b'9' { b - b'0' } else { b - b'a' + 10 };
        *slot = digit(*high) * 16 + digit(*low);
    }
    Some(out)
}
fn hex(value: &[u8]) -> String {
    value.iter().map(|b| format!("{b:02x}")).collect()
}
fn invalid(id: &str) -> Response {
    inference::problem_with_detail(
        StatusCode::BAD_REQUEST,
        ProblemCode::AdmissionConstraintsInvalid,
        "native binding metadata is missing or invalid",
        PATH,
        id,
    )
}
fn conflict(id: &str) -> Response {
    inference::problem(
        StatusCode::CONFLICT,
        ProblemCode::IdempotencyConflict,
        PATH,
        id,
    )
}
fn operational(id: &str) -> Response {
    inference::problem(
        StatusCode::SERVICE_UNAVAILABLE,
        ProblemCode::InferenceUnavailable,
        PATH,
        id,
    )
}
fn text_body(bytes: &[u8]) -> Result<(String, ChatRequest), ()> {
    let envelope: Envelope = serde_json::from_slice(bytes).map_err(|_| ())?;
    let _ = envelope.admission_contract;
    let r = envelope.request;
    if r.model.is_empty()
        || r.model.len() > 128
        || !r.model.as_bytes()[0].is_ascii_alphanumeric()
        || !r
            .model
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        || r.messages.is_empty()
        || r.messages.len() > 256
        || !r.temperature.is_finite()
        || !(0.0..=2.0).contains(&r.temperature)
        || (r.temperature == 0.0 && r.temperature.is_sign_negative())
        || !(1..=1_000_000).contains(&r.max_tokens)
    {
        return Err(());
    }
    let messages = r
        .messages
        .into_iter()
        .map(|m| {
            let role = match m.role.as_str() {
                "system" => ChatRole::System,
                "developer" => ChatRole::Developer,
                "user" => ChatRole::User,
                "assistant" => ChatRole::Assistant,
                _ => return Err(()),
            };
            Ok(ChatMessage::text(role, m.content))
        })
        .collect::<Result<Vec<_>, ()>>()?;
    Ok((
        r.model,
        ChatRequest {
            messages,
            temperature: Some(r.temperature as f32),
            max_tokens: Some(r.max_tokens),
            tools: Vec::new(),
            tool_choice: None,
            parallel_tool_calls: None,
            response_format: None,
            reasoning_effort: None,
            sampling: Default::default(),
        },
    ))
}
async fn read_body(body: Body) -> Result<bytes::Bytes, StatusCode> {
    match tokio::time::timeout(Duration::from_secs(8), to_bytes(body, MAX_BODY)).await {
        Err(_) => Err(StatusCode::REQUEST_TIMEOUT),
        Ok(Err(error)) => Err(
            if error
                .source()
                .is_some_and(|e| e.is::<http_body_util::LengthLimitError>())
            {
                StatusCode::PAYLOAD_TOO_LARGE
            } else {
                StatusCode::BAD_REQUEST
            },
        ),
        Ok(Ok(bytes)) => Ok(bytes),
    }
}
pub async fn stream(State(state): State<AppState>, request: Request) -> Response {
    let id = inference::request_id(request.headers());
    if !state.native_binding_ingress_enabled() {
        return operational(&id);
    }
    let Some(issuer) = state.inference_identity_issuer() else {
        return operational(&id);
    };
    let issuer = issuer.to_owned();
    if request.uri().query().is_some() {
        return invalid(&id);
    }
    let headers = request.headers();
    if headers.contains_key("last-event-id") {
        return inference::problem(
            StatusCode::CONFLICT,
            ProblemCode::StreamResumeUnsupported,
            PATH,
            &id,
        );
    }
    if headers.contains_key("content-encoding")
        || single(headers, "content-type").is_none_or(|v| !json_media_type(&v))
    {
        return inference::problem(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            ProblemCode::UnsupportedMediaType,
            PATH,
            &id,
        );
    }
    let required = [
        "authorization",
        "idempotency-key",
        END_USER_HEADER,
        END_USER_VERSION_HEADER,
        ADMISSION_DEADLINE_HEADER,
        VERSION_HEADER,
        BODY_HEADER,
        FRAME_HEADER,
    ];
    if required.iter().any(|name| single(headers, name).is_none()) {
        return invalid(&id);
    }
    if single(headers, VERSION_HEADER).as_deref() != Some("1") {
        return invalid(&id);
    }
    let key = single(headers, "idempotency-key").unwrap();
    let user = single(headers, END_USER_HEADER).unwrap();
    let version = single(headers, END_USER_VERSION_HEADER).unwrap();
    let deadline = single(headers, ADMISSION_DEADLINE_HEADER).unwrap();
    let Some(body_digest) = single(headers, BODY_HEADER).and_then(|v| digest(&v)) else {
        return invalid(&id);
    };
    let Some(frame_digest) = single(headers, FRAME_HEADER).and_then(|v| digest(&v)) else {
        return invalid(&id);
    };
    let mut identity =
        match inference::authenticate_bearer(&state, headers, &[ApiKeyScope::Inference], &id, PATH)
            .await
        {
            Ok(v) => v,
            Err(e) => return e,
        };
    let Some(api_key) = identity.api_key_id else {
        return invalid(&id);
    };
    // The pure codec enforces canonical metadata syntax before private body reads.
    let mut input = NativeBindingInput {
        version: 1,
        method: "POST".into(),
        operation: "chat.stream".into(),
        deployment_issuer: issuer,
        organization_id: identity.organization_id.0.to_string(),
        service_account_id: identity.service_account_id.0.to_string(),
        api_key_id: api_key.0.to_string(),
        end_user: user.clone(),
        original_idempotency_key: key.clone(),
        expected_end_user_version: version.clone(),
        deadline_ms: deadline.clone(),
        body_sha256: hex(&body_digest),
    };
    if crate::domain::native_binding::encode_native_binding_frame(&input).is_err() {
        return invalid(&id);
    }
    let bytes = match read_body(request.into_body()).await {
        Ok(v) => v,
        Err(status) => {
            return inference::problem(
                status,
                if status == StatusCode::PAYLOAD_TOO_LARGE {
                    ProblemCode::RequestTooLarge
                } else {
                    ProblemCode::InvalidRequestBody
                },
                PATH,
                &id,
            );
        }
    };
    let actual_body: [u8; 32] = Sha256::digest(&bytes).into();
    if actual_body != body_digest {
        return conflict(&id);
    }
    input.body_sha256 = hex(&actual_body);
    let binding = match NativeRequestBinding::verify(input, actual_body, frame_digest) {
        Ok(v) => Arc::new(v),
        Err(_) => return conflict(&id),
    };
    let body = match text_body(&bytes) {
        Ok(v) => v,
        Err(_) => {
            return inference::problem(
                StatusCode::BAD_REQUEST,
                ProblemCode::InvalidRequestBody,
                PATH,
                &id,
            );
        }
    };
    identity.end_user = Some(user);
    identity.admission_constraints = Some(EndUserAdmissionConstraints {
        expected_version: version.parse().unwrap(),
        deadline_ms: deadline.parse().unwrap(),
    });
    match native_preflight(
        state.inference().accounting_store().pool(),
        &identity,
        &binding,
    )
    .await
    {
        Ok(NativePreflight::UnreservedSnapshot) => {}
        Ok(NativePreflight::InProgress) => {
            return inference::accounting_error(
                crate::application::inference::InferenceFacadeError::Accounting(
                    crate::application::AccountingServiceError::AlreadyClaimed,
                ),
                PATH,
                &id,
            );
        }
        Ok(NativePreflight::Terminal) => {
            return inference::accounting_error(
                crate::application::AccountingServiceError::Store(
                    crate::persistence::AccountingStoreError::AdmissionReceiptRetained,
                )
                .into(),
                PATH,
                &id,
            );
        }
        Err(e) => {
            return inference::accounting_error(
                crate::application::AccountingServiceError::Store(e).into(),
                PATH,
                &id,
            );
        }
    }
    let (alias, chat) = body;
    match state
        .inference()
        .chat_stream_native(
            &identity,
            &alias,
            chat,
            &key,
            inference::correlation(&id),
            binding,
        )
        .await
    {
        Ok(stream) => inference::native_stream_response(stream, alias, id),
        Err(e) => inference::accounting_error(e, PATH, &id),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;
    use serde_json::{Value, json};

    fn body() -> Value {
        json!({"admission_contract":"native-binding-v1","request":{
            "model":"test-model","messages":[{"role":"user","content":"Hello"}],
            "temperature":0,"max_tokens":64
        }})
    }

    #[test]
    fn strict_text_contract_rejects_legacy_and_unsupported_shapes() {
        let good = body();
        assert!(text_body(&serde_json::to_vec(&good).unwrap()).is_ok());
        assert!(text_body(&serde_json::to_vec(&good["request"]).unwrap()).is_err());
        for path in ["user", "tools", "stream", "response_format"] {
            let mut bad = good.clone();
            bad["request"][path] = Value::Null;
            assert!(text_body(&serde_json::to_vec(&bad).unwrap()).is_err());
        }
        let mut bad = good.clone();
        bad["request"]["messages"][0]["content"] = json!([{"type":"text","text":"Hello"}]);
        assert!(text_body(&serde_json::to_vec(&bad).unwrap()).is_err());
        for field in ["temperature", "max_tokens", "model", "messages"] {
            let mut bad = good.clone();
            bad["request"].as_object_mut().unwrap().remove(field);
            assert!(text_body(&serde_json::to_vec(&bad).unwrap()).is_err());
        }
        assert!(text_body(b"\xff").is_err());
        assert!(text_body(br#"{"admission_contract":"native-binding-v1","admission_contract":"native-binding-v1","request":{}}"#).is_err());
    }

    #[test]
    fn native_conversion_preserves_own_bounds_and_text() {
        let mut large = body();
        large["request"]["messages"] = json!(vec![json!({"role":"user","content":"  "}); 256]);
        large["request"]["max_tokens"] = json!(1_000_000);
        let (alias, request) = text_body(&serde_json::to_vec(&large).unwrap()).unwrap();
        assert_eq!(alias, "test-model");
        assert_eq!(request.messages.len(), 256);
        assert!(request.messages.iter().all(|m| m.content == "  "));
        assert_eq!(request.max_tokens, Some(1_000_000));
        large["request"]["messages"]
            .as_array_mut()
            .unwrap()
            .push(json!({"role":"user","content":""}));
        assert!(text_body(&serde_json::to_vec(&large).unwrap()).is_err());
        let mut too_many_tokens = body();
        too_many_tokens["request"]["max_tokens"] = json!(1_000_001);
        assert!(text_body(&serde_json::to_vec(&too_many_tokens).unwrap()).is_err());
    }

    #[test]
    fn body_normalization_does_not_define_native_digest() {
        let compact = serde_json::to_vec(&body()).unwrap();
        let pretty = serde_json::to_vec_pretty(&body()).unwrap();
        assert!(text_body(&compact).is_ok());
        assert!(text_body(&pretty).is_ok());
        assert_ne!(Sha256::digest(&compact), Sha256::digest(&pretty));
    }

    #[test]
    fn metadata_requires_one_header_and_canonical_lowercase_digest() {
        let mut headers = HeaderMap::new();
        assert!(single(&headers, BODY_HEADER).is_none());
        headers.append(BODY_HEADER, HeaderValue::from_static("abc"));
        assert_eq!(single(&headers, BODY_HEADER).as_deref(), Some("abc"));
        headers.append(BODY_HEADER, HeaderValue::from_static("abc"));
        assert!(single(&headers, BODY_HEADER).is_none());
        assert_eq!(digest(&"ab".repeat(32)), Some([0xab; 32]));
        assert!(digest(&"AB".repeat(32)).is_none());
        assert!(digest(&"a".repeat(63)).is_none());
        assert!(digest(&"g".repeat(64)).is_none());
    }

    #[tokio::test]
    async fn raw_body_limit_is_inclusive() {
        assert_eq!(
            read_body(Body::from(vec![b' '; MAX_BODY]))
                .await
                .unwrap()
                .len(),
            MAX_BODY
        );
        assert_eq!(
            read_body(Body::from(vec![b' '; MAX_BODY + 1]))
                .await
                .unwrap_err(),
            StatusCode::PAYLOAD_TOO_LARGE
        );
    }

    #[tokio::test]
    async fn broken_body_is_invalid_not_a_size_failure() {
        let broken = Body::from_stream(futures::stream::once(async {
            Err::<bytes::Bytes, _>(std::io::Error::other("synthetic body failure"))
        }));
        assert_eq!(
            read_body(broken).await.unwrap_err(),
            StatusCode::BAD_REQUEST
        );
    }

    #[test]
    fn media_type_requires_json_and_only_supported_charset() {
        for good in [
            "application/json",
            "Application/JSON; charset=UTF-8",
            "application/json;charset=\"utf-8\"",
        ] {
            assert!(json_media_type(good));
        }
        for bad in [
            "text/json",
            "application/json; charset=latin1",
            "application/json; x=y",
            "application/json; charset=utf-8; charset=utf-8",
        ] {
            assert!(!json_media_type(bad));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn stalled_body_times_out_before_parsing_or_facade_work() {
        let stalled = Body::from_stream(futures::stream::pending::<
            Result<bytes::Bytes, std::io::Error>,
        >());
        assert_eq!(
            read_body(stalled).await.unwrap_err(),
            StatusCode::REQUEST_TIMEOUT
        );
    }
}
