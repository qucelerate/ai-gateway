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
//! - The server's policy (D-044), when it has one: a key whose service
//!   account (or its team) the access does not name is refused from
//!   `initialize` on (`403 mcp_server_not_permitted`); listings keep only the
//!   tools it permits, and a call of any other is `tool_not_permitted`. A
//!   call over its tool's limits per service account is refused
//!   (`rate_limited`, `concurrency_limited`, with `retry_after_seconds`).
//!   Every admitted call is then reserved as one request (the gateway's own
//!   rate limits and the end user's plan count it) at its tool's price,
//!   refused (`budget_exceeded`) when no budget can pay it; it is settled at
//!   the price once sent, whatever came back (but a server's 404 for a
//!   session it lost, a refusal), and released at nothing when it never was,
//!   by the worker if not here. Its record is finished before the answer
//!   goes back, so its place under the limits frees as it ends. Stored
//!   limits or prices that do not read refuse every call. Its trace keeps its arguments and result where the
//!   organization's trace policy keeps content. Nothing refused is sent.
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
        accounting::AccountingServiceError,
        mcp::{CALL_GRACE, Upstream, UpstreamError},
        trace_capture::Capture,
    },
    domain::{
        accounting::Reservation,
        identity::{ApiKeyScope, OrganizationId, VerifiedIdentity},
        inference::{ProviderError, ProviderErrorCategory},
        mcp::{
            Message, PROTOCOL_VERSION_HEADER, SESSION_HEADER, SseParser, ToolPolicy, codes,
            error_response,
        },
        mcp_policy::{CallLimitKind, McpServerPolicy},
        rate_limit::RateLimitKind,
    },
    persistence::{
        AccountingStoreError,
        mcp::{CallOutcome, CallRecord, McpStore, NewSession, ServerRow, SessionEnd, SessionRow},
        mcp_policy::{CallFinish, breach_reason},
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
///
/// Once admitted (D-044) it has a record in flight, which the limits
/// count, and a reservation of its price, which is settled at the price
/// once the call was sent to its server, whatever came back, and released
/// at nothing when it never was.
struct ToolCall {
    store: McpStore,
    accounting: crate::application::accounting::AccountingService,
    record: Option<CallRecord>,
    /// The call's record, written in flight when it was admitted.
    call_id: Option<Uuid>,
    reservation: Option<Reservation>,
    capture: Option<Capture>,
    /// Whether the request may have reached the server.
    sent: bool,
    started: Instant,
    tool_label: String,
    span: tracing::Span,
}

impl ToolCall {
    fn start(
        state: &AppState,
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
            accounting: state.accounting().clone(),
            record: Some(CallRecord {
                organization_id: identity.organization_id,
                service_account_id: identity.service_account_id.0,
                team_id: identity.team_id.map(|team| team.0),
                api_key_id: identity.api_key_id.map(|key| key.0),
                end_user: identity.end_user.clone(),
                session_id,
                server: server.to_owned(),
                tool: clip(tool, 256).to_owned(),
                request_id: request_id.to_owned(),
                latency_ms: 0,
                outcome: CallOutcome::Ok,
                error_code: None,
            }),
            call_id: None,
            reservation: None,
            capture: None,
            sent: false,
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

    /// Counts a call whose record the store already wrote as it ended (a
    /// limit refused it).
    fn counted(&mut self, outcome: CallOutcome, error_code: Option<String>) {
        self.call_id = None;
        let _ = self.take(outcome, error_code);
    }

    /// What is left to do once the call ended, taken from it once.
    fn ending(&mut self, outcome: CallOutcome, error_code: Option<String>) -> Option<Ending> {
        let record = self.take(outcome, error_code)?;
        Some(Ending {
            store: self.store.clone(),
            accounting: self.accounting.clone(),
            record,
            call_id: self.call_id.take(),
            reservation: self.reservation.take(),
            capture: self.capture.take(),
            sent: self.sent,
        })
    }

    /// Ends the call: its record says how before this returns, so its place
    /// under the limits is free by the time the client has the answer; its
    /// reservation is settled (or released), its trace written and its
    /// charge recorded after, in a task of its own that a client going away
    /// cannot cut short. `response` is the server's answer, for the trace.
    async fn finish(
        &mut self,
        outcome: CallOutcome,
        error_code: Option<String>,
        response: Option<Value>,
    ) {
        let Some(ending) = self.ending(outcome, error_code) else {
            return;
        };
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let (recorded, wait) = tokio::sync::oneshot::channel();
        runtime.spawn(async move {
            let written = ending.record().await;
            let _ = recorded.send(());
            ending.settle(response, written).await;
        });
        let _ = wait.await;
    }
}

impl Drop for ToolCall {
    /// A call dropped unfinished: the client left. Without a runtime (the
    /// process is stopping) the worker finishes it, and releases its
    /// reservation when it was never sent.
    fn drop(&mut self) {
        let Some(ending) = self.ending(
            CallOutcome::UpstreamFailure,
            Some("client_disconnected".into()),
        ) else {
            return;
        };
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                let written = ending.record().await;
                ending.settle(None, written).await;
            });
        }
    }
}

