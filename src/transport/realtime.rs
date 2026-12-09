//! Realtime voice (D-039): `GET /api/inference/v1/realtime?model=<alias>`
//! upgrades to a WebSocket relaying OpenAI Realtime events, and
//! `POST /api/inference/v1/realtime/client_secrets` mints a browser's
//! single-use credential for one session.
//!
//! Authentication is an inference key as a bearer, or (for browsers, which
//! cannot set headers on a WebSocket) a client secret in the subprotocol
//! `gateway-client-secret.<secret>`, offered beside `realtime`, which the
//! gateway selects. Before the upgrade every refusal is a problem+json
//! response; after it, an `error` event and a close.

use std::sync::{Arc, Mutex};

use axum::{
    Json,
    extract::{
        Json as JsonExtractor, Query, State,
        ws::{
            CloseFrame, Message, WebSocket, WebSocketUpgrade, rejection::WebSocketUpgradeRejection,
        },
    },
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use futures::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::json;

use crate::{
    AppState,
    application::{
        inference::InferenceFacadeError,
        realtime::{RealtimeSession, RefusalText},
    },
    domain::{
        identity::{ApiKeyScope, VerifiedIdentity},
        public_request::MAX_MODEL_ALIAS_CHARS,
        realtime::{MAX_CLIENT_MESSAGE_BYTES, SUBPROTOCOL, offered_secret, secret_lifetime},
    },
    provider::realtime::RealtimeFrame,
    transport::inference::{
        ProblemCode, accounting_error, authenticate, body_rejection, correlation, end_user,
        problem, problem_with_detail, request_id, unauthorized,
    },
};

pub(crate) const REALTIME_PATH: &str = "/api/inference/v1/realtime";
pub(crate) const CLIENT_SECRETS_PATH: &str = "/api/inference/v1/realtime/client_secrets";

#[derive(Debug, Deserialize)]
pub struct RealtimeQuery {
    model: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClientSecretBody {
    model: String,
    #[serde(default)]
    expires_in: Option<u32>,
    #[serde(default)]
    user: Option<String>,
}

fn invalid(detail: &'static str, path: &str, id: &str) -> Response {
    problem_with_detail(
        StatusCode::BAD_REQUEST,
        ProblemCode::RealtimeRequestInvalid,
        detail,
        path,
        id,
    )
}

/// A refusal before the upgrade: `realtime_unsupported` for an alias with
/// no realtime route, otherwise as any inference request's.
pub(crate) fn refusal(error: InferenceFacadeError, path: &str, id: &str) -> Response {
    match error {
        InferenceFacadeError::UnknownModel => problem(
            StatusCode::NOT_FOUND,
            ProblemCode::RealtimeUnsupported,
            path,
            id,
        ),
        other => accounting_error(other, path, id),
    }
}

pub(crate) fn valid_alias(alias: &str) -> bool {
    !alias.trim().is_empty() && alias.chars().count() <= MAX_MODEL_ALIAS_CHARS
}

/// `POST /api/inference/v1/realtime/client_secrets`: a single-use secret
/// for one session on `model`, bound to the key's service account, the key
/// (its budgets and limits, and its revocation), the alias and the end
/// user, living `expires_in` seconds (10 to 600, 60 by default).
pub async fn client_secrets(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Result<JsonExtractor<ClientSecretBody>, axum::extract::rejection::JsonRejection>,
) -> Response {
    let id = request_id(&headers);
    let path = CLIENT_SECRETS_PATH;
    let identity = match authenticate(&state, &headers, &[ApiKeyScope::Inference], &id, path).await
    {
        Ok(identity) => identity,
        Err(response) => return response,
    };
    let body = match body {
        Ok(JsonExtractor(body)) => body,
        Err(rejection) => return body_rejection(rejection, path, &id),
    };
    if !valid_alias(&body.model) {
        return invalid(
            "model must name a model alias of 1 to 128 characters",
            path,
            &id,
        );
    }
    let Some(seconds) = secret_lifetime(body.expires_in) else {
        return invalid("expires_in must be 10 to 600 seconds", path, &id);
    };
    let identity = match end_user(&headers, body.user.as_deref(), path, &id) {
        Ok(end_user) => VerifiedIdentity {
            end_user,
            ..identity
        },
        Err(response) => return response,
    };
    if let Err(error) = state
        .inference()
        .realtime_route(&identity, &body.model)
        .await
    {
        return refusal(error, path, &id);
    }
    match state
        .realtime_secrets()
        .mint(&identity, &body.model, seconds)
        .await
    {
        Ok(secret) => {
            let mut response = (
                StatusCode::OK,
                Json(json!({
                    "value": secret.value,
                    "expires_at": secret.expires_at.timestamp(),
                    "model": body.model,
                })),
            )
                .into_response();
            response.headers_mut().insert(
                crate::transport::inference::REQUEST_ID_HEADER,
                axum::http::HeaderValue::from_str(&id)
                    .unwrap_or_else(|_| axum::http::HeaderValue::from_static("invalid")),
            );
            response.headers_mut().insert(
                "cache-control",
                axum::http::HeaderValue::from_static("no-store"),
            );
            response
        }
        Err(error) => {
            tracing::warn!(error = %error, "a realtime client secret was not minted");
            problem(
                StatusCode::SERVICE_UNAVAILABLE,
                ProblemCode::InferenceUnavailable,
                path,
                &id,
            )
        }
    }
}

/// `GET /api/inference/v1/realtime?model=<alias>`: authenticates, opens the
/// session (its first response held, the provider connected) and upgrades.
pub async fn realtime(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<RealtimeQuery>,
    upgrade: Result<WebSocketUpgrade, WebSocketUpgradeRejection>,
) -> Response {
    let id = request_id(&headers);
    let path = REALTIME_PATH;
    if let Err(response) = super::inference::admission_constraints(&headers, path, &id) {
        return response;
    }
    let model = query.model.filter(|model| !model.is_empty());
    if model.as_deref().is_some_and(|model| !valid_alias(model)) {
        return invalid(
            "model must name a model alias of 1 to 128 characters",
            path,
            &id,
        );
    }
    let protocols = headers
        .get("sec-websocket-protocol")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    let (secret, offers_realtime) = offered_secret(protocols);
    let (identity, alias) = if headers.contains_key("authorization") {
        let Some(model) = model else {
            return invalid("model is required", path, &id);
        };
        let identity =
            match authenticate(&state, &headers, &[ApiKeyScope::Inference], &id, path).await {
                Ok(identity) => identity,
                Err(response) => return response,
            };
        match end_user(&headers, None, path, &id) {
            Ok(end_user) => (
                VerifiedIdentity {
                    end_user,
                    ..identity
                },
                model,
            ),
            Err(response) => return response,
        }
    } else if let Some(secret) = secret {
        if !offers_realtime {
            return invalid(
                "a client secret is offered beside the `realtime` subprotocol",
                path,
                &id,
            );
        }
        // Not a WebSocket upgrade: refused before the secret is spent.
        if upgrade.is_err() {
            return invalid("this endpoint takes a WebSocket upgrade only", path, &id);
        }
        match state
            .realtime_secrets()
            .spend(secret, model.as_deref())
            .await
        {
            Ok(Some(spent)) => (spent.identity, spent.alias),
            Ok(None) => return unauthorized(ProblemCode::RealtimeSecretInvalid, path, &id),
            Err(error) => {
                tracing::warn!(error = %error, "a realtime client secret was not checked");
                return problem(
                    StatusCode::SERVICE_UNAVAILABLE,
                    ProblemCode::AuthenticationUnavailable,
                    path,
                    &id,
                );
            }
        }
    } else {
        return unauthorized(ProblemCode::AuthenticationRequired, path, &id);
    };
    let Ok(upgrade) = upgrade else {
        return invalid("this endpoint takes a WebSocket upgrade only", path, &id);
    };
    let session = match state
        .inference()
        .open_realtime(&identity, &alias, correlation(&id))
        .await
    {
        Ok(session) => session,
        Err(error) => return refusal(error, path, &id),
    };
    tracing::info!(
        session_id = %session.id(),
        organization_id = %identity.organization_id.0,
        request_id = %id,
        "realtime session opened"
    );
    // The session is run once upgraded, or abandoned (its holds released)
    // when the upgrade fails.
    let held = Arc::new(Mutex::new(Some(session)));
    let failed = held.clone();
    let id_for_refusal = id.clone();
    let refusal_text: RefusalText = Box::new(move |error| {
        let response = refusal(error, path, &id_for_refusal);
        let code = response
            .extensions()
            .get::<crate::metrics::ProblemCode>()
            .map_or("inference_unavailable", |code| code.0);
        (
            code.to_owned(),
            format!("the gateway refused the next response: {code}"),
        )
    });
    let mut upgrade = upgrade.max_message_size(MAX_CLIENT_MESSAGE_BYTES);
    if offers_realtime {
        upgrade = upgrade.protocols([SUBPROTOCOL]);
    }
    upgrade
        .on_failed_upgrade(move |_| {
            if let Some(session) = failed.lock().ok().and_then(|mut held| held.take()) {
                tokio::spawn(session.abandon());
            }
        })
        .on_upgrade(move |socket| async move {
            let Some(session) = held.lock().ok().and_then(|mut held| held.take()) else {
                return;
            };
            relay(session, socket, refusal_text).await;
        })
}

/// Runs `session` over `socket`: text events both ways, closes as frames;
/// binary frames carry nothing the protocol defines and are dropped.
async fn relay(session: RealtimeSession, socket: WebSocket, refusal_text: RefusalText) {
    let session_id = session.id();
    let (sink, stream) = socket.split();
    let client_tx = Box::pin(sink.with(|frame: RealtimeFrame| {
        futures::future::ready(Ok::<Message, axum::Error>(match frame {
            RealtimeFrame::Text(text) => Message::Text(text.into()),
            RealtimeFrame::Close(close) => Message::Close(close.map(|(code, reason)| CloseFrame {
                code,
                reason: reason.into(),
            })),
        }))
    }));
    let client_rx = Box::pin(stream.filter_map(|message| {
        futures::future::ready(match message {
            Ok(Message::Text(text)) => Some(RealtimeFrame::Text(text.as_str().to_owned())),
            Ok(Message::Close(close)) => Some(RealtimeFrame::Close(
                close.map(|frame| (frame.code, frame.reason.as_str().to_owned())),
            )),
            Ok(Message::Binary(_) | Message::Ping(_) | Message::Pong(_)) => None,
            Err(_) => Some(RealtimeFrame::Close(None)),
        })
    }));
    let end = session.run(client_tx, client_rx, refusal_text).await;
    tracing::info!(session_id = %session_id, end = ?end, "realtime session ended");
}
