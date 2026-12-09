//! Gemini Live (Phase 18 M2): `BidiGenerateContent` over a WebSocket under
//! the Gemini API's prefix, so an app on Google's `@google/genai` SDK opens
//! `ai.live.connect(...)` against the gateway with only its base URL and key
//! changed. The session behind it is the gateway's realtime session (D-039)
//! on the alias the client's `setup` names, whatever provider its route
//! reaches; a translator (`translator`) turns Gemini Live's messages into
//! OpenAI's Realtime events and back, so accounting, limits and traces are
//! the session's own.
//!
//! The SDK sends its key in the URL (`?key=`) and no header, so the key
//! taken there is a browser client secret (D-042), never a gateway key:
//! URLs are logged. A secret minted for an origin is taken from that origin
//! (a page); one minted without is taken only from a request carrying no
//! `Origin` (a server). A key in `x-goog-api-key` or `Authorization` is
//! taken as on the Gemini API's other endpoints, from servers only.
//!
//! Refusals before the upgrade are Google's JSON errors. After it, the
//! model is known only from `setup`: the session opens then, and anything
//! refused from there on (the secret's alias, a budget, a field with no
//! equivalent) closes the socket with Google's codes (1007 an argument the
//! gateway cannot take, 1008 a refusal by policy, 1011 a failure) and a
//! reason that starts with the gateway's problem code.

mod translator;

use std::collections::VecDeque;

use axum::{
    Router,
    body::to_bytes,
    extract::{
        RawQuery, State,
        ws::{
            CloseFrame, Message, WebSocket, WebSocketUpgrade, rejection::WebSocketUpgradeRejection,
        },
    },
    http::{HeaderMap, HeaderValue, StatusCode, header::ORIGIN},
    response::Response,
    routing::get,
};
use futures::{SinkExt, StreamExt, stream::SplitSink};
use serde_json::Value;
use tokio::time::Instant;

use self::translator::{
    CLOSE_ERROR, CLOSE_INVALID, CLOSE_POLICY, Close, LiveClient, Out, close_reason, parse_setup,
};
use crate::{
    AppState,
    application::realtime::{RefusalText, SOCKET_WRITE_TIMEOUT},
    domain::{
        identity::{ApiKeyScope, VerifiedIdentity},
        realtime::MAX_CLIENT_MESSAGE_BYTES,
    },
    metrics::InferenceOperation,
    persistence::browser_secrets::SECRET_PREFIX,
    provider::realtime::RealtimeFrame,
    transport::{
        browser::{browser_secret, refused},
        gemini_api::google,
        inference::{
            ProblemCode, authenticate, correlation, end_user, problem_with_detail, request_id,
            unauthorized,
        },
        realtime::{refusal, valid_alias},
    },
};

/// The Live method's path for each API version the SDK names.
pub(crate) const LIVE_PATHS: [&str; 3] = [
    "/api/inference/gemini/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent",
    "/api/inference/gemini/ws/google.ai.generativelanguage.v1alpha.GenerativeService.BidiGenerateContent",
    "/api/inference/gemini/ws/google.ai.generativelanguage.v1.GenerativeService.BidiGenerateContent",
];
/// The method the SDK opens with Google's ephemeral tokens, refused.
const CONSTRAINED_PATHS: [&str; 3] = [
    "/api/inference/gemini/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContentConstrained",
    "/api/inference/gemini/ws/google.ai.generativelanguage.v1alpha.GenerativeService.BidiGenerateContentConstrained",
    "/api/inference/gemini/ws/google.ai.generativelanguage.v1.GenerativeService.BidiGenerateContentConstrained",
];
/// The instance problems name.
const PROBLEM_PATH: &str = "/api/inference/gemini/ws";
/// How long the client may take to send its `setup`.
const SETUP_WAIT: std::time::Duration = std::time::Duration::from_secs(15);
/// How long before the session's end the client is told (`goAway`).
const GO_AWAY_NOTICE: std::time::Duration = std::time::Duration::from_secs(10);
/// Client events the pump has sent and the session not yet read.
const SESSION_CHANNEL: usize = 16;
/// Events for the client the session has sent and the pump not yet read.
const CLIENT_CHANNEL: usize = 64;
/// Events for the session translated and not yet sent: past this, the
/// client's socket is not read until the session reads.
const MAX_QUEUED: usize = 256;

/// The Live routes, static, so they win over the Gemini prefix's wildcard.
pub(crate) fn routes() -> Router<AppState> {
    let mut router = Router::new();
    for path in LIVE_PATHS {
        router = router.route(path, get(live).connect(live));
    }
    for path in CONSTRAINED_PATHS {
        router = router.route(path, get(constrained).connect(constrained));
    }
    router
}

