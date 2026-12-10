//! The Gemini API (Phase 18): `models/{model}:generateContent`,
//! `:streamGenerateContent`, `:embedContent` and `:batchEmbedContents` under
//! `/api/inference/gemini/{v1beta|v1}`, so an app written for Google's
//! Gemini API (Google AI Studio, `@google/genai`) runs through the gateway
//! with only its base URL and key changed.
//!
//! `{model}` is a gateway alias. The key is the gateway's inference key, in
//! `x-goog-api-key` as Google's SDKs send it or as a bearer token; a key in
//! the query string is not taken, since proxies log URLs. Each request is
//! translated to the gateway's own (`domain::gemini_api`) and served by the
//! same code as the OpenAI-shaped API, so bounds, routing, budgets, limits,
//! end users and traces apply unchanged. Errors are Google's shape, with the
//! gateway's problem code in an `ErrorInfo` detail.

use std::convert::Infallible;

use axum::{
    Router,
    body::{Body, Bytes, to_bytes},
    extract::{DefaultBodyLimit, Path, State, rejection::BytesRejection},
    http::{HeaderMap, HeaderValue, StatusCode, header::CONTENT_TYPE},
    response::{IntoResponse, Response},
    routing::any,
};
use futures::StreamExt;
use serde_json::Value;

use crate::{
    AppState,
    domain::{
        gemini_api::{
            self, Invalid, StreamTranslator, batch_embed_body, chat_body, embed_body,
            embed_response, generate_response, google_error,
        },
        identity::{ApiKeyIdempotency, ApiKeyScope, VerifiedIdentity},
    },
    metrics::InferenceOperation,
    transport::browser::Credential,
    transport::inference::{
        CountedStream, IDEMPOTENCY_HEADER, ProblemCode, REQUEST_ID_HEADER, accounting_error,
        chat_request, correlation, embedding_request, end_user, idempotency_key, problem,
        provider_event_code, request_id,
    },
};

/// Everything under the Gemini API's prefix; the handler reads the
/// version, the model and its method from the path.
pub(crate) const GEMINI_PATH: &str = "/api/inference/gemini/{*rest}";
/// The instance problems name, whatever the method.
const PROBLEM_PATH: &str = "/api/inference/gemini";
/// Google's SDKs send the key here.
const GOOGLE_KEY_HEADER: &str = "x-goog-api-key";
/// A problem body the gateway itself wrote is well under this.
const MAX_PROBLEM_BYTES: usize = 64 * 1024;

pub fn routes(body_limit: usize) -> Router<AppState> {
    Router::new()
        .route(
            GEMINI_PATH,
            any(gemini).layer(DefaultBodyLimit::max(body_limit)),
        )
        // Gemini Live's WebSocket, on static paths that win over the
        // wildcard.
        .merge(crate::transport::gemini_live::routes())
}

/// A Google error response, as the gateway's metrics count it.
fn error(status: StatusCode, message: &str, code: &'static str, id: &str) -> Response {
    let mut response = (
        status,
        axum::Json(google_error(status.as_u16(), message, Some(code), id)),
    )
        .into_response();
    response
        .extensions_mut()
        .insert(crate::metrics::ProblemCode(code));
    with_request_id(response, id)
}

fn with_request_id(mut response: Response, id: &str) -> Response {
    if let Ok(value) = HeaderValue::from_str(id) {
        response.headers_mut().insert(REQUEST_ID_HEADER, value);
    }
    response
}

fn invalid(Invalid(message): Invalid, id: &str) -> Response {
    error(
        StatusCode::BAD_REQUEST,
        &message,
        "gemini_request_unsupported",
        id,
    )
}

async fn not_served(headers: HeaderMap) -> Response {
    let id = request_id(&headers);
    error(
        StatusCode::NOT_FOUND,
        "the gateway serves models, models/{model}, and generateContent, streamGenerateContent, countTokens, embedContent and batchEmbedContents on models/{model}",
        "gemini_method_unsupported",
        &id,
    )
}

