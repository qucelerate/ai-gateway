//! The MCP gateway's proxy (Phase 15, D-043): `/api/mcp/v1/{server}` speaks
//! MCP's streamable HTTP transport (2025-06-18, and 2025-03-26's subset of
//! it) to agents holding a `gw_` key with the `mcp` scope, and forwards to
//! the organization's server with the server's own credential, which agents
//! never hold.
//!
//! - POST carries one JSON-RPC message. A batch, or anything that is not a
//!   request, notification or response, is refused with a JSON-RPC error.
//!   GET answers 405: the gateway opens no stream of its own. DELETE ends
//!   the session.
//! - The gateway mints its own `Mcp-Session-Id` on `initialize`, keeps only
//!   its digest, maps it to the server's session and binds it to the key
//!   that opened it: another key's id is unknown. A session left idle
//!   longer than `GATEWAY_MCP_SESSION_IDLE_SECONDS` ends.
//! - `tools/list` results, as JSON or as events, keep only the tools an
//!   administrator approved, and drop any whose schema changed since. A
//!   `tools/call` for any other tool is answered with a JSON-RPC error and
//!   never sent. Everything else (server requests on a response stream, the
//!   client's answers to them, notifications) passes through.
//! - Request body, each message and each whole response are bounded, and
//!   every exchange has a deadline (`GATEWAY_MCP_*`).
//! - Every `tools/call` is recorded (without arguments or results),
//!   counted, and traced in a span.
//!
//! Errors before a session exists are `application/problem+json`; within one
//! a request's failure is a JSON-RPC error to it.

use std::time::{Duration, Instant};

use axum::{
    Router,
    body::{Body, Bytes},
    extract::{DefaultBodyLimit, Path, State, rejection::BytesRejection},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::post,
};
use chrono::Utc;
use futures::StreamExt;
use serde_json::Value;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::{
    application::{
        AppState,
        mcp::{Upstream, UpstreamError},
    },
    domain::{
        identity::{ApiKeyScope, OrganizationId, VerifiedIdentity},
        mcp::{
            Message, PROTOCOL_VERSION_HEADER, SESSION_HEADER, SseParser, ToolPolicy, codes,
            error_response,
        },
    },
    persistence::mcp::{
        CallOutcome, CallRecord, McpStore, NewSession, ServerRow, SessionEnd, SessionRow,
    },
    transport::inference::{
        ProblemCode, authenticate, end_user, problem, problem_with_detail, request_id,
    },
};

pub const MCP_GATEWAY_ROUTE: &str = "/api/mcp/v1/{server}";

/// The gateway's session ids: this prefix and 64 hex digits.
const SESSION_PREFIX: &str = "gms_";

/// The MCP gateway's routes, taking request bodies up to
/// `max_request_bytes`.
pub fn routes(max_request_bytes: usize) -> Router<AppState> {
    Router::new().route(
        MCP_GATEWAY_ROUTE,
        post(post_message)
            .get(get_stream)
            .delete(delete_session)
            .layer(DefaultBodyLimit::max(max_request_bytes)),
    )
}

fn instance(server: &str) -> String {
    format!("/api/mcp/v1/{server}")
}

/// The key's identity, with `Gateway-End-User` read.
async fn identify(
    state: &AppState,
    headers: &HeaderMap,
    id: &str,
    path: &str,
) -> Result<VerifiedIdentity, Response> {
    let mut identity = authenticate(state, headers, &[ApiKeyScope::Mcp], id, path).await?;
    if identity.api_key_id.is_none() {
        return Err(problem(
            StatusCode::UNAUTHORIZED,
            ProblemCode::InvalidApiKey,
            path,
            id,
        ));
    }
    identity.end_user = end_user(headers, None, path, id)?;
    // A service account that requires its end users named requires them on
    // tool calls as on every other request.
    if identity.end_user.is_none() {
        match state
            .end_users()
            .requires_end_user(identity.service_account_id.0)
            .await
        {
            Ok(false) => {}
            Ok(true) => {
                return Err(problem(
                    StatusCode::BAD_REQUEST,
                    ProblemCode::EndUserRequired,
                    path,
                    id,
                ));
            }
            Err(error) => {
                tracing::warn!(error = %error, "an end user requirement was not read");
                return Err(problem(
                    StatusCode::SERVICE_UNAVAILABLE,
                    ProblemCode::AuthenticationUnavailable,
                    path,
                    id,
                ));
            }
        }
    }
    Ok(identity)
}