/// A call that ended, still to be recorded and settled.
struct Ending {
    store: McpStore,
    accounting: crate::application::accounting::AccountingService,
    record: CallRecord,
    call_id: Option<Uuid>,
    reservation: Option<Reservation>,
    capture: Option<Capture>,
    /// Whether the call is charged: it was sent, and the server did not
    /// refuse it.
    sent: bool,
}

impl Ending {
    fn finish(&self, charge: Option<(i64, String)>) -> CallFinish {
        CallFinish {
            outcome: self.record.outcome,
            latency_ms: self.record.latency_ms,
            error_code: self.record.error_code.clone(),
            trace_id: self.reservation.as_ref().map(|r| r.trace_id.0),
            charge,
            // Written before the release, so a call ruled unsent after it
            // was marked sent is released by the worker if not here.
            sent: self.sent,
        }
    }

    /// Writes how the call ended: an admitted call's record finished, which
    /// frees its place under the limits, or a refused one's written whole.
    /// Returns whether it was written.
    async fn record(&self) -> bool {
        let written = match self.call_id {
            Some(id) => self.store.finish_call(id, &self.finish(None)).await.map(|matched| {
                if !matched {
                    tracing::warn!(call = %id, "an MCP tool call's record was not in flight when it ended");
                }
            }),
            None => self.store.record_call(&self.record).await,
        };
        match written {
            Ok(()) => true,
            Err(error) => {
                tracing::warn!(%error, "recording an MCP tool call failed");
                false
            }
        }
    }

    /// Settles the reservation at the call's price when it was sent, or
    /// releases it at nothing when it was not, closes its trace, and
    /// writes the charge to the record (the whole record, when `recorded`
    /// is false). A release that fails is left to the worker, which
    /// releases every unsent call's reservation still held; a settlement
    /// that fails is recovered as every expired reservation is.
    async fn settle(mut self, response: Option<Value>, recorded: bool) {
        let mut charge = None;
        if let Some(reservation) = &self.reservation {
            let settled = if self.sent {
                self.accounting
                    .settle_mcp_call(
                        reservation,
                        failure(self.record.outcome),
                        crate::domain::model_card::RequestTimings::default(),
                    )
                    .await
                    .map(|()| reservation.price.minor_per_call)
            } else {
                self.accounting
                    .release_mcp_call(
                        reservation,
                        ProviderError::not_sent(ProviderErrorCategory::Unavailable),
                    )
                    .await
                    .map(|()| 0)
            };
            match settled {
                Ok(amount) => {
                    charge = Some((amount, reservation.currency.as_str().to_owned()));
                }
                Err(error) => tracing::warn!(?error, "settling an MCP tool call failed"),
            }
            if let Some(capture) = self.capture.take() {
                capture.finish_mcp_call(reservation.trace_id.0, response);
            }
        }
        let Some(id) = self.call_id else {
            return;
        };
        let written = match (&charge, recorded) {
            (_, false) => {
                self.store
                    .finish_call(id, &self.finish(charge.clone()))
                    .await
            }
            (Some((amount, currency)), true) => self.store.charge_call(id, *amount, currency).await,
            (None, true) => return,
        };
        match written {
            Ok(true) => {}
            Ok(false) => tracing::warn!(call = %id, "an MCP tool call's record took no charge"),
            Err(error) => tracing::warn!(%error, "recording an MCP tool call's charge failed"),
        }
    }
}