/// A response the shared inference code wrote, with a problem body turned
/// into Google's error shape. Status, headers and the metrics' problem code
/// are kept.
pub(crate) async fn google(response: Response, id: &str) -> Response {
    // Successes, and errors already in Google's shape (JSON; the shared
    // code's problems are `application/problem+json`), pass as they are.
    let google_shaped = response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.starts_with("application/json"));
    if response.status().is_success() || google_shaped {
        return response;
    }
    let (mut parts, body) = response.into_parts();
    let status = parts.status.as_u16();
    let bytes = to_bytes(body, MAX_PROBLEM_BYTES).await.unwrap_or_default();
    let problem: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    let message = problem
        .get("detail")
        .and_then(Value::as_str)
        .or_else(|| problem.get("title").and_then(Value::as_str))
        .map_or_else(
            || {
                parts
                    .status
                    .canonical_reason()
                    .unwrap_or("request failed")
                    .to_owned()
            },
            str::to_owned,
        );
    let code = problem.get("code").and_then(Value::as_str);
    // Fields a refusal adds for the client (an end user's balance, a
    // limit's scope) go in the error's metadata.
    let mut body = google_error(status, &message, code, id);
    if let Value::Object(problem) = &problem {
        let metadata = &mut body["error"]["details"][0]["metadata"];
        for (key, value) in problem {
            if !matches!(
                key.as_str(),
                "type" | "code" | "title" | "status" | "detail" | "instance" | "request_id"
            ) {
                metadata[key] = match value {
                    Value::String(text) => Value::String(text.clone()),
                    other => Value::String(other.to_string()),
                };
            }
        }
    }
    parts.headers.remove(axum::http::header::CONTENT_LENGTH);
    parts.headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("application/json; charset=UTF-8"),
    );
    Response::from_parts(
        parts,
        Body::from(serde_json::to_vec(&body).unwrap_or_default()),
    )
}

/// The request's headers as the shared inference code reads them: Google's
/// key header as a bearer token, and an idempotency key of the request's
/// own when the client sends none (Google's SDKs never do), so a retry is
/// a new request, as it is on Google's API.
fn shared_headers(headers: &HeaderMap) -> HeaderMap {
    let mut shared = headers.clone();
    if !shared.contains_key("authorization")
        && let Some(key) = headers.get(GOOGLE_KEY_HEADER).and_then(|v| v.to_str().ok())
        && let Ok(value) = HeaderValue::from_str(&format!("Bearer {}", key.trim()))
    {
        shared.insert("authorization", value);
    }
    if !shared.contains_key(IDEMPOTENCY_HEADER) {
        let key = format!("gemini-{}", uuid::Uuid::new_v4());
        shared.insert(
            IDEMPOTENCY_HEADER,
            HeaderValue::from_str(&key).expect("a UUID is a header value"),
        );
    }
    shared
}

enum Method {
    Generate,
    Stream,
    Count,
    Embed,
    BatchEmbed,
}

impl Method {
    fn operation(&self) -> &'static str {
        match self {
            Self::Generate => "chat",
            Self::Stream => "chat_stream",
            Self::Count => "count_tokens",
            Self::Embed | Self::BatchEmbed => "embeddings",
        }
    }
}

/// The prefix's requests, answering a browser's CORS preflight and letting
/// its page read the answer to its own call (D-042): what a page may do is
/// decided by its credential, before anything is held or sent.
async fn gemini(
    State(state): State<AppState>,
    request_method: axum::http::Method,
    Path(rest): Path<String>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    if request_method == axum::http::Method::OPTIONS
        && let Some(response) = crate::transport::browser::preflight(&headers)
    {
        return response;
    }
    let origin = headers.get(axum::http::header::ORIGIN).cloned();
    let mut response = served(state, request_method, rest, headers, body).await;
    if let Some(origin) = origin {
        crate::transport::browser::allow_origin(&mut response, origin);
    }
    response
}