/// The server `name` of the release the organization is served from.
async fn served_server(
    state: &AppState,
    store: &McpStore,
    organization_id: OrganizationId,
    name: &str,
    id: &str,
    path: &str,
) -> Result<ServerRow, Response> {
    let unavailable = || {
        problem(
            StatusCode::SERVICE_UNAVAILABLE,
            ProblemCode::InferenceUnavailable,
            path,
            id,
        )
    };
    let not_found = || {
        problem(
            StatusCode::NOT_FOUND,
            ProblemCode::McpServerNotFound,
            path,
            id,
        )
    };
    if !crate::domain::mcp::valid_server_name(name) {
        return Err(not_found());
    }
    // Data planes serve the release of their configuration version; a
    // process without one (tests, tools) reads the active release.
    let release = match state.config() {
        Some(config) => config.served_release_or_refresh(organization_id).await,
        None => store
            .active_release(organization_id)
            .await
            .map_err(|_| unavailable())?,
    };
    let Some(release) = release else {
        return Err(not_found());
    };
    store
        .server_in_release(organization_id, release, name)
        .await
        .map_err(|_| unavailable())?
        .ok_or_else(not_found)
}

fn session_digest(token: &str) -> Option<[u8; 32]> {
    let hex = token.strip_prefix(SESSION_PREFIX)?;
    if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Some(Sha256::digest(token.as_bytes()).into())
}

fn mint_session() -> (String, [u8; 32]) {
    let bytes = crate::os_random::bytes::<32>();
    let token = format!(
        "{SESSION_PREFIX}{}",
        bytes.iter().map(|b| format!("{b:02x}")).collect::<String>()
    );
    let digest = Sha256::digest(token.as_bytes()).into();
    (token, digest)
}

/// The open session the request names, if it is this key's and this
/// server's; an idle one is ended as expired.
async fn open_session(
    state: &AppState,
    store: &McpStore,
    identity: &VerifiedIdentity,
    server: &ServerRow,
    token: &str,
    id: &str,
    path: &str,
) -> Result<SessionRow, Response> {
    let not_found = || {
        problem(
            StatusCode::NOT_FOUND,
            ProblemCode::McpSessionNotFound,
            path,
            id,
        )
    };
    let digest = session_digest(token).ok_or_else(not_found)?;
    let session = store
        .session(&digest)
        .await
        .map_err(|_| {
            problem(
                StatusCode::SERVICE_UNAVAILABLE,
                ProblemCode::InferenceUnavailable,
                path,
                id,
            )
        })?
        .filter(|session| {
            session.organization_id == identity.organization_id.0
                && Some(session.api_key_id) == identity.api_key_id.map(|key| key.0)
                && session.server == server.name
                // A release that moved the server ends its sessions' use.
                && session.url == server.url
                && session.ended_at.is_none()
        })
        .ok_or_else(not_found)?;
    let idle = state.mcp().settings().session_idle;
    let idle_for = (Utc::now() - session.last_used_at)
        .to_std()
        .unwrap_or_default();
    if idle_for > idle {
        let _ = store.end_session(session.id, SessionEnd::Expired).await;
        return Err(not_found());
    }
    let _ = store.touch_session(session.id).await;
    Ok(session)
}

fn header_str<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|value| value.to_str().ok())
}

/// The protocol version the client names, passed on when it is plausible.
fn protocol_version(headers: &HeaderMap) -> Option<String> {
    header_str(headers, PROTOCOL_VERSION_HEADER)
        .filter(|value| {
            !value.is_empty()
                && value.len() <= 64
                && value
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.')
        })
        .map(str::to_owned)
}

fn json_rpc(status: StatusCode, message: &Value) -> Response {
    let mut response = (status, message.to_string()).into_response();
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    response
}

fn upstream_problem(error: UpstreamError, path: &str, id: &str) -> Response {
    problem_with_detail(
        StatusCode::BAD_GATEWAY,
        ProblemCode::McpServerUnavailable,
        error.detail(),
        path,
        id,
    )
}

/// A `tools/call` on its way: recorded, counted and traced once, when it
/// ends; dropped unfinished (the client left), as an upstream failure.
struct ToolCall {
    store: McpStore,
    record: Option<CallRecord>,
    started: Instant,
    tool_label: String,
    span: tracing::Span,
}

impl ToolCall {
    fn start(
        store: McpStore,
        identity: &VerifiedIdentity,
        session_id: Option<Uuid>,
        server: &str,
        tool: &str,
        approved: bool,
        request_id: &str,
    ) -> Self {
        let span = tracing::info_span!(
            "mcp.tool_call",
            server = %server,
            tool = %clip(tool, 256),
            request_id = %request_id,
            outcome = tracing::field::Empty,
            error_code = tracing::field::Empty,
            latency_ms = tracing::field::Empty,
        );
        Self {
            store,
            record: Some(CallRecord {
                organization_id: identity.organization_id,
                service_account_id: identity.service_account_id.0,
                team_id: identity.team_id.map(|team| team.0),
                api_key_id: identity.api_key_id.map(|key| key.0),
                end_user: identity.end_user.clone(),
                session_id,
                server: server.to_owned(),
                tool: tool.chars().take(256).collect(),
                request_id: request_id.to_owned(),
                started_at: Utc::now(),
                latency_ms: 0,
                outcome: CallOutcome::Ok,
                error_code: None,
            }),
            started: Instant::now(),
            // Unapproved names are the caller's to choose: they share one
            // label, so they cannot grow the metric's series.
            tool_label: if approved {
                tool.to_owned()
            } else {
                "other".to_owned()
            },
            span,
        }
    }