/// Why a call that reached its server failed, for its trace.
fn failure(outcome: CallOutcome) -> Option<ProviderError> {
    match outcome {
        CallOutcome::Ok | CallOutcome::ToolError | CallOutcome::Refused => None,
        CallOutcome::UpstreamFailure => {
            Some(ProviderError::new(ProviderErrorCategory::Unavailable))
        }
        CallOutcome::Timeout => Some(ProviderError::new(ProviderErrorCategory::Timeout)),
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
            let answer = message
                .get("result")
                .or_else(|| message.get("error"))
                .cloned();
            call.finish(outcome, code, answer).await;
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
            call.finish(outcome, Some(reason.to_owned()), None).await;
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

/// Why the gateway refused a call it would otherwise send (D-044).
struct CallRefusal {
    code: i64,
    message: String,
    reason: &'static str,
    retry_after_seconds: Option<u32>,
}

impl CallRefusal {
    fn response(&self, id: &Value) -> Value {
        let mut error = error_response(id, self.code, &self.message, self.reason);
        if let Some(seconds) = self.retry_after_seconds {
            error["error"]["data"]["retry_after_seconds"] = Value::from(seconds);
        }
        error
    }

    fn limited(kind: CallLimitKind, retry_after_seconds: u32, whose: &str) -> Self {
        Self {
            code: codes::LIMITED,
            message: format!(
                "{whose} {} limit is reached; try again in {retry_after_seconds} s",
                kind.as_str()
            ),
            reason: breach_reason(kind),
            retry_after_seconds: Some(retry_after_seconds),
        }
    }
}

/// Admits `call` (D-044): under its tool's limits, then reserved at its
/// price against every budget that covers it, as the gateway's own rate
/// limits and the end user's plan allow, and its trace begun. A call
/// refused here is recorded refused and never sent.
#[allow(clippy::too_many_arguments)]
async fn admit(
    state: &AppState,
    identity: &VerifiedIdentity,
    policy: &McpServerPolicy,
    server: &str,
    tool: &str,
    message: &Value,
    settings: &crate::application::mcp::McpSettings,
    call: &mut ToolCall,
) -> Result<(), CallRefusal> {
    let unavailable = || CallRefusal {
        code: codes::UPSTREAM_FAILED,
        message: "the gateway cannot admit tool calls now".into(),
        reason: "gateway_unavailable",
        retry_after_seconds: None,
    };
    if policy.unreadable {
        // Limits or prices that do not read are not taken as none.
        call.finish(CallOutcome::Refused, Some("policy_unreadable".into()), None)
            .await;
        return Err(CallRefusal {
            code: codes::NOT_ADMITTED,
            message: "the MCP server's policy cannot be read; an administrator must set it again"
                .into(),
            reason: "policy_unreadable",
            retry_after_seconds: None,
        });
    }
    let Some(record) = call.record.clone() else {
        return Err(unavailable());
    };
    // A call in flight longer than its deadline and a grace was abandoned.
    let stale = settings.call_timeout + CALL_GRACE;
    let call_id = Uuid::new_v4();
    match call
        .store
        .admit_call(call_id, &record, policy.limit(tool), stale)
        .await
    {
        Ok(Ok(())) => call.call_id = Some(call_id),
        Ok(Err(breach)) => {
            call.counted(
                CallOutcome::Refused,
                Some(breach_reason(breach.kind).to_owned()),
            );
            return Err(CallRefusal::limited(
                breach.kind,
                breach.retry_after_seconds,
                "this tool's",
            ));
        }
        Err(error) => {
            tracing::warn!(%error, "admitting an MCP tool call failed");
            call.finish(
                CallOutcome::Refused,
                Some("gateway_unavailable".into()),
                None,
            )
            .await;
            return Err(unavailable());
        }
    }
    let price = policy.price(tool);
    let accounting = state.accounting();
    let reserved = accounting
        .hold_mcp_call(
            identity,
            call_id,
            server,
            tool,
            &price,
            &policy.price_version,
            // Outlives the call's record in flight by a grace, so the worker
            // releases an unsent call's reservation before it expires.
            stale + CALL_GRACE,
        )
        .await;
    let refusal = match reserved {
        Ok(reservation) => {
            call.reservation = Some(reservation);
            None
        }
        Err(AccountingServiceError::Store(error)) => Some(match error {
            AccountingStoreError::RateLimited(breach) => {
                let kind = match breach.kind {
                    RateLimitKind::Concurrency => CallLimitKind::Concurrency,
                    _ => CallLimitKind::CallsPerMinute,
                };
                let mut refusal =
                    CallRefusal::limited(kind, breach.retry_after_seconds, "the gateway's");
                refusal.message = format!(
                    "the {} rate limit policy's {} limit is reached; try again in {} s",
                    breach.scope,
                    breach.kind.as_str(),
                    breach.retry_after_seconds
                );
                refusal
            }
            AccountingStoreError::EndUserRateLimited(refusal) => {
                let kind = match refusal.limit {
                    crate::domain::end_user::EndUserRateLimitKind::Concurrency => {
                        CallLimitKind::Concurrency
                    }
                    _ => CallLimitKind::CallsPerMinute,
                };
                CallRefusal::limited(kind, refusal.retry_after_seconds, "the end user's")
            }
            AccountingStoreError::QuotaExceeded
            | AccountingStoreError::ApiKeyBudgetExceeded
            | AccountingStoreError::NoBudget
            | AccountingStoreError::EndUserQuotaExceeded(_) => CallRefusal {
                code: codes::NOT_ADMITTED,
                message: format!(
                    "no budget covering this call can pay its price ({} minor units of {})",
                    price.minor, price.currency
                ),
                reason: "budget_exceeded",
                retry_after_seconds: None,
            },
            AccountingStoreError::EndUserRevoked => CallRefusal {
                code: codes::NOT_ADMITTED,
                message: "the end user is revoked".into(),
                reason: "end_user_revoked",
                retry_after_seconds: None,
            },
            AccountingStoreError::AdmissionConstraintsRequired => CallRefusal {
                code: codes::NOT_ADMITTED,
                message: "this service account requires admission constraints; MCP cannot start new calls in that mode".into(),
                reason: "admission_constraints_required",
                retry_after_seconds: None,
            },
            AccountingStoreError::EndUserNotRegistered => CallRefusal {
                code: codes::NOT_ADMITTED,
                message: "the end user is not registered".into(),
                reason: "end_user_not_registered",
                retry_after_seconds: None,
            },
            other => {
                tracing::warn!(error = ?other, "reserving an MCP tool call failed");
                unavailable()
            }
        }),
        Err(error) => {
            tracing::warn!(?error, "reserving an MCP tool call failed");
            Some(unavailable())
        }
    };
    if let Some(refusal) = refusal {
        call.finish(CallOutcome::Refused, Some(refusal.reason.to_owned()), None)
            .await;
        return Err(refusal);
    }
    if let Some(capture) = accounting.capture() {
        let params = message.get("params").cloned().unwrap_or(Value::Null);
        call.capture = capture
            .begin_mcp_call(identity, || {
                serde_json::json!({
                    "name": tool,
                    "arguments": params.get("arguments").cloned().unwrap_or(Value::Null),
                })
            })
            .await;
    }
    Ok(())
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
    // The server's policy (D-044): a key its access does not name may not
    // use the server at all, from `initialize` on.
    let server_policy = match store
        .server_policy(identity.organization_id, &server_row.name)
        .await
    {
        Ok(policy) => policy,
        Err(error) => {
            tracing::warn!(%error, "reading an MCP server's policy failed");
            return problem(
                StatusCode::SERVICE_UNAVAILABLE,
                ProblemCode::InferenceUnavailable,
                &path,
                &id,
            );
        }
    };
    if !server_policy.admits(
        identity.team_id.map(|team| team.0),
        identity.service_account_id.0,
    ) {
        return problem(
            StatusCode::FORBIDDEN,
            ProblemCode::McpServerNotPermitted,
            &path,
            &id,
        );
    }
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
            Ok(policy) => ToolPolicy {
                permitted: server_policy.permitted_tools(),
                ..policy
            },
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
                &state,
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
                call.finish(CallOutcome::Refused, Some(reason.to_owned()), None)
                    .await;
                return json_rpc(
                    StatusCode::OK,
                    &error_response(rpc_id, codes::INVALID_PARAMS, &text, reason),
                );
            }
            if let Err(error) = admit(
                &state,
                &identity,
                &server_policy,
                &server_row.name,
                tool,
                &message,
                &settings,
                &mut call,
            )
            .await
            {
                return json_rpc(StatusCode::OK, &error.response(rpc_id));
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
    if let Some(call) = &mut exchange.call {
        // Recorded as sent before it is: a call without the mark was never
        // sent, and the worker releases its reservation if it must.
        let marked = match call.call_id {
            Some(call_id) => call.store.mark_sent(call_id).await,
            None => Ok(true),
        };
        if !matches!(marked, Ok(true)) {
            if let Err(error) = &marked {
                tracing::warn!(%error, "recording an MCP tool call as sent failed");
            }
            return match exchange
                .fail(
                    codes::UPSTREAM_FAILED,
                    "the gateway cannot send tool calls now",
                    "gateway_unavailable",
                    CallOutcome::Refused,
                )
                .await
            {
                Some(error) => json_rpc(StatusCode::OK, &error),
                None => problem(
                    StatusCode::SERVICE_UNAVAILABLE,
                    ProblemCode::InferenceUnavailable,
                    &path,
                    &id,
                ),
            };
        }
        call.sent = true;
        if let Some(capture) = &mut call.capture {
            capture.provider_started();
        }
    }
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
            // A connection never opened sent nothing: the call costs
            // nothing (D-044).
            if matches!(&sent, Ok(Err(error)) if error.is_connect())
                && let Some(call) = &mut exchange.call
            {
                call.sent = false;
            }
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
                // The server refused the call without running it: it costs
                // nothing (D-044).
                if let Some(call) = &mut exchange.call {
                    call.sent = false;
                }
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
        assert_eq!(ToolRefusal::NotPermitted.code(), "tool_not_permitted");
        assert_eq!(breach_reason(CallLimitKind::CallsPerMinute), "rate_limited");
        assert_eq!(
            breach_reason(CallLimitKind::Concurrency),
            "concurrency_limited"
        );
    }

    #[test]
    fn limit_refusals_carry_a_retry_hint() {
        let refusal = CallRefusal::limited(CallLimitKind::CallsPerMinute, 12, "this tool's");
        let response = refusal.response(&serde_json::json!(3));
        assert_eq!(response["id"], 3);
        assert_eq!(response["error"]["code"], codes::LIMITED);
        assert_eq!(response["error"]["data"]["reason"], "rate_limited");
        assert_eq!(response["error"]["data"]["retry_after_seconds"], 12);
    }

    #[test]
    fn only_calls_that_failed_at_the_server_carry_an_error_to_their_trace() {
        assert!(failure(CallOutcome::Ok).is_none());
        assert!(failure(CallOutcome::ToolError).is_none());
        assert_eq!(
            failure(CallOutcome::Timeout).map(|error| error.category()),
            Some(ProviderErrorCategory::Timeout)
        );
        assert_eq!(
            failure(CallOutcome::UpstreamFailure).map(|error| error.category()),
            Some(ProviderErrorCategory::Unavailable)
        );
    }
}