/// `GET {v1beta|v1}/models` and `models/{model}`, and `POST
/// {v1beta|v1}/models/{model}:{method}`; anything else under the prefix is
/// not served.
async fn served(
    state: AppState,
    request_method: axum::http::Method,
    rest: String,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    let id = request_id(&headers);
    if request_method == axum::http::Method::GET {
        let listing = ["v1beta/models", "v1/models"]
            .iter()
            .any(|prefix| rest.trim_end_matches('/') == *prefix);
        if listing {
            return list_models(&state, &headers, None, &id).await;
        }
        // An alias may hold any character, `:` and `/` included, so the
        // rest of the path is the name, as listing returns it.
        let named = ["v1beta/models/", "v1/models/"]
            .iter()
            .find_map(|prefix| rest.strip_prefix(prefix))
            .filter(|name| !name.is_empty());
        return match named {
            Some(name) => list_models(&state, &headers, Some(name), &id).await,
            None => not_served(headers).await,
        };
    }
    let target = ["v1beta/models/", "v1/models/"]
        .iter()
        .find_map(|prefix| rest.strip_prefix(prefix));
    let (Some(target), axum::http::Method::POST) = (target, request_method) else {
        return not_served(headers).await;
    };
    let Some((model, method)) = target.rsplit_once(':') else {
        return not_served(headers).await;
    };
    let model = gemini_api::model_name(model).to_owned();
    let method = match method {
        "generateContent" => Method::Generate,
        "streamGenerateContent" => Method::Stream,
        "embedContent" => Method::Embed,
        "batchEmbedContents" => Method::BatchEmbed,
        "countTokens" => Method::Count,
        _ => return not_served(headers).await,
    };
    if model.is_empty() {
        return not_served(headers).await;
    }
    let operation = method.operation();
    let mut response = google(
        serve(&state, method, &model, &headers, body, &id).await,
        &id,
    )
    .await;
    // An image request labels itself; everything else by its method.
    if response.extensions().get::<InferenceOperation>().is_none() {
        response
            .extensions_mut()
            .insert(InferenceOperation(operation));
    }
    response
}

async fn serve(
    state: &AppState,
    method: Method,
    model: &str,
    headers: &HeaderMap,
    body: Result<Bytes, BytesRejection>,
    id: &str,
) -> Response {
    let headers = shared_headers(headers);
    let scope = match method {
        Method::Generate | Method::Stream | Method::Count => ApiKeyScope::Inference,
        Method::Embed | Method::BatchEmbed => ApiKeyScope::Embeddings,
    };
    let credential = match crate::transport::browser::authenticate_browser(
        state,
        &headers,
        Some(model),
        &[scope],
        id,
        PROBLEM_PATH,
    )
    .await
    {
        Ok(credential) => credential,
        Err(response) => return response,
    };
    // `shared_headers` always set a key, so a key's own setting (D-048) never
    // applies here.
    let key = match idempotency_key(&headers, ApiKeyIdempotency::Required, id, PROBLEM_PATH) {
        Ok(key) => key,
        Err(response) => return response,
    };
    let body = match body {
        Ok(body) => body,
        Err(rejection) => {
            let code = match rejection.status() {
                StatusCode::PAYLOAD_TOO_LARGE => ProblemCode::RequestTooLarge,
                _ => ProblemCode::InvalidRequestBody,
            };
            return problem(rejection.status(), code, PROBLEM_PATH, id);
        }
    };
    let body: Value = match serde_json::from_slice(&body) {
        Ok(body) => body,
        Err(_) => {
            return problem(
                StatusCode::BAD_REQUEST,
                ProblemCode::InvalidRequestBody,
                PROBLEM_PATH,
                id,
            );
        }
    };
    // A browser client secret's end user is the one it was minted for.
    let identity = match credential {
        Credential::Secret(identity) => identity,
        Credential::Key(identity) => match end_user(&headers, None, PROBLEM_PATH, id) {
            Ok(end_user) => VerifiedIdentity {
                end_user,
                ..identity
            },
            Err(response) => return response,
        },
    };
    match method {
        Method::Generate => generate(state, &identity, model, body, &key, id).await,
        Method::Stream => stream(state, &identity, model, body, &key, id).await,
        Method::Count => count(state, &identity, model, body, id).await,
        Method::Embed | Method::BatchEmbed => {
            let batch = matches!(method, Method::BatchEmbed);
            embed(state, &identity, model, body, batch, &key, id).await
        }
    }
}

/// The methods Google's model resource lists for what an alias serves.
fn generation_methods(operations: &[&str]) -> Vec<&'static str> {
    let mut methods = Vec::new();
    if operations.contains(&"chat") {
        methods.extend(["generateContent", "streamGenerateContent", "countTokens"]);
    } else if operations.contains(&"image_generation") {
        // An image model answers generateContent asking for images only.
        methods.extend(["generateContent", "streamGenerateContent"]);
    }
    if operations.contains(&"embeddings") {
        methods.extend(["embedContent", "batchEmbedContents"]);
    }
    methods
}