    fn take(&mut self, outcome: CallOutcome, error_code: Option<String>) -> Option<CallRecord> {
        let mut record = self.record.take()?;
        let elapsed = self.started.elapsed();
        record.latency_ms = i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX);
        record.outcome = outcome;
        record.error_code = error_code.map(|code| code.chars().take(128).collect());
        let metrics = crate::metrics::global();
        metrics.inc(
            &crate::metrics::MCP_TOOL_CALLS,
            &[&record.server, &self.tool_label, outcome.as_str()],
        );
        metrics.observe(
            &crate::metrics::MCP_TOOL_CALL_DURATION,
            &[&record.server, &self.tool_label],
            elapsed,
        );
        self.span.record("outcome", outcome.as_str());
        self.span.record("latency_ms", record.latency_ms);
        if let Some(code) = &record.error_code {
            self.span.record("error_code", code.as_str());
        }
        self.span.in_scope(|| {
            tracing::info!(
                outcome = outcome.as_str(),
                latency_ms = record.latency_ms,
                "MCP tool call"
            );
        });
        Some(record)
    }

    /// Records the call in a task of its own, so neither the answer waits
    /// on the insert nor a client that goes away mid-insert loses the row.
    #[allow(clippy::unused_async)]
    async fn finish(&mut self, outcome: CallOutcome, error_code: Option<String>) {
        if let Some(record) = self.take(outcome, error_code) {
            let store = self.store.clone();
            tokio::spawn(async move {
                if let Err(error) = store.record_call(&record).await {
                    tracing::warn!(%error, "recording an MCP tool call failed");
                }
            });
        }
    }
}

impl Drop for ToolCall {
    fn drop(&mut self) {
        if let Some(record) = self.take(
            CallOutcome::UpstreamFailure,
            Some("client_disconnected".into()),
        ) {
            let store = self.store.clone();
            if let Ok(runtime) = tokio::runtime::Handle::try_current() {
                runtime.spawn(async move {
                    if let Err(error) = store.record_call(&record).await {
                        tracing::warn!(%error, "recording an MCP tool call failed");
                    }
                });
            }
        }
    }
}

/// How a `tools/call` response ended.
fn call_outcome(message: &Value) -> (CallOutcome, Option<String>) {
    if let Some(error) = message.get("error") {
        let code = error
            .get("code")
            .and_then(Value::as_i64)
            .map_or_else(|| "error".to_owned(), |code| code.to_string());
        return (CallOutcome::ToolError, Some(code));
    }
    if message
        .get("result")
        .and_then(|result| result.get("isError"))
        .and_then(Value::as_bool)
        == Some(true)
    {
        return (CallOutcome::ToolError, Some("is_error".to_owned()));
    }
    (CallOutcome::Ok, None)
}

/// What the relay does with the response to the client's request.
struct Exchange {
    store: McpStore,
    /// The client's request id, when it sent a request.
    request: Option<Value>,
    /// For `tools/list`: what the result keeps.
    listing: Option<ToolPolicy>,
    /// For `initialize`: its capabilities are cut to what the gateway
    /// passes on.
    initialize: bool,
    /// For `tools/call`.
    call: Option<ToolCall>,
    /// The gateway session, for drift its listings show.
    session_id: Option<Uuid>,
    max_message_bytes: usize,
    max_response_bytes: usize,
    deadline: tokio::time::Instant,
}

impl Exchange {
    /// Applies the gateway's rules to the response to the client's request:
    /// filters a listing, and finishes a call. Returns the message to pass
    /// on, when it changed.
    async fn on_response(&mut self, mut message: Value) -> Option<Value> {
        let mut changed = false;
        if self.initialize
            && let Some(result) = message.get_mut("result")
        {
            changed = crate::domain::mcp::served_capabilities(result);
        }
        if let Some(policy) = &self.listing
            && let Some(result) = message.get_mut("result")
        {
            let drifted = policy.filter_tools(result);
            changed = true;
            if !drifted.is_empty()
                && let Some(session) = self.session_id
                && let Err(error) = self.store.add_drift(session, &drifted).await
            {
                tracing::warn!(%error, "recording MCP tool drift failed");
            }
        }
        if let Some(call) = &mut self.call {
            let (outcome, code) = call_outcome(&message);
            call.finish(outcome, code).await;
        }
        changed.then_some(message)
    }