/// A Google error, labelled as a realtime request for the metrics.
async fn google_error(response: Response, id: &str) -> Response {
    let mut response = google(response, id).await;
    response
        .extensions_mut()
        .insert(InferenceOperation("realtime"));
    response
}

/// `BidiGenerateContentConstrained`, which Google's ephemeral tokens
/// (`auth_tokens/…`) open: refused, naming the gateway's own.
async fn constrained(headers: HeaderMap) -> Response {
    let id = request_id(&headers);
    google_error(
        refused(
            "Google's ephemeral tokens are not taken: pass a gateway browser client secret (gwbs_) as the SDK's apiKey",
            PROBLEM_PATH,
            &id,
        ),
        &id,
    )
    .await
}

/// Who the client is, as far as is known before its `setup`.
struct Caller {
    identity: VerifiedIdentity,
    /// The alias a browser client secret is bound to; a key's is checked
    /// when the session opens.
    alias: Option<String>,
}

/// The value of `name` in the query `query`, decoded.
fn query_value(query: Option<&str>, name: &str) -> Option<String> {
    url::form_urlencoded::parse(query?.as_bytes())
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.into_owned())
}

/// The key in `headers`, as the Gemini API's endpoints take it.
fn header_key(headers: &HeaderMap) -> Option<String> {
    let bearer = headers
        .get("authorization")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split_once(char::is_whitespace))
        .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("Bearer"))
        .map(|(_, token)| token.trim().to_owned());
    bearer.or_else(|| {
        headers
            .get("x-goog-api-key")
            .and_then(|value| value.to_str().ok())
            .map(|value| value.trim().to_owned())
    })
}

async fn caller(
    state: &AppState,
    headers: &HeaderMap,
    query: Option<&str>,
    id: &str,
) -> Result<Caller, Response> {
    super::inference::admission_constraints(headers, PROBLEM_PATH, id)?;
    let scopes = [ApiKeyScope::Inference];
    let secret = |token: String| async move {
        browser_secret(state, headers, &token, &scopes, id, PROBLEM_PATH)
            .await
            .map(|secret| Caller {
                identity: secret.identity,
                alias: Some(secret.alias),
            })
    };
    if query_value(query, "access_token").is_some() {
        return Err(refused(
            "Google's ephemeral tokens are not taken: pass a gateway browser client secret (gwbs_) as the SDK's apiKey",
            PROBLEM_PATH,
            id,
        ));
    }
    if let Some(key) = query_value(query, "key") {
        if !key.starts_with(SECRET_PREFIX) {
            return Err(refused(
                "a URL takes only a browser client secret (gwbs_), never a gateway API key: mint a secret with your key and pass it as the SDK's apiKey",
                PROBLEM_PATH,
                id,
            ));
        }
        return secret(key).await;
    }
    let Some(key) = header_key(headers) else {
        return Err(unauthorized(
            ProblemCode::AuthenticationRequired,
            PROBLEM_PATH,
            id,
        ));
    };
    if key.starts_with(SECRET_PREFIX) {
        return secret(key).await;
    }
    if headers.contains_key(ORIGIN) {
        return Err(refused(
            "a web page may not send a gateway API key: have its server mint a browser client secret",
            PROBLEM_PATH,
            id,
        ));
    }
    let mut shared = headers.clone();
    if let Ok(value) = HeaderValue::from_str(&format!("Bearer {key}")) {
        shared.insert("authorization", value);
    }
    let identity = authenticate(state, &shared, &scopes, id, PROBLEM_PATH).await?;
    let end_user = end_user(headers, None, PROBLEM_PATH, id)?;
    Ok(Caller {
        identity: VerifiedIdentity {
            end_user,
            ..identity
        },
        alias: None,
    })
}

/// `BidiGenerateContent`: authenticates and upgrades; the session opens
/// once the client's `setup` names the model.
async fn live(
    State(state): State<AppState>,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
    upgrade: Result<WebSocketUpgrade, WebSocketUpgradeRejection>,
) -> Response {
    let id = request_id(&headers);
    let caller = match caller(&state, &headers, query.as_deref(), &id).await {
        Ok(caller) => caller,
        Err(response) => return google_error(response, &id).await,
    };
    let Ok(upgrade) = upgrade else {
        return google_error(
            problem_with_detail(
                StatusCode::BAD_REQUEST,
                ProblemCode::RealtimeRequestInvalid,
                "this endpoint takes a WebSocket upgrade only",
                PROBLEM_PATH,
                &id,
            ),
            &id,
        )
        .await;
    };
    let mut response = upgrade
        .max_message_size(MAX_CLIENT_MESSAGE_BYTES)
        .on_upgrade(move |socket| session(state, socket, caller, id));
    response
        .extensions_mut()
        .insert(InferenceOperation("realtime"));
    response
}