/// Google's model resource for an alias.
fn model_resource(model: crate::application::inference::ListedModel) -> Option<Value> {
    let methods = generation_methods(&model.operations);
    if methods.is_empty() {
        return None;
    }
    let mut resource = serde_json::json!({
        "name": format!("models/{}", model.name),
        "baseModelId": model.name,
        "version": "gateway",
        "displayName": model.name,
        "supportedGenerationMethods": methods,
    });
    if let Some(cap) = model.max_output_tokens {
        resource["outputTokenLimit"] = cap.into();
    }
    Some(resource)
}

/// `GET models` (every alias the key may call through this API's methods,
/// in one page) or `GET models/{model}`.
async fn list_models(
    state: &AppState,
    headers: &HeaderMap,
    name: Option<&str>,
    id: &str,
) -> Response {
    let headers = shared_headers(headers);
    // A listing names no alias, so a browser client secret lists nothing.
    let identity = match crate::transport::browser::authenticate_browser(
        state,
        &headers,
        None,
        &[ApiKeyScope::Inference, ApiKeyScope::Embeddings],
        id,
        PROBLEM_PATH,
    )
    .await
    {
        Ok(Credential::Key(identity) | Credential::Secret(identity)) => identity,
        Err(response) => return google(response, id).await,
    };
    let models = state.inference().models(&identity).await;
    let response = match name {
        None => {
            let resources: Vec<Value> = models.into_iter().filter_map(model_resource).collect();
            axum::Json(serde_json::json!({ "models": resources })).into_response()
        }
        Some(name) => {
            let name = gemini_api::model_name(name);
            match models
                .into_iter()
                .find(|model| model.name == name)
                .and_then(model_resource)
            {
                Some(resource) => axum::Json(resource).into_response(),
                None => {
                    return error(
                        StatusCode::NOT_FOUND,
                        "no model of that name is available to this key",
                        "model_unavailable",
                        id,
                    );
                }
            }
        }
    };
    with_request_id(response, id)
}

/// `models/{model}:countTokens`: the request's input tokens on the alias's
/// chat route, as a request would be reserved. The body holds `contents`,
/// or a whole request in `generateContentRequest`. Nothing is held or
/// charged.
async fn count(
    state: &AppState,
    identity: &VerifiedIdentity,
    model: &str,
    body: Value,
    id: &str,
) -> Response {
    let body = match body {
        Value::Object(mut fields) => match fields.remove("generateContentRequest") {
            Some(_) if !fields.is_empty() => {
                return invalid(
                    Invalid("send contents or generateContentRequest, not both".to_owned()),
                    id,
                );
            }
            Some(request) => request,
            None => Value::Object(fields),
        },
        other => other,
    };
    let body = match chat_body(model, body) {
        Ok(body) => body,
        Err(reason) => return invalid(reason, id),
    };
    let (alias, request) = match chat_request(body, PROBLEM_PATH, id) {
        Ok(value) => value,
        Err(response) => return response,
    };
    match state
        .inference()
        .count_chat_tokens(identity, &alias, request, correlation(id))
        .await
    {
        Ok(count) => with_request_id(
            axum::Json(serde_json::json!({ "totalTokens": count })).into_response(),
            id,
        ),
        Err(error) => accounting_error(error, PROBLEM_PATH, id),
    }
}

async fn generate(
    state: &AppState,
    identity: &VerifiedIdentity,
    model: &str,
    body: Value,
    key: &str,
    id: &str,
) -> Response {
    if crate::domain::gemini_api::asks_for_images(&body) {
        return image_operation(match images(state, identity, model, body, key, id).await {
            Ok(images) => with_request_id(axum::Json(images).into_response(), id),
            Err(response) => response,
        });
    }
    let body = match chat_body(model, body) {
        Ok(body) => body,
        Err(reason) => return invalid(reason, id),
    };
    let (alias, request) = match chat_request(body, PROBLEM_PATH, id) {
        Ok(value) => value,
        Err(response) => return response,
    };
    match state
        .inference()
        .chat(identity, &alias, request, key, correlation(id))
        .await
    {
        Ok(response) => with_request_id(
            axum::Json(generate_response(&response, &alias, id)).into_response(),
            id,
        ),
        Err(error) => accounting_error(error, PROBLEM_PATH, id),
    }
}