    /// A JSON-RPC error to the client's request, finishing a call with
    /// `outcome`.
    async fn fail(
        &mut self,
        code: i64,
        message: &str,
        reason: &str,
        outcome: CallOutcome,
    ) -> Option<Value> {
        if let Some(call) = &mut self.call {
            call.finish(outcome, Some(reason.to_owned())).await;
        }
        self.request
            .as_ref()
            .map(|id| error_response(id, code, message, reason))
    }

    fn is_ours(&self, message: &Value) -> bool {
        matches!(
            (Message::classify(message), &self.request),
            (Some(Message::Response { id }), Some(ours)) if &id == ours
        )
    }
}

/// Passes the server's answer to the client: a JSON body or an event
/// stream, within the bounds and the deadline.
async fn relay(response: reqwest::Response, mut exchange: Exchange) -> Response {
    let status = response.status();
    let content_type = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_ascii_lowercase();
    if status == reqwest::StatusCode::ACCEPTED || status == reqwest::StatusCode::NO_CONTENT {
        // Right for a notification or the client's answer; a request is
        // owed a response.
        return match exchange
            .fail(
                codes::UPSTREAM_FAILED,
                "the MCP server accepted the request without answering it",
                "upstream_invalid",
                CallOutcome::UpstreamFailure,
            )
            .await
        {
            Some(error) => json_rpc(StatusCode::OK, &error),
            None => StatusCode::ACCEPTED.into_response(),
        };
    }
    if !status.is_success() {
        let reason = format!("the MCP server answered HTTP {}", status.as_u16());
        return match exchange
            .fail(
                codes::UPSTREAM_FAILED,
                &reason,
                "upstream_status",
                CallOutcome::UpstreamFailure,
            )
            .await
        {
            Some(error) => json_rpc(StatusCode::OK, &error),
            None => StatusCode::BAD_GATEWAY.into_response(),
        };
    }
    if content_type.starts_with("text/event-stream") {
        return stream(response, exchange);
    }
    let body = match tokio::time::timeout_at(
        exchange.deadline,
        crate::jobs::egress::read_limited(response, exchange.max_message_bytes),
    )
    .await
    {
        Err(_) => Err((
            codes::TIMEOUT,
            "the MCP server did not answer in time",
            "timeout",
            CallOutcome::Timeout,
        )),
        Ok(Err(error)) if error.is_timeout() => Err((
            codes::TIMEOUT,
            "the MCP server did not answer in time",
            "timeout",
            CallOutcome::Timeout,
        )),
        Ok(Err(_)) => Err((
            codes::UPSTREAM_FAILED,
            "the MCP server's response failed",
            "upstream_failed",
            CallOutcome::UpstreamFailure,
        )),
        Ok(Ok(None)) => Err((
            codes::TOO_LARGE,
            "the MCP server's response is larger than the gateway passes on",
            "response_too_large",
            CallOutcome::UpstreamFailure,
        )),
        Ok(Ok(Some(body))) => Ok(body),
    };
    let body = match body {
        Ok(body) => body,
        Err((code, message, reason, outcome)) => {
            return match exchange.fail(code, message, reason, outcome).await {
                Some(error) => json_rpc(StatusCode::OK, &error),
                None => StatusCode::BAD_GATEWAY.into_response(),
            };
        }
    };
    match serde_json::from_slice::<Value>(&body) {
        Ok(message) if exchange.is_ours(&message) => {
            let rewritten = exchange.on_response(message).await;
            match rewritten {
                Some(message) => json_rpc(StatusCode::OK, &message),
                None => json_rpc_bytes(body),
            }
        }
        // Anything else (a server answering a notification with a body)
        // passes as it came, but a request's missing response is an error.
        _ => match exchange
            .fail(
                codes::UPSTREAM_FAILED,
                "the MCP server's response is not a JSON-RPC response to the request",
                "upstream_invalid",
                CallOutcome::UpstreamFailure,
            )
            .await
        {
            Some(error) => json_rpc(StatusCode::OK, &error),
            None => json_rpc_bytes(body),
        },
    }
}

fn json_rpc_bytes(body: Vec<u8>) -> Response {
    let mut response = (StatusCode::OK, body).into_response();
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    response
}

fn event_bytes(message: &Value) -> Bytes {
    Bytes::from(format!("event: message\ndata: {message}\n\n"))
}