/// Closes `sink` with `close`, waiting at most the write timeout.
async fn close_socket(sink: &mut SplitSink<WebSocket, Message>, (code, reason): Close) {
    let frame = Message::Close(Some(CloseFrame {
        code,
        reason: reason.into(),
    }));
    let _ = tokio::time::timeout(SOCKET_WRITE_TIMEOUT, sink.send(frame)).await;
    let _ = tokio::time::timeout(SOCKET_WRITE_TIMEOUT, sink.close()).await;
}

/// The close for a refusal the shared code wrote: 1011 for the gateway's
/// or a provider's failure, 1008 otherwise, its problem code and detail
/// the reason.
async fn refusal_close(response: Response) -> Close {
    let code = response
        .extensions()
        .get::<crate::metrics::ProblemCode>()
        .map_or("inference_unavailable", |code| code.0);
    let close = if response.status().is_server_error() {
        CLOSE_ERROR
    } else {
        CLOSE_POLICY
    };
    let bytes = to_bytes(response.into_body(), 64 * 1024)
        .await
        .unwrap_or_default();
    let detail = serde_json::from_slice::<Value>(&bytes)
        .ok()
        .and_then(|problem| {
            problem
                .get("detail")
                .or_else(|| problem.get("title"))
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .unwrap_or_default();
    (close, close_reason(&format!("{code}: {detail}")))
}

/// The client's text (or JSON sent as binary), nothing for a ping, or
/// `Err` at its socket's end.
fn text_of(message: Option<Result<Message, axum::Error>>) -> Result<Option<String>, ()> {
    match message {
        Some(Ok(Message::Text(text))) => Ok(Some(text.as_str().to_owned())),
        // JSON sent as binary, as Google's own service sends it; anything
        // else is refused as a message that is not JSON.
        Some(Ok(Message::Binary(bytes))) => {
            Ok(Some(String::from_utf8(bytes.to_vec()).unwrap_or_default()))
        }
        Some(Ok(Message::Ping(_) | Message::Pong(_))) => Ok(None),
        Some(Ok(Message::Close(_)) | Err(_)) | None => Err(()),
    }
}

/// One upgraded socket: reads the `setup`, opens the session on its alias
/// and runs it through the translator.
async fn session(state: AppState, socket: WebSocket, caller: Caller, id: String) {
    let (mut sink, mut stream) = socket.split();
    let setup = tokio::time::timeout(SETUP_WAIT, async {
        loop {
            match text_of(stream.next().await) {
                Ok(Some(text)) => return Some(text),
                Ok(None) => {}
                Err(()) => return None,
            }
        }
    })
    .await;
    let text = match setup {
        Ok(Some(text)) => text,
        Ok(None) => return,
        Err(_) => {
            return close_socket(
                &mut sink,
                (
                    CLOSE_INVALID,
                    "gemini_request_unsupported: no setup came in 15 seconds".to_owned(),
                ),
            )
            .await;
        }
    };
    let (alias, settings) = match parse_setup(&text) {
        Ok(setup) => setup,
        Err(close) => return close_socket(&mut sink, close).await,
    };
    if !valid_alias(&alias) {
        return close_socket(
            &mut sink,
            (
                CLOSE_INVALID,
                "gemini_request_unsupported: setup.model must name a model alias of 1 to 128 characters".to_owned(),
            ),
        )
        .await;
    }
    if caller.alias.as_ref().is_some_and(|bound| *bound != alias) {
        return close_socket(
            &mut sink,
            (
                CLOSE_POLICY,
                "browser_credential_refused: this browser client secret is for another model alias"
                    .to_owned(),
            ),
        )
        .await;
    }
    let session = match state
        .inference()
        .open_realtime(&caller.identity, &alias, correlation(&id))
        .await
    {
        Ok(session) => session,
        Err(error) => {
            let close = refusal_close(refusal(error, PROBLEM_PATH, &id)).await;
            return close_socket(&mut sink, close).await;
        }
    };
    let session_id = session.id();
    tracing::info!(
        session_id = %session_id,
        organization_id = %caller.identity.organization_id.0,
        request_id = %id,
        "Gemini Live session opened"
    );
    let live = LiveClient::new(settings, session.dialect());
    let go_away = session
        .time_left()
        .checked_sub(GO_AWAY_NOTICE)
        .map(|wait| (Instant::now() + wait, GO_AWAY_NOTICE));
    let refusal_text: RefusalText = Box::new(move |error| {
        let response = refusal(error, PROBLEM_PATH, "");
        let code = response
            .extensions()
            .get::<crate::metrics::ProblemCode>()
            .map_or("inference_unavailable", |code| code.0);
        (
            code.to_owned(),
            format!("the gateway refused the next response: {code}"),
        )
    });
    let (to_session, session_rx) = tokio::sync::mpsc::channel::<RealtimeFrame>(SESSION_CHANNEL);
    let (client_tx, from_session) =
        futures::channel::mpsc::channel::<RealtimeFrame>(CLIENT_CHANNEL);
    let client_rx = Box::pin(futures::stream::unfold(session_rx, |mut rx| async move {
        rx.recv().await.map(|frame| (frame, rx))
    }));
    let (end, ()) = tokio::join!(
        session.run(client_tx, client_rx, refusal_text),
        pump(live, sink, stream, to_session, from_session, go_away),
    );
    tracing::info!(session_id = %session_id, end = ?end, "Gemini Live session ended");
}

/// Writes `message` to the client, at most the write timeout.
async fn send_client(sink: &mut SplitSink<WebSocket, Message>, message: &Value) -> bool {
    matches!(
        tokio::time::timeout(
            SOCKET_WRITE_TIMEOUT,
            sink.send(Message::Text(message.to_string().into())),
        )
        .await,
        Ok(Ok(()))
    )
}

/// Runs `live` between the client's socket and the session until the
/// session ends: the client's messages translated into the session's
/// events (queued, at most [`MAX_QUEUED`] before the socket waits), and the
/// session's events translated into the client's messages.
async fn pump(
    mut live: LiveClient,
    mut sink: SplitSink<WebSocket, Message>,
    mut stream: futures::stream::SplitStream<WebSocket>,
    to_session: tokio::sync::mpsc::Sender<RealtimeFrame>,
    mut from_session: futures::channel::mpsc::Receiver<RealtimeFrame>,
    mut go_away: Option<(Instant, std::time::Duration)>,
) {
    let mut to_session = Some(to_session);
    let mut queue: VecDeque<String> = VecDeque::new();
    let mut client_open = true;
    let mut out = Out::default();
    live.start(&mut out);
    queue.extend(out.session.drain(..));
    loop {
        let setup_by = live.setup_deadline();
        let go_away_at = go_away.map(|(at, _)| at);
        let sender = to_session.clone();
        let mut out = Out::default();
        tokio::select! {
            permit = async move { sender.expect("checked").reserve_owned().await },
                if to_session.is_some() && !queue.is_empty() => {
                match permit {
                    Ok(permit) => {
                        if let Some(text) = queue.pop_front() {
                            permit.send(RealtimeFrame::Text(text));
                        }
                    }
                    Err(_) => {
                        to_session = None;
                        queue.clear();
                    }
                }
                continue;
            }
            message = stream.next(), if client_open && queue.len() < MAX_QUEUED => {
                match text_of(message) {
                    Ok(Some(text)) => live.client_message(&text, &mut out),
                    Ok(None) => continue,
                    Err(()) => {
                        // The client closed or is gone: the session ends
                        // with it. A close is answered (the socket queued
                        // the answer; closing the sink sends it).
                        client_open = false;
                        to_session = None;
                        queue.clear();
                        let _ = tokio::time::timeout(SOCKET_WRITE_TIMEOUT, sink.close()).await;
                        continue;
                    }
                }
            }
            frame = from_session.next() => match frame {
                Some(RealtimeFrame::Text(text)) => live.session_event(&text, &mut out),
                Some(RealtimeFrame::Close(close)) => live.session_closed(close, &mut out),
                None => break,
            },
            () = async { tokio::time::sleep_until(setup_by.expect("checked")).await },
                if client_open && setup_by.is_some() => {
                live.setup_timed_out(&mut out);
            }
            () = async { tokio::time::sleep_until(go_away_at.expect("checked")).await },
                if client_open && go_away_at.is_some() => {
                let left = go_away.take().map_or(0, |(_, left)| left.as_secs());
                out.client.push(serde_json::json!({"goAway": {"timeLeft": format!("{left}s")}}));
            }
        }
        if !client_open {
            continue;
        }
        for message in &out.client {
            if !send_client(&mut sink, message).await {
                client_open = false;
                break;
            }
        }
        if client_open {
            if let Some(close) = out.close.take() {
                close_socket(&mut sink, close).await;
                client_open = false;
            }
        }
        if client_open {
            queue.extend(out.session.drain(..));
        } else {
            // Ending the session's input ends the session, which settles
            // what it holds; its last events are read and dropped.
            to_session = None;
            queue.clear();
        }
    }
    if client_open {
        close_socket(&mut sink, (translator::CLOSE_NORMAL, String::new())).await;
    }
}