/// `response`, counted in metrics as image generation.
fn image_operation(mut response: Response) -> Response {
    response
        .extensions_mut()
        .insert(InferenceOperation("image_generation"));
    response
}

/// Images from a `GenerateContentRequest` asking for them (D-037): served
/// by the alias's image generation route, answered as Gemini's response.
async fn images(
    state: &AppState,
    identity: &VerifiedIdentity,
    model: &str,
    body: Value,
    key: &str,
    id: &str,
) -> Result<Value, Response> {
    let body = crate::domain::gemini_api::image_body(model, body).map_err(|e| invalid(e, id))?;
    let (alias, request) = crate::domain::public_request::image_generation_request(body)
        .map_err(|detail| crate::transport::inference::image_invalid(detail, PROBLEM_PATH, id))?;
    let response = state
        .inference()
        .generate_images(identity, &alias, request, key, correlation(id))
        .await
        .map_err(|error| crate::transport::inference::image_error(error, PROBLEM_PATH, id))?;
    Ok(crate::domain::gemini_api::image_response(
        &response, &alias, id,
    ))
}

/// Server-sent events, as Google's API sends with `alt=sse` (which Google's
/// SDKs always ask for): one `GenerateContentResponse` per event, and an
/// error object if the provider fails once the stream has started. Images
/// come whole, in one event, once made.
async fn stream(
    state: &AppState,
    identity: &VerifiedIdentity,
    model: &str,
    body: Value,
    key: &str,
    id: &str,
) -> Response {
    if crate::domain::gemini_api::asks_for_images(&body) {
        let images = match images(state, identity, model, body, key, id).await {
            Ok(images) => images,
            Err(response) => return image_operation(response),
        };
        let mut response = Response::new(Body::from(format!("data: {images}\r\n\r\n")));
        response
            .headers_mut()
            .insert(CONTENT_TYPE, HeaderValue::from_static("text/event-stream"));
        response
            .headers_mut()
            .insert("cache-control", HeaderValue::from_static("no-store"));
        return image_operation(with_request_id(response, id));
    }
    let body = match chat_body(model, body) {
        Ok(body) => body,
        Err(reason) => return invalid(reason, id),
    };
    let (alias, request) = match chat_request(body, PROBLEM_PATH, id) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let events = match state
        .inference()
        .chat_stream(identity, &alias, request, key, correlation(id))
        .await
    {
        Ok(events) => events,
        Err(error) => return accounting_error(error, PROBLEM_PATH, id),
    };
    let mut translator = StreamTranslator::new(&alias, id);
    let request_id = id.to_owned();
    let chunks = CountedStream::new(events)
        .map(move |event| {
            let chunks = match event {
                Ok(event) => translator.event(event),
                Err(failure) => {
                    let (code, status) = provider_event_code(failure.category());
                    vec![google_error(
                        status,
                        "the provider failed during the response",
                        Some(code),
                        &request_id,
                    )]
                }
            };
            chunks
                .iter()
                .map(|chunk| format!("data: {chunk}\r\n\r\n"))
                .collect::<String>()
        })
        .filter(|text| std::future::ready(!text.is_empty()))
        .map(|text| Ok::<Bytes, Infallible>(Bytes::from(text)));
    let mut response = Response::new(Body::from_stream(chunks));
    response
        .headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static("text/event-stream"));
    response
        .headers_mut()
        .insert("cache-control", HeaderValue::from_static("no-store"));
    with_request_id(response, id)
}

async fn embed(
    state: &AppState,
    identity: &VerifiedIdentity,
    model: &str,
    body: Value,
    batch: bool,
    key: &str,
    id: &str,
) -> Response {
    let body = if batch {
        batch_embed_body(model, body)
    } else {
        embed_body(model, body)
    };
    let body = match body {
        Ok(body) => body,
        Err(reason) => return invalid(reason, id),
    };
    let (alias, request) = match embedding_request(body) {
        Ok(value) => value,
        Err(code) => return problem(StatusCode::UNPROCESSABLE_ENTITY, code, PROBLEM_PATH, id),
    };
    match state
        .inference()
        .embeddings(identity, &alias, request, key, correlation(id))
        .await
    {
        Ok(response) => with_request_id(
            axum::Json(embed_response(&response, batch)).into_response(),
            id,
        ),
        Err(error) => accounting_error(error, PROBLEM_PATH, id),
    }
}