/// Streams the server's events to the client, filtering the response to a
/// listing and ending with an error event when a bound or the deadline is
/// crossed before the response arrived.
fn stream(response: reqwest::Response, mut exchange: Exchange) -> Response {
    let body = async_stream::stream! {
        let mut upstream = response.bytes_stream();
        let mut parser = SseParser::new(exchange.max_message_bytes);
        let mut total = 0usize;
        let mut answered = false;
        loop {
            let failure = match tokio::time::timeout_at(exchange.deadline, upstream.next()).await {
                Err(_) => Some((codes::TIMEOUT, "the MCP server did not answer in time", "timeout", CallOutcome::Timeout)),
                Ok(None) => None,
                Ok(Some(Err(error))) if error.is_timeout() => Some((codes::TIMEOUT, "the MCP server did not answer in time", "timeout", CallOutcome::Timeout)),
                Ok(Some(Err(_))) => Some((codes::UPSTREAM_FAILED, "the MCP server's event stream failed", "upstream_failed", CallOutcome::UpstreamFailure)),
                Ok(Some(Ok(chunk))) => {
                    total += chunk.len();
                    if total > exchange.max_response_bytes {
                        Some((codes::TOO_LARGE, "the MCP server's response is larger than the gateway passes on", "response_too_large", CallOutcome::UpstreamFailure))
                    } else {
                        match parser.push(&chunk) {
                            Err(_) => Some((codes::TOO_LARGE, "an event from the MCP server is larger than the gateway passes on", "message_too_large", CallOutcome::UpstreamFailure)),
                            Ok(events) => {
                                let mut unreadable = false;
                                for event in events {
                                    let message = match event.data.as_deref() {
                                        // An event without data (a priming
                                        // event) carries no message.
                                        None => None,
                                        Some(data) => match serde_json::from_str::<Value>(data) {
                                            Ok(message) => Some(message),
                                            // What the gateway cannot read it
                                            // cannot filter: never passed on.
                                            Err(_) => {
                                                unreadable = true;
                                                break;
                                            }
                                        },
                                    };
                                    match message {
                                        Some(message) if exchange.is_ours(&message) => {
                                            answered = true;
                                            match exchange.on_response(message).await {
                                                Some(rewritten) => {
                                                    yield Ok::<Bytes, std::io::Error>(Bytes::from(event.with_data(&rewritten.to_string())));
                                                }
                                                None => yield Ok(Bytes::from(event.raw)),
                                            }
                                        }
                                        _ => yield Ok(Bytes::from(event.raw)),
                                    }
                                }
                                if unreadable {
                                    Some((codes::UPSTREAM_FAILED, "the MCP server sent an event the gateway cannot read", "unreadable_event", CallOutcome::UpstreamFailure))
                                } else if answered {
                                    // The response ends the stream (MCP 2025-06-18).
                                    break;
                                } else {
                                    continue;
                                }
                            }
                        }
                    }
                }
            };
            match failure {
                None => {
                    if !answered
                        && let Some(error) = exchange
                            .fail(codes::UPSTREAM_FAILED, "the MCP server's event stream ended without a response", "upstream_incomplete", CallOutcome::UpstreamFailure)
                            .await
                    {
                        yield Ok(event_bytes(&error));
                    }
                }
                Some((code, message, reason, outcome)) => {
                    if !answered
                        && let Some(error) = exchange.fail(code, message, reason, outcome).await
                    {
                        yield Ok(event_bytes(&error));
                    }
                }
            }
            break;
        }
    };
    let mut response = Response::new(Body::from_stream(body));
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/event-stream"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    response
}

fn with_session(mut response: Response, token: &str) -> Response {
    if let Ok(value) = HeaderValue::from_str(token) {
        response.headers_mut().insert(SESSION_HEADER, value);
    }
    response
}

/// POST: one JSON-RPC message from the client.
pub async fn post_message(
    State(state): State<AppState>,
    Path(server): Path<String>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    let id = request_id(&headers);
    let path = instance(&server);
    let identity = match identify(&state, &headers, &id, &path).await {
        Ok(identity) => identity,
        Err(response) => return response,
    };
    let body = match body {
        Ok(body) => body,
        Err(rejection) => {
            let code = if rejection.status() == StatusCode::PAYLOAD_TOO_LARGE {
                ProblemCode::RequestTooLarge
            } else {
                ProblemCode::McpRequestInvalid
            };
            return problem(rejection.status(), code, &path, &id);
        }
    };
    let json = header_str(&headers, header::CONTENT_TYPE.as_str())
        .and_then(|value| value.split(';').next())
        .is_some_and(|value| value.trim().eq_ignore_ascii_case("application/json"));
    if !json {
        return problem(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            ProblemCode::UnsupportedMediaType,
            &path,
            &id,
        );
    }
    // Parsed by the framework's JSON extractor, as every other handler's body is.
    let Ok(axum::Json(message)) = axum::Json::<Value>::from_bytes(&body) else {
        return json_rpc(
            StatusCode::BAD_REQUEST,
            &error_response(
                &Value::Null,
                codes::PARSE_ERROR,
                "the request body is not JSON",
                "parse_error",
            ),
        );
    };
    if message.is_array() {
        return json_rpc(
            StatusCode::BAD_REQUEST,
            &error_response(
                &Value::Null,
                codes::INVALID_REQUEST,
                "batches are not accepted: send one JSON-RPC message per request",
                "batch_refused",
            ),
        );
    }
    let Some(kind) = Message::classify(&message) else {
        return json_rpc(
            StatusCode::BAD_REQUEST,
            &error_response(
                message.get("id").unwrap_or(&Value::Null),
                codes::INVALID_REQUEST,
                "the body is not a JSON-RPC 2.0 request, notification or response",
                "invalid_request",
            ),
        );
    };
    // A notification is a call whose answer is dropped: one that names a
    // method (a `tools/call`, say) would skip every check a request gets.
    if let Message::Notification { method } = &kind
        && !method.starts_with("notifications/")
    {
        return json_rpc(
            StatusCode::BAD_REQUEST,
            &error_response(
                &Value::Null,
                codes::INVALID_REQUEST,
                &format!("{} must be sent as a request, with an id", clip(method, 64)),
                "method_not_served",
            ),
        );
    }
    let mcp = state.mcp();
    let store = mcp.store().clone();
    let server_row = match served_server(
        &state,
        &store,
        identity.organization_id,
        &server,
        &id,
        &path,
    )
    .await
    {
        Ok(row) => row,
        Err(response) => return response,
    };
    let settings = mcp.settings().clone();
    let deadline = tokio::time::Instant::now() + settings.call_timeout;
    let version = protocol_version(&headers);
    let session = match header_str(&headers, SESSION_HEADER) {
        Some(token) => {
            match open_session(&state, &store, &identity, &server_row, token, &id, &path).await {
                Ok(session) => Some(session),
                Err(response) => return response,
            }
        }
        None => None,
    };
    let initialize = matches!(&kind, Message::Request { method, .. } if method == "initialize");
    if session.is_none() && !initialize {
        return problem(
            StatusCode::BAD_REQUEST,
            ProblemCode::McpSessionRequired,
            &path,
            &id,
        );
    }
    let mut exchange = Exchange {
        store: store.clone(),
        request: match &kind {
            Message::Request { id, .. } => Some(id.clone()),
            _ => None,
        },
        listing: None,
        initialize,
        call: None,
        session_id: session.as_ref().map(|session| session.id),
        max_message_bytes: settings.max_message_bytes,
        max_response_bytes: settings.max_response_bytes,
        deadline,
    };
    // Methods the gateway does not govern are not passed on.
    if let Message::Request {
        id: rpc_id, method, ..
    } = &kind
        && !crate::domain::mcp::method_served(method)
    {
        return json_rpc(
            StatusCode::OK,
            &error_response(
                rpc_id,
                codes::METHOD_NOT_FOUND,
                &format!("{method} is not served through the gateway: only tools are"),
                "method_not_served",
            ),
        );
    }
    // The gateway's rules for the two methods it governs.
    if let Message::Request {
        id: rpc_id, method, ..
    } = &kind
        && (method == "tools/list" || method == "tools/call")
    {
        let drifted = session
            .as_ref()
            .map(|session| session.drifted_tools.clone())
            .unwrap_or_default();
        let policy = match store
            .tool_policy(
                identity.organization_id,
                &server_row.name,
                &server_row.url,
                &drifted,
            )
            .await
        {
            Ok(policy) => policy,
            Err(error) => {
                tracing::warn!(%error, "reading MCP tool approvals failed");
                return json_rpc(
                    StatusCode::OK,
                    &error_response(
                        rpc_id,
                        codes::UPSTREAM_FAILED,
                        "the gateway cannot read its tool approvals now",
                        "gateway_unavailable",
                    ),
                );
            }
        };
        if method == "tools/list" {
            exchange.listing = Some(policy);
        } else {
            let tool = message
                .get("params")
                .and_then(|params| params.get("name"))
                .and_then(Value::as_str);
            let refusal = match tool {
                None => Err(None),
                Some(tool) => policy.check(tool).map_err(Some),
            };
            let tool = tool.unwrap_or_default();
            let mut call = ToolCall::start(
                store.clone(),
                &identity,
                exchange.session_id,
                &server_row.name,
                tool,
                policy.approved.contains_key(tool),
                &id,
            );
            if let Err(refusal) = refusal {
                let (text, reason) = match refusal {
                    Some(refusal) => (refusal.message(tool), refusal.code()),
                    None => (
                        "tools/call needs params.name naming the tool".to_owned(),
                        "invalid_params",
                    ),
                };
                call.finish(CallOutcome::Refused, Some(reason.to_owned()))
                    .await;
                return json_rpc(
                    StatusCode::OK,
                    &error_response(rpc_id, codes::INVALID_PARAMS, &text, reason),
                );
            }
            exchange.call = Some(call);
        }
    }
    let upstream = match mcp.connect(identity.organization_id, &server_row).await {
        Ok(upstream) => upstream,
        Err(error) => {
            if session.is_none() {
                return upstream_problem(error, &path, &id);
            }
            return match exchange
                .fail(
                    codes::UPSTREAM_FAILED,
                    error.detail(),
                    "upstream_unavailable",
                    CallOutcome::UpstreamFailure,
                )
                .await
            {
                Some(error) => json_rpc(StatusCode::OK, &error),
                None => upstream_problem(error, &path, &id),
            };
        }
    };
    let upstream_session = session
        .as_ref()
        .and_then(|session| session.upstream_session_id.clone());
    let sent = tokio::time::timeout_at(
        deadline,
        upstream
            .post(
                // What was checked is what is sent: the parsed message, not
                // the body, whose duplicate keys another parser might read
                // otherwise.
                message.to_string().into_bytes(),
                upstream_session.as_deref(),
                version.as_deref(),
            )
            .send(),
    )
    .await;
    let response = match sent {
        Ok(Ok(response)) => response,
        Ok(Err(_)) | Err(_) => {
            // The call's deadline, or the client's own connect or read
            // timeout: either way the server did not answer in time.
            let timed_out = sent.is_err() || matches!(&sent, Ok(Err(error)) if error.is_timeout());
            if session.is_none() {
                return if timed_out {
                    problem(
                        StatusCode::GATEWAY_TIMEOUT,
                        ProblemCode::McpServerTimeout,
                        &path,
                        &id,
                    )
                } else {
                    problem(
                        StatusCode::BAD_GATEWAY,
                        ProblemCode::McpServerUnavailable,
                        &path,
                        &id,
                    )
                };
            }
            let (code, text, reason, outcome) = if timed_out {
                (
                    codes::TIMEOUT,
                    "the MCP server did not answer in time",
                    "timeout",
                    CallOutcome::Timeout,
                )
            } else {
                (
                    codes::UPSTREAM_FAILED,
                    "the MCP server could not be reached",
                    "upstream_unreachable",
                    CallOutcome::UpstreamFailure,
                )
            };
            return match exchange.fail(code, text, reason, outcome).await {
                Some(error) => json_rpc(StatusCode::OK, &error),
                None => problem(
                    StatusCode::BAD_GATEWAY,
                    ProblemCode::McpServerUnavailable,
                    &path,
                    &id,
                ),
            };
        }
    };
    match session {
        Some(session) => {
            if response.status() == reqwest::StatusCode::NOT_FOUND
                && session.upstream_session_id.is_some()
            {
                // The server no longer knows its session: neither does the
                // gateway, and the client starts again.
                let _ = store
                    .end_session(session.id, SessionEnd::UpstreamEnded)
                    .await;
                exchange
                    .fail(
                        codes::UPSTREAM_FAILED,
                        "the MCP server ended the session",
                        "session_ended",
                        CallOutcome::UpstreamFailure,
                    )
                    .await;
                return problem(
                    StatusCode::NOT_FOUND,
                    ProblemCode::McpSessionNotFound,
                    &path,
                    &id,
                );
            }
            relay(response, exchange).await
        }
        None => {
            open(
                &store,
                &identity,
                &server_row,
                response,
                exchange,
                &path,
                &id,
            )
            .await
        }
    }
}

/// Completes `initialize`: a session of the gateway's own, mapped to the
/// server's.
async fn open(
    store: &McpStore,
    identity: &VerifiedIdentity,
    server: &ServerRow,
    response: reqwest::Response,
    mut exchange: Exchange,
    path: &str,
    id: &str,
) -> Response {
    if !response.status().is_success() {
        return problem_with_detail(
            StatusCode::BAD_GATEWAY,
            ProblemCode::McpServerUnavailable,
            "the MCP server answered initialize with an error status",
            path,
            id,
        );
    }
    let upstream_session = response
        .headers()
        .get(SESSION_HEADER)
        .and_then(|value| value.to_str().ok())
        .filter(|value| {
            !value.is_empty()
                && value.len() <= 1024
                && value.bytes().all(|b| (0x21..=0x7e).contains(&b))
        })
        .map(str::to_owned);
    let (token, digest) = mint_session();
    let session_id = Uuid::new_v4();
    let created = store
        .create_session(&NewSession {
            id: session_id,
            token_digest: &digest,
            organization_id: identity.organization_id,
            service_account_id: identity.service_account_id.0,
            api_key_id: identity.api_key_id.map(|key| key.0).unwrap_or_default(),
            server: &server.name,
            url: &server.url,
            upstream_session_id: upstream_session.as_deref(),
        })
        .await;
    if let Err(error) = created {
        tracing::warn!(%error, "opening an MCP session failed");
        return problem(
            StatusCode::SERVICE_UNAVAILABLE,
            ProblemCode::InferenceUnavailable,
            path,
            id,
        );
    }
    exchange.session_id = Some(session_id);
    with_session(relay(response, exchange).await, &token)
}

/// GET: the gateway opens no server-to-client stream outside a response.
pub async fn get_stream(
    State(state): State<AppState>,
    Path(server): Path<String>,
    headers: HeaderMap,
) -> Response {
    let id = request_id(&headers);
    let path = instance(&server);
    if let Err(response) = identify(&state, &headers, &id, &path).await {
        return response;
    }
    let mut response = StatusCode::METHOD_NOT_ALLOWED.into_response();
    response
        .headers_mut()
        .insert(header::ALLOW, HeaderValue::from_static("POST, DELETE"));
    response
}

/// DELETE: ends the session, here and at the server.
pub async fn delete_session(
    State(state): State<AppState>,
    Path(server): Path<String>,
    headers: HeaderMap,
) -> Response {
    let id = request_id(&headers);
    let path = instance(&server);
    let identity = match identify(&state, &headers, &id, &path).await {
        Ok(identity) => identity,
        Err(response) => return response,
    };
    let Some(token) = header_str(&headers, SESSION_HEADER) else {
        return problem(
            StatusCode::BAD_REQUEST,
            ProblemCode::McpSessionRequired,
            &path,
            &id,
        );
    };
    let mcp = state.mcp();
    let store = mcp.store().clone();
    let server_row = match served_server(
        &state,
        &store,
        identity.organization_id,
        &server,
        &id,
        &path,
    )
    .await
    {
        Ok(row) => row,
        Err(response) => return response,
    };
    let session =
        match open_session(&state, &store, &identity, &server_row, token, &id, &path).await {
            Ok(session) => session,
            Err(response) => return response,
        };
    if let Some(upstream_session) = &session.upstream_session_id
        && let Ok(upstream) = mcp.connect(identity.organization_id, &server_row).await
    {
        end_upstream(
            &upstream,
            upstream_session,
            protocol_version(&headers),
            mcp.settings().call_timeout,
        )
        .await;
    }
    let _ = store.end_session(session.id, SessionEnd::Deleted).await;
    StatusCode::NO_CONTENT.into_response()
}

/// Asks the server to end its session; a failure leaves it to expire there.
async fn end_upstream(
    upstream: &Upstream,
    session: &str,
    version: Option<String>,
    timeout: Duration,
) {
    let _ =
        tokio::time::timeout(timeout, upstream.delete(session, version.as_deref()).send()).await;
}

/// `text` cut to at most `max` bytes, on a character boundary.
fn clip(text: &str, max: usize) -> &str {
    if text.len() <= max {
        return text;
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::mcp::ToolRefusal;

    #[test]
    fn session_ids_are_minted_and_recognised() {
        let (token, digest) = mint_session();
        assert!(token.starts_with(SESSION_PREFIX));
        assert_eq!(token.len(), SESSION_PREFIX.len() + 64);
        assert_eq!(session_digest(&token), Some(digest));
        assert_ne!(mint_session().0, token);
        assert_eq!(session_digest("gms_short"), None);
        assert_eq!(session_digest(&token.replace("gms_", "gmx_")), None);
        assert_eq!(
            session_digest(&format!("{}z", &token[..token.len() - 1])),
            None
        );
    }

    #[test]
    fn call_outcomes_follow_the_response() {
        let ok = serde_json::json!({"jsonrpc": "2.0", "id": 1, "result": {"content": []}});
        assert_eq!(call_outcome(&ok), (CallOutcome::Ok, None));
        let tool_error = serde_json::json!({"jsonrpc": "2.0", "id": 1, "result": {"isError": true, "content": []}});
        assert_eq!(
            call_outcome(&tool_error),
            (CallOutcome::ToolError, Some("is_error".into()))
        );
        let rpc_error = serde_json::json!({"jsonrpc": "2.0", "id": 1, "error": {"code": -32602, "message": "x"}});
        assert_eq!(
            call_outcome(&rpc_error),
            (CallOutcome::ToolError, Some("-32602".into()))
        );
    }

    #[test]
    fn protocol_versions_pass_when_plausible() {
        let mut headers = HeaderMap::new();
        headers.insert(
            PROTOCOL_VERSION_HEADER,
            HeaderValue::from_static("2025-06-18"),
        );
        assert_eq!(protocol_version(&headers).as_deref(), Some("2025-06-18"));
        headers.insert(
            PROTOCOL_VERSION_HEADER,
            HeaderValue::from_static("2025 06 18"),
        );
        assert_eq!(protocol_version(&headers), None);
    }

    #[test]
    fn refusal_reasons_are_stable() {
        assert_eq!(ToolRefusal::NotApproved.code(), "tool_not_approved");
        assert_eq!(ToolRefusal::SchemaChanged.code(), "tool_schema_changed");
    }
}
