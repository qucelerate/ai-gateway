//! Realtime voice through the inference API (D-039), against fake OpenAI
//! and Azure OpenAI Realtime WebSocket servers: a session opens with an
//! inference key or a single-use client secret; each response is held
//! before it starts (grown in place, by only what the conversation added,
//! when it outgrew the hold) and settled with the usage its `response.done`
//! reports, the next held as soon as one settles; the session is one
//! request and one concurrency slot from open to close however many
//! responses it has; `session.update` is held to the route's output cap and
//! tools are refused where the route takes none; a budget that cannot hold
//! the next response ends the session with an error event and 1008; a
//! response cut off by a disconnect settles unknown; a session ends at its
//! longest duration, and when the client stops reading or its task is
//! dropped, releasing what it holds; traces number responses as Voice mode
//! does and keep transcripts, never audio; and the catalog and the database
//! refuse realtime on families with no realtime adapter.
//!
//! Needs `GATEWAY_TEST_DATABASE_URL`; runs the API profile, since data
//! planes keep no trace content.

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{
    Router,
    body::{Body, Bytes},
    extract::{
        State, WebSocketUpgrade,
        ws::{Message as ServerMessage, WebSocket},
    },
    http::{HeaderMap, Method, Uri},
    response::{IntoResponse, Response},
};
use futures::{SinkExt, StreamExt};
use gateway::{
    ApiKeyPepper, AppConfig, CatalogManifest, CatalogStore, GatewayCommand, IdentityStore,
    OrganizationId,
    domain::{
        credentials::CredentialCipher,
        identity::{ApiKeyScope, MembershipRole},
        trace_content::{content_aad, open_content},
    },
};
use serde_json::{Value, json};
use sqlx::{PgPool, postgres::PgPoolOptions};
use tokio_tungstenite::tungstenite::{
    Message, client::IntoClientRequest, protocol::frame::coding::CloseCode,
};
use uuid::Uuid;

const PEPPER: &str = "realtime-test-pepper-00000000000000000";

/// Prices: text in 2, cached 1, out 4; audio in 10, out 20.
const HOLD_INPUT_RATE: i64 = 10;
/// The dearest output rate (audio, 20) and the reasoning rate (the output
/// price, 4), as every token-priced output hold is.
const HOLD_OUTPUT_RATE: i64 = 24;
const OUTPUT_CAP: i64 = 1000;
const BASE_INPUT: i64 = 1024;
/// What the fake's usage costs: 20 text in at 2, 50 uncached audio in at
/// 10, 30 cached at 1; 20 text out at 4, 60 audio out at 20.
const RESPONSE_COST: i64 = 40 + 500 + 30 + 80 + 1200;

fn database_url() -> Option<String> {
    match std::env::var("GATEWAY_TEST_DATABASE_URL") {
        Ok(url) => Some(url),
        Err(_)
            if std::env::var_os("CI").is_some() || std::env::var_os("GITHUB_ACTIONS").is_some() =>
        {
            panic!("GATEWAY_TEST_DATABASE_URL must be set in CI")
        }
        Err(_) => None,
    }
}

async fn serve(app: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{address}")
}

/// What a fake realtime provider saw: each connection's path and query and
/// its credential header, and every event it received.
#[derive(Clone, Default)]
struct Upstream {
    connections: Arc<Mutex<Vec<(String, Option<String>)>>>,
    events: Arc<Mutex<Vec<Value>>>,
}

impl Upstream {
    fn events(&self) -> Vec<Value> {
        self.events.lock().unwrap().clone()
    }

    fn connections(&self) -> Vec<(String, Option<String>)> {
        self.connections.lock().unwrap().clone()
    }
}

/// A response's events, as OpenAI's GA Realtime API sends them, with the
/// usage every test prices.
fn response_events(id: &str) -> Vec<Value> {
    vec![
        json!({"type": "response.created", "event_id": "ev1",
               "response": {"id": id, "object": "realtime.response", "status": "in_progress"}}),
        json!({"type": "conversation.item.input_audio_transcription.completed",
               "event_id": "ev2", "item_id": "item_1", "content_index": 0,
               "transcript": "what time is it"}),
        json!({"type": "response.output_audio.delta", "event_id": "ev3",
               "response_id": id, "delta": "QVVESU9CWVRFUw=="}),
        json!({"type": "response.done", "event_id": "ev4", "response": {
            "id": id, "object": "realtime.response", "status": "completed",
            "output": [{"type": "message", "role": "assistant", "content": [
                {"type": "output_audio", "transcript": "it is noon"}]}],
            "usage": {"total_tokens": 180, "input_tokens": 100, "output_tokens": 80,
                "input_token_details": {"text_tokens": 40, "audio_tokens": 60,
                    "cached_tokens": 30,
                    "cached_tokens_details": {"text_tokens": 20, "audio_tokens": 10}},
                "output_token_details": {"text_tokens": 20, "audio_tokens": 60}}}}),
    ]
}

async fn fake_session(mut socket: WebSocket, upstream: Upstream) {
    let mut responses = 0;
    let send = |value: Value| ServerMessage::Text(value.to_string().into());
    if socket
        .send(send(json!({"type": "session.created", "event_id": "ev0",
                          "session": {"type": "realtime"}})))
        .await
        .is_err()
    {
        return;
    }
    while let Some(Ok(message)) = socket.next().await {
        let ServerMessage::Text(text) = message else {
            continue;
        };
        let event: Value = serde_json::from_str(text.as_str()).unwrap();
        upstream.events.lock().unwrap().push(event.clone());
        let events = match event["type"].as_str().unwrap_or("") {
            "session.update" => vec![json!({"type": "session.updated", "event_id": "evs",
                                           "session": event["session"]})],
            // Server-side turn detection: a response the client did not ask
            // for.
            "response.create" | "test.vad" => {
                responses += 1;
                response_events(&format!("resp_{responses}"))
            }
            // A response that starts and never ends.
            "test.hang" => {
                responses += 1;
                vec![response_events(&format!("resp_{responses}"))[0].clone()]
            }
            _ => Vec::new(),
        };
        for event in events {
            if socket.send(send(event)).await.is_err() {
                return;
            }
        }
    }
}

async fn fake_upstream() -> (String, Upstream) {
    async fn handle(
        State(upstream): State<Upstream>,
        uri: Uri,
        headers: HeaderMap,
        upgrade: WebSocketUpgrade,
    ) -> Response {
        let credential = headers
            .get("authorization")
            .or_else(|| headers.get("api-key"))
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        upstream.connections.lock().unwrap().push((
            uri.path_and_query()
                .map(|p| p.to_string())
                .unwrap_or_default(),
            credential,
        ));
        // A deployment whose provider will not open a session.
        if uri
            .query()
            .is_some_and(|query| query.contains("gpt-realtime-down"))
        {
            return Response::builder().status(503).body(Body::empty()).unwrap();
        }
        upgrade
            .on_upgrade(move |socket| fake_session(socket, upstream))
            .into_response()
    }
    let upstream = Upstream::default();
    let base = serve(Router::new().fallback(handle).with_state(upstream.clone())).await;
    (base, upstream)
}

#[derive(Clone, Default)]
struct Store(Arc<Mutex<Vec<(String, Vec<u8>)>>>);

impl Store {
    fn objects(&self) -> Vec<(String, Vec<u8>)> {
        self.0.lock().unwrap().clone()
    }
}

async fn store() -> (String, Store) {
    async fn handle(State(store): State<Store>, method: Method, uri: Uri, body: Bytes) -> Response {
        if method == Method::PUT {
            store
                .0
                .lock()
                .unwrap()
                .push((uri.path().to_owned(), body.to_vec()));
            return Response::new(Body::empty());
        }
        Response::builder().status(404).body(Body::empty()).unwrap()
    }
    let store = Store::default();
    let base = serve(Router::new().fallback(handle).with_state(store.clone())).await;
    (base, store)
}

fn capability(operation: &str, session_seconds: u32) -> Value {
    let mut capability = json!({"operation": operation, "max_input_bytes": 65536,
           "max_output_tokens": OUTPUT_CAP, "max_tokens_per_byte": 1,
           "tokenizer": "configured", "reservation_ttl_seconds": 60,
           "chat_input_count_mode": "unsupported"});
    if operation == "realtime" {
        capability["realtime"] =
            json!({"max_session_seconds": session_seconds, "max_input_tokens": 4096});
    }
    capability
}

fn price(deployment: &str, operation: &str) -> Value {
    json!({
        "deployment": deployment, "operation": operation,
        "input_minor_per_token": 2, "output_minor_per_token": 4,
        "cached_input_minor_per_token": 1, "reasoning_minor_per_token": 0,
        "other_minor_per_token": 0, "currency": "USD", "source": "realtime-test",
        "source_version": "v1", "confidence": "known",
        "audio_input_minor_per_token": 10, "audio_output_minor_per_token": 20
    })
}

fn deployment(name: &str, model: &str, key: &str, capabilities: Value) -> Value {
    json!({"name": name, "model": model, "location": null, "adapter_instance_key": key,
           "capabilities": capabilities})
}

fn manifest() -> Value {
    json!({
        "release": {"version": "realtime-1"},
        "providers": [
            {"adapter_instance_key": "openai-main", "family": "openai"},
            {"adapter_instance_key": "azure-openai-main", "family": "azure-openai"},
            {"adapter_instance_key": "gemini-main", "family": "gemini"}
        ],
        "deployments": [
            deployment("voice", "gpt-realtime", "openai-main",
                       json!([capability("realtime", 1800)])),
            deployment("voice-short", "gpt-realtime-mini", "openai-main",
                       json!([capability("realtime", 1)])),
            deployment("azure-voice", "my-realtime", "azure-openai-main",
                       json!([capability("realtime", 1800)])),
            deployment("gemini-chat", "gemini-2.5-flash", "gemini-main",
                       json!([capability("chat", 0)])),
            deployment("voice-down", "gpt-realtime-down", "openai-main",
                       json!([capability("realtime", 1800)]))
        ],
        "prices": [
            price("voice", "realtime"),
            price("voice-short", "realtime"),
            price("azure-voice", "realtime"),
            {"deployment": "gemini-chat", "operation": "chat",
             "input_minor_per_token": 1, "output_minor_per_token": 2,
             "cached_input_minor_per_token": 0, "reasoning_minor_per_token": 0,
             "other_minor_per_token": 0, "currency": "USD", "source": "realtime-test",
             "source_version": "v1", "confidence": "known"},
            price("voice-down", "realtime")
        ],
        "routes": [
            {"alias": "voice", "operation": "realtime", "deployment": "voice"},
            {"alias": "voice-short", "operation": "realtime", "deployment": "voice-short"},
            {"alias": "azure-voice", "operation": "realtime", "deployment": "azure-voice"},
            {"alias": "gemini-chat", "operation": "chat", "deployment": "gemini-chat"},
            {"alias": "voice-down", "operation": "realtime", "deployment": "voice-down"}
        ]
    })
}

/// An organization with `budget` to spend, a key, a rate-limit policy and
/// a trace policy keeping content.
async fn seed(pool: &PgPool, budget: i64) -> (OrganizationId, String, Uuid) {
    let identity = IdentityStore::new(
        pool.clone(),
        ApiKeyPepper::from_bytes(PEPPER.as_bytes()).unwrap(),
    );
    let suffix = Uuid::new_v4().simple().to_string();
    let org = identity
        .create_organization(&format!("realtime-{suffix}"), "Realtime test")
        .await
        .unwrap()
        .id;
    let user = identity
        .create_user(org, None, None, None, Some("organization_owner"))
        .await
        .unwrap()
        .id;
    identity
        .add_organization_membership(org, user, MembershipRole::Owner)
        .await
        .unwrap();
    let account = identity
        .create_service_account(org, user, None, "realtime")
        .await
        .unwrap()
        .id;
    let bearer = identity
        .create_api_key(org, account, &[ApiKeyScope::Inference], None, user)
        .await
        .unwrap()
        .bearer;
    sqlx::query(
        "INSERT INTO gateway.quota_bucket
             (id, organization_id, scope_kind, period_start, period_end, currency, limit_minor)
         VALUES ($1, $2, 'organization', now() - interval '1 day', now() + interval '1 day',
                 'USD', $3)",
    )
    .bind(Uuid::new_v4())
    .bind(org.0)
    .bind(budget)
    .execute(pool)
    .await
    .unwrap();
    let policy = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO gateway.rate_limit_policy
             (id, organization_id, scope_kind, requests_per_minute, max_concurrent)
         VALUES ($1, $2, 'organization', 100000, 50)",
    )
    .bind(policy)
    .bind(org.0)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO gateway.organization_trace_policy (organization_id, id, mode)
         VALUES ($1, gen_random_uuid(), 'organization')",
    )
    .bind(org.0)
    .execute(pool)
    .await
    .unwrap();
    let manifest: CatalogManifest = serde_json::from_value(manifest()).unwrap();
    CatalogStore::new(pool.clone())
        .apply(org, &manifest, manifest.digest().unwrap())
        .await
        .unwrap();
    (org, bearer, policy)
}

struct Stack {
    base: String,
    state: gateway::AppState,
    client: reqwest::Client,
    store: Store,
    openai: Upstream,
    azure: Upstream,
}

async fn stack(app_url: &str) -> Stack {
    let (openai_base, openai) = fake_upstream().await;
    let (azure_base, azure) = fake_upstream().await;
    let (store_base, store) = store().await;
    let vars = [
        ("DATABASE_URL", app_url.to_owned()),
        ("GATEWAY_PROFILE", "api".to_owned()),
        ("BIND_ADDR", "127.0.0.1:0".to_owned()),
        ("API_KEY_PEPPER", PEPPER.to_owned()),
        ("GATEWAY_CREDENTIAL_ENCRYPTION_KEY", "A".repeat(43)),
        ("OPENAI_API_KEY", "sk-realtime".to_owned()),
        ("OPENAI_BASE_URL", format!("{openai_base}/v1")),
        ("AZURE_OPENAI_API_KEY", "azure-realtime".to_owned()),
        ("AZURE_OPENAI_BASE_URL", azure_base),
        ("AZURE_OPENAI_API_VERSION", "2025-08-28".to_owned()),
        (
            "GATEWAY_INSTANCE_ID",
            format!("realtime-test-{}", Uuid::new_v4().simple()),
        ),
        ("GATEWAY_CONFIG_POLL_SECONDS", "1".to_owned()),
        ("GATEWAY_TRACE_STORE_BUCKET", "traces".to_owned()),
        ("GATEWAY_TRACE_STORE_REGION", "us-east-1".to_owned()),
        ("GATEWAY_TRACE_STORE_ENDPOINT", store_base),
        (
            "GATEWAY_TRACE_STORE_AWS_ACCESS_KEY_ID",
            "AKIDTRACES".to_owned(),
        ),
        (
            "GATEWAY_TRACE_STORE_AWS_SECRET_ACCESS_KEY",
            "trace-secret".to_owned(),
        ),
    ];
    let config = AppConfig::from_lookup(GatewayCommand::Run, &|name: &str| {
        vars.iter()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| value.clone())
    })
    .unwrap();
    let state = gateway::application::connect(&config).await.unwrap();
    Stack {
        base: serve(gateway::transport::router(state.clone())).await,
        state,
        client: reqwest::Client::new(),
        store,
        openai,
        azure,
    }
}

type Client =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// Opens a session on `model` with `bearer`, or `secret` as a subprotocol:
/// the socket and the subprotocol the gateway selected, or the refusal's
/// status and problem.
async fn open(
    stack: &Stack,
    model: Option<&str>,
    bearer: Option<&str>,
    secret: Option<&str>,
) -> Result<(Client, Option<String>), (u16, Value)> {
    let url = format!(
        "{}/api/inference/v1/realtime{}",
        stack.base.replacen("http", "ws", 1),
        model.map_or_else(String::new, |model| format!("?model={model}"))
    );
    let mut request = url.into_client_request().unwrap();
    if let Some(bearer) = bearer {
        request
            .headers_mut()
            .insert("authorization", format!("Bearer {bearer}").parse().unwrap());
    }
    if let Some(secret) = secret {
        request.headers_mut().insert(
            "sec-websocket-protocol",
            format!("realtime, gateway-client-secret.{secret}")
                .parse()
                .unwrap(),
        );
    }
    match tokio_tungstenite::connect_async(request).await {
        Ok((socket, response)) => Ok((
            socket,
            response
                .headers()
                .get("sec-websocket-protocol")
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned),
        )),
        Err(tokio_tungstenite::tungstenite::Error::Http(response)) => {
            let status = response.status().as_u16();
            let body = response
                .body()
                .as_ref()
                .and_then(|body| serde_json::from_slice(body).ok())
                .unwrap_or(Value::Null);
            Err((status, body))
        }
        Err(error) => panic!("{error}"),
    }
}

async fn send(socket: &mut Client, event: Value) {
    socket.send(Message::text(event.to_string())).await.unwrap();
}

/// The next event the gateway sends, or its close code.
async fn next(socket: &mut Client) -> Result<Value, Option<u16>> {
    loop {
        let message = tokio::time::timeout(Duration::from_secs(10), socket.next())
            .await
            .expect("the gateway sent nothing for 10 s");
        match message {
            Some(Ok(Message::Text(text))) => {
                return Ok(serde_json::from_str(text.as_str()).unwrap());
            }
            Some(Ok(Message::Close(frame))) => return Err(frame.map(|f| u16::from(f.code))),
            Some(Ok(_)) => continue,
            Some(Err(_)) | None => return Err(None),
        }
    }
}

/// Reads events until one of `kind`, returning it.
async fn until(socket: &mut Client, kind: &str) -> Value {
    loop {
        let event = next(socket).await.unwrap_or_else(|close| {
            panic!("closed ({close:?}) before {kind}");
        });
        if event["type"] == kind {
            return event;
        }
    }
}

/// Each reservation of `org`: its realtime response index, state, amount
/// held, and settled amount.
type Held = (Option<i32>, String, i64, Option<i64>);

async fn reservations(pool: &PgPool, org: OrganizationId) -> Vec<Held> {
    sqlx::query_as(
        "SELECT r.realtime_response, r.state, r.reserved_minor, u.amount_minor
         FROM gateway.accounting_reservation r
         LEFT JOIN gateway.accounting_usage u ON u.reservation_id = r.id
         WHERE r.organization_id = $1 ORDER BY r.realtime_response, r.created_at",
    )
    .bind(org.0)
    .fetch_all(pool)
    .await
    .unwrap()
}

/// `org`'s reservations once `ready` holds of them (they are written after
/// the events that cause them are forwarded).
async fn reservations_when(
    pool: &PgPool,
    org: OrganizationId,
    ready: impl Fn(&[Held]) -> bool,
) -> Vec<Held> {
    for _ in 0..100 {
        let held = reservations(pool, org).await;
        if ready(&held) {
            return held;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let held = reservations(pool, org).await;
    panic!("reservations never reached the expected state: {held:?}");
}

fn hold(input_bound: i64) -> i64 {
    input_bound * HOLD_INPUT_RATE + OUTPUT_CAP * HOLD_OUTPUT_RATE
}

/// The session's own reservation, response 0: it holds nothing.
fn own(state: &str) -> Held {
    (Some(0), state.to_owned(), 0, None)
}

/// What `policy` counts in flight: its counter less its release rows.
async fn in_flight(pool: &PgPool, policy: Uuid) -> i64 {
    sqlx::query_scalar(
        "SELECT (c.in_flight - COALESCE((SELECT sum(x.released) FROM gateway.rate_limit_release x
                                          WHERE x.policy_id = c.policy_id), 0))::BIGINT
         FROM gateway.rate_limit_counter c WHERE c.policy_id = $1",
    )
    .bind(policy)
    .fetch_one(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn a_realtime_session_is_held_per_response_settled_and_traced() {
    let Some(app_url) = database_url() else {
        return;
    };
    let pool = PgPoolOptions::new()
        .max_connections(4)
        .connect(&app_url)
        .await
        .unwrap();
    gateway::persistence::migrations::run(&pool).await.unwrap();
    let (org, bearer, policy) = seed(&pool, 1_000_000_000).await;
    let stack = stack(&app_url).await;

    // Not a WebSocket upgrade: refused before anything is held.
    let plain = stack
        .client
        .get(format!(
            "{}/api/inference/v1/realtime?model=voice",
            stack.base
        ))
        .bearer_auth(&bearer)
        .send()
        .await
        .unwrap();
    assert_eq!(plain.status().as_u16(), 400);
    let problem: Value = plain.json().await.unwrap();
    assert_eq!(problem["code"], "realtime_request_invalid");
    // An alias with no realtime route, and no credential at all.
    let (status, problem) = open(&stack, Some("gemini-chat"), Some(&bearer), None)
        .await
        .err()
        .unwrap();
    assert_eq!(
        (status, problem["code"].as_str()),
        (404, Some("realtime_unsupported"))
    );
    let (status, problem) = open(&stack, Some("voice"), None, None).await.err().unwrap();
    assert_eq!(
        (status, problem["code"].as_str()),
        (401, Some("authentication_required"))
    );
    assert!(reservations(&pool, org).await.is_empty());

    // Opening holds the session (response 0, nothing held) and its first
    // response: the output cap and the base input.
    let (mut socket, protocol) = open(&stack, Some("voice"), Some(&bearer), None)
        .await
        .unwrap();
    assert_eq!(protocol, None);
    assert_eq!(
        reservations(&pool, org).await,
        vec![
            own("claimed"),
            (Some(1), "claimed".to_owned(), hold(BASE_INPUT), None)
        ]
    );
    assert_eq!(in_flight(&pool, policy).await, 1);
    assert_eq!(
        until(&mut socket, "session.created").await["type"],
        "session.created"
    );
    // The gateway held the provider's output to the cap before anything.
    let (path, credential) = stack.openai.connections().pop().unwrap();
    assert_eq!(path, "/v1/realtime?model=gpt-realtime");
    assert_eq!(credential.as_deref(), Some("Bearer sk-realtime"));
    until(&mut socket, "session.updated").await;
    assert_eq!(
        stack.openai.events()[0]["session"],
        json!({"type": "realtime", "max_output_tokens": OUTPUT_CAP})
    );

    // A session update without a cap, or with "inf", is held to the cap;
    // one above it, or with tools the route does not take, is refused.
    send(
        &mut socket,
        json!({"type": "session.update", "session": {"type": "realtime",
               "instructions": "Be brief.", "max_output_tokens": "inf"}}),
    )
    .await;
    until(&mut socket, "session.updated").await;
    assert_eq!(
        stack.openai.events().last().unwrap()["session"]["max_output_tokens"],
        OUTPUT_CAP
    );
    send(
        &mut socket,
        json!({"type": "session.update", "event_id": "too-many",
               "session": {"max_output_tokens": OUTPUT_CAP + 1}}),
    )
    .await;
    let error = until(&mut socket, "error").await;
    assert_eq!(error["error"]["code"], "realtime_output_cap_exceeded");
    assert_eq!(error["error"]["event_id"], "too-many");
    send(
        &mut socket,
        json!({"type": "session.update",
               "session": {"tools": [{"type": "function", "name": "clock"}]}}),
    )
    .await;
    assert_eq!(
        until(&mut socket, "error").await["error"]["code"],
        "tools_unsupported"
    );
    send(
        &mut socket,
        json!({"type": "response.create", "response": {"max_output_tokens": 5000}}),
    )
    .await;
    assert_eq!(
        until(&mut socket, "error").await["error"]["code"],
        "realtime_output_cap_exceeded"
    );
    // Neither refused event reached the provider.
    assert_eq!(stack.openai.events().len(), 2);

    // A response: the instructions grew the conversation past the first
    // hold, so the hold grows in place before the event goes on; it
    // settles at what response.done reports, and the next is held at once,
    // at the conversation it leaves.
    send(&mut socket, json!({"type": "response.create"})).await;
    let done = until(&mut socket, "response.done").await;
    assert_eq!(done["response"]["usage"]["input_tokens"], 100);
    assert_eq!(
        stack.openai.events().last().unwrap()["response"]["max_output_tokens"],
        OUTPUT_CAP
    );
    let instructions = "Be brief.".len() as i64;
    let held = reservations_when(&pool, org, |held| held.len() == 3).await;
    assert_eq!(
        held,
        vec![
            own("claimed"),
            (
                Some(1),
                "settled".to_owned(),
                hold(BASE_INPUT + instructions),
                Some(RESPONSE_COST)
            ),
            (
                Some(2),
                "claimed".to_owned(),
                hold(180 + instructions + BASE_INPUT),
                None
            ),
        ]
    );
    // The grown hold's trace says what it held.
    let bound: i64 = sqlx::query_scalar(
        "SELECT t.input_bound FROM gateway.inference_trace t
         JOIN gateway.accounting_reservation r ON r.id = t.reservation_id
         WHERE r.organization_id = $1 AND r.realtime_response = 1",
    )
    .bind(org.0)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(bound, BASE_INPUT + instructions);

    // Server-side turn detection, after the client added text: the provider
    // starts a response itself; it takes the hold, grown in place again,
    // and settles.
    let item = json!({"type": "message", "role": "user",
                      "content": [{"type": "input_text", "text": "and the date?"}]});
    let added = item.to_string().len() as i64;
    send(
        &mut socket,
        json!({"type": "conversation.item.create", "item": item}),
    )
    .await;
    send(&mut socket, json!({"type": "test.vad"})).await;
    until(&mut socket, "response.done").await;
    let held = reservations_when(&pool, org, |held| held.len() == 4).await;
    assert_eq!(
        held[2],
        (
            Some(2),
            "settled".to_owned(),
            hold(180 + instructions + BASE_INPUT + added),
            Some(RESPONSE_COST)
        )
    );
    assert_eq!(held[3].1, "claimed");

    // However many responses, the session is one request, and one in
    // flight.
    let slots: Vec<i32> =
        sqlx::query_scalar("SELECT slots FROM gateway.rate_limit_counter WHERE policy_id = $1")
            .bind(policy)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(slots.iter().sum::<i32>(), 1);
    assert_eq!(in_flight(&pool, policy).await, 1);

    // A response the client's disconnect cuts off settles unknown, and is
    // reconciled; the session's own reservation is released.
    send(&mut socket, json!({"type": "test.hang"})).await;
    until(&mut socket, "response.created").await;
    socket.close(None).await.unwrap();
    let held = reservations_when(&pool, org, |held| {
        held.len() == 4 && held[3].1 == "unknown" && held[0].1 == "released"
    })
    .await;
    assert_eq!(held[3].3, None);
    assert_eq!(in_flight(&pool, policy).await, 0);
    let reconciled: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM gateway.accounting_reconciliation c
         JOIN gateway.accounting_reservation r ON r.id = c.reservation_id
         WHERE r.organization_id = $1 AND r.realtime_response = 3",
    )
    .bind(org.0)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(reconciled, 1);

    // Traces keep the transcripts and usage, never the audio, and number
    // the responses as they started, as Voice mode does: growing a hold
    // never skips a number.
    let documents = traces(&pool, org, &stack.store, 2).await;
    let first = &documents[0];
    assert_eq!(first["request"]["operation"], "realtime");
    assert_eq!(first["request"]["response"], 1);
    assert_eq!(documents[1]["request"]["response"], 2);
    assert_eq!(first["response"]["transcript"], "it is noon");
    assert_eq!(first["response"]["usage"]["output_audio_tokens"], 60);
    // What the user said during the first response goes with the next.
    assert_eq!(
        documents[1]["request"]["input_transcripts"],
        json!(["what time is it"])
    );
    for document in &documents {
        assert!(!document.to_string().contains("QVVESU9CWVRFUw=="));
    }
}

/// The trace documents recorded for `org`, decrypted, once `count` are.
async fn traces(pool: &PgPool, org: OrganizationId, store: &Store, count: usize) -> Vec<Value> {
    type Row = (Uuid, Option<String>, Option<String>, Option<Vec<u8>>);
    for _ in 0..100 {
        let rows: Vec<Row> = sqlx::query_as(
            "SELECT trace_id, object_name, key_id, sealed_key
             FROM gateway.inference_trace_content
             WHERE organization_id = $1 AND state = 'stored' ORDER BY started_at",
        )
        .bind(org.0)
        .fetch_all(pool)
        .await
        .unwrap();
        if rows.len() >= count {
            let objects = store.objects();
            return rows
                .into_iter()
                .map(|(trace_id, object, key_id, sealed_key)| {
                    let object = object.unwrap();
                    let sealed = objects
                        .iter()
                        .find(|(path, _)| path.ends_with(&object))
                        .map(|(_, body)| body.clone())
                        .unwrap();
                    let cipher = CredentialCipher::new(&[0_u8; 32]).unwrap();
                    let key = cipher
                        .open_trace_content_key(
                            org,
                            trace_id,
                            key_id.as_deref().unwrap(),
                            sealed_key.as_deref().unwrap(),
                        )
                        .unwrap();
                    let plaintext =
                        open_content(&key, &content_aad(org, trace_id), &sealed).unwrap();
                    serde_json::from_slice(&plaintext).unwrap()
                })
                .collect();
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("trace content was not recorded");
}

#[tokio::test]
async fn client_secrets_open_one_session_on_their_alias() {
    let Some(app_url) = database_url() else {
        return;
    };
    let pool = PgPoolOptions::new()
        .max_connections(4)
        .connect(&app_url)
        .await
        .unwrap();
    gateway::persistence::migrations::run(&pool).await.unwrap();
    let (org, bearer, _) = seed(&pool, 1_000_000_000).await;
    let stack = stack(&app_url).await;
    let mint = |body: Value| {
        let request = stack
            .client
            .post(format!(
                "{}/api/inference/v1/realtime/client_secrets",
                stack.base
            ))
            .bearer_auth(&bearer)
            .json(&body);
        async move {
            let response = request.send().await.unwrap();
            (
                response.status().as_u16(),
                response.json::<Value>().await.unwrap(),
            )
        }
    };
    // Bounds, and an alias with no realtime route.
    let (status, problem) = mint(json!({"model": "voice", "expires_in": 5})).await;
    assert_eq!(
        (status, problem["code"].as_str()),
        (400, Some("realtime_request_invalid"))
    );
    let (status, problem) = mint(json!({"model": "gemini-chat"})).await;
    assert_eq!(
        (status, problem["code"].as_str()),
        (404, Some("realtime_unsupported"))
    );

    let (status, secret) = mint(json!({"model": "voice", "expires_in": 30})).await;
    assert_eq!(status, 200, "{secret}");
    assert_eq!(secret["model"], "voice");
    let value = secret["value"].as_str().unwrap().to_owned();
    assert!(value.starts_with("gwrt_"));
    let expires_at = secret["expires_at"].as_i64().unwrap();
    let now = chrono::Utc::now().timestamp();
    assert!((now + 25..=now + 35).contains(&expires_at));
    // Only its hash is stored.
    let stored: Vec<u8> = sqlx::query_scalar(
        "SELECT secret_hash FROM gateway.realtime_client_secret WHERE organization_id = $1",
    )
    .bind(org.0)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(stored.len(), 32);
    assert_ne!(stored, value.as_bytes());

    // Bound to its alias: another refuses it, and leaves it unspent.
    let (status, problem) = open(&stack, Some("voice-short"), None, Some(&value))
        .await
        .err()
        .unwrap();
    assert_eq!(
        (status, problem["code"].as_str()),
        (401, Some("realtime_secret_invalid"))
    );
    // On its alias it opens one session, selecting `realtime`.
    let (mut socket, protocol) = open(&stack, Some("voice"), None, Some(&value))
        .await
        .unwrap();
    assert_eq!(protocol.as_deref(), Some("realtime"));
    until(&mut socket, "session.created").await;
    socket.close(None).await.unwrap();
    // Single use.
    let (status, problem) = open(&stack, Some("voice"), None, Some(&value))
        .await
        .err()
        .unwrap();
    assert_eq!(
        (status, problem["code"].as_str()),
        (401, Some("realtime_secret_invalid"))
    );
    // The unused hold, and the session's own, are released once the
    // client goes.
    reservations_when(&pool, org, |held| {
        held.len() == 2 && held.iter().all(|held| held.1 == "released")
    })
    .await;

    // An expired secret, and one whose key was revoked.
    let (_, expired) = mint(json!({"model": "voice", "expires_in": 10})).await;
    sqlx::query(
        "UPDATE gateway.realtime_client_secret
         SET created_at = now() - interval '20 seconds', expires_at = now() - interval '1 second'
         WHERE organization_id = $1 AND used_at IS NULL",
    )
    .bind(org.0)
    .execute(&pool)
    .await
    .unwrap();
    let (status, _) = open(&stack, None, None, expired["value"].as_str())
        .await
        .err()
        .unwrap();
    assert_eq!(status, 401);
    let (_, revoked) = mint(json!({"model": "voice"})).await;
    sqlx::query(
        "UPDATE gateway.api_key SET status = 'revoked', revoked_at = now()
         WHERE organization_id = $1",
    )
    .bind(org.0)
    .execute(&pool)
    .await
    .unwrap();
    let (status, _) = open(&stack, None, None, revoked["value"].as_str())
        .await
        .err()
        .unwrap();
    assert_eq!(status, 401);
}

#[tokio::test]
async fn a_budget_that_cannot_hold_the_next_response_ends_the_session() {
    let Some(app_url) = database_url() else {
        return;
    };
    let pool = PgPoolOptions::new()
        .max_connections(4)
        .connect(&app_url)
        .await
        .unwrap();
    gateway::persistence::migrations::run(&pool).await.unwrap();
    // Room for the first hold, not for the next once the first is charged.
    let budget = hold(BASE_INPUT) + 1000;
    let (org, bearer, _) = seed(&pool, budget).await;
    let stack = stack(&app_url).await;
    let (mut socket, _) = open(&stack, Some("voice"), Some(&bearer), None)
        .await
        .unwrap();
    send(&mut socket, json!({"type": "response.create"})).await;
    until(&mut socket, "response.done").await;
    let error = until(&mut socket, "error").await;
    assert_eq!(error["error"]["code"], "quota_exceeded");
    let close = loop {
        match next(&mut socket).await {
            Ok(_) => continue,
            Err(code) => break code,
        }
    };
    assert_eq!(close, Some(u16::from(CloseCode::Policy)));
    // The provider was told to stop.
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(
        stack
            .openai
            .events()
            .iter()
            .any(|event| event["type"] == "response.cancel")
    );
    let held = reservations_when(&pool, org, |held| {
        held.len() == 2 && held[0].1 == "released"
    })
    .await;
    assert_eq!(
        held,
        vec![
            own("released"),
            (
                Some(1),
                "settled".to_owned(),
                hold(BASE_INPUT),
                Some(RESPONSE_COST)
            )
        ]
    );
}

#[tokio::test]
async fn a_session_ends_at_its_longest_duration_and_azure_is_served() {
    let Some(app_url) = database_url() else {
        return;
    };
    let pool = PgPoolOptions::new()
        .max_connections(4)
        .connect(&app_url)
        .await
        .unwrap();
    gateway::persistence::migrations::run(&pool).await.unwrap();
    let (org, bearer, _) = seed(&pool, 1_000_000_000).await;
    let stack = stack(&app_url).await;

    // One second long: the client is told, and the hold released.
    let (mut socket, _) = open(&stack, Some("voice-short"), Some(&bearer), None)
        .await
        .unwrap();
    let error = until(&mut socket, "error").await;
    assert_eq!(error["error"]["code"], "realtime_session_expired");
    let close = loop {
        match next(&mut socket).await {
            Ok(_) => continue,
            Err(code) => break code,
        }
    };
    assert_eq!(close, Some(1000));
    reservations_when(&pool, org, |held| {
        held.len() == 2 && held.iter().all(|held| held.1 == "released")
    })
    .await;

    // Azure OpenAI: the GA endpoint, the deployment as the model, the key
    // as `api-key`.
    let (mut socket, _) = open(&stack, Some("azure-voice"), Some(&bearer), None)
        .await
        .unwrap();
    send(&mut socket, json!({"type": "response.create"})).await;
    until(&mut socket, "response.done").await;
    let (path, credential) = stack.azure.connections().pop().unwrap();
    assert_eq!(path, "/openai/v1/realtime?model=my-realtime");
    assert_eq!(credential.as_deref(), Some("azure-realtime"));
    // Ordered by response: both sessions' own, both first responses, the
    // second session's next hold.
    let held = reservations_when(&pool, org, |held| held.len() == 5).await;
    assert_eq!(held[3].1, "settled");
    assert_eq!(held[3].3, Some(RESPONSE_COST));
    socket.close(None).await.unwrap();
}

#[tokio::test]
async fn the_catalog_refuses_realtime_where_no_adapter_serves_it() {
    let Some(app_url) = database_url() else {
        return;
    };
    let pool = PgPoolOptions::new()
        .max_connections(2)
        .connect(&app_url)
        .await
        .unwrap();
    gateway::persistence::migrations::run(&pool).await.unwrap();
    let (org, _, _) = seed(&pool, 1_000_000_000).await;
    // Realtime on Gemini, or realtime limits on chat, fail validation.
    let mut value = manifest();
    value["deployments"][3]["capabilities"] = json!([capability("realtime", 60)]);
    value["prices"][3] = price("gemini-chat", "realtime");
    value["routes"][3]["operation"] = "realtime".into();
    let gemini: CatalogManifest = serde_json::from_value(value).unwrap();
    assert!(gemini.validate().is_err());
    let mut value = manifest();
    value["deployments"][3]["capabilities"][0]["realtime"] =
        json!({"max_session_seconds": 60, "max_input_tokens": 100});
    let chat: CatalogManifest = serde_json::from_value(value).unwrap();
    assert!(chat.validate().is_err());

    // The database refuses it however it is written: a realtime capability
    // under a Gemini deployment, in a release of its own.
    let mut tx = pool.begin().await.unwrap();
    let release: Uuid = sqlx::query_scalar(
        "INSERT INTO gateway.catalog_release (id, organization_id, version, digest)
         VALUES (gen_random_uuid(), $1, 'realtime-guard', sha256(gen_random_uuid()::TEXT::BYTEA))
         RETURNING id",
    )
    .bind(org.0)
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    let source: Uuid = sqlx::query_scalar(
        "SELECT release_id FROM gateway.catalog_deployment
         WHERE organization_id = $1 AND name = 'gemini-chat'",
    )
    .bind(org.0)
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    let account: Uuid = sqlx::query_scalar(
        "INSERT INTO gateway.catalog_provider_account
         SELECT (jsonb_populate_record(p, jsonb_build_object(
                    'id', gen_random_uuid(), 'release_id', $3::UUID))).*
         FROM gateway.catalog_provider_account p
         WHERE p.organization_id = $1 AND p.release_id = $2 AND p.family = 'gemini'
         RETURNING id",
    )
    .bind(org.0)
    .bind(source)
    .bind(release)
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    let deployment_id: Uuid = sqlx::query_scalar(
        "INSERT INTO gateway.catalog_deployment
         SELECT (jsonb_populate_record(d, jsonb_build_object(
                    'id', gen_random_uuid(), 'release_id', $3::UUID,
                    'provider_account_id', $4::UUID))).*
         FROM gateway.catalog_deployment d
         WHERE d.organization_id = $1 AND d.release_id = $2 AND d.name = 'gemini-chat'
         RETURNING id",
    )
    .bind(org.0)
    .bind(source)
    .bind(release)
    .bind(account)
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    let refused = sqlx::query(
        "INSERT INTO gateway.catalog_capability
         SELECT (jsonb_populate_record(c, jsonb_build_object(
                    'id', gen_random_uuid(), 'release_id', $3::UUID,
                    'deployment_id', $4::UUID, 'operation', 'realtime',
                    'realtime_session_seconds', 60, 'realtime_input_tokens', 100))).*
         FROM gateway.catalog_capability c
         JOIN gateway.catalog_deployment d
           ON d.organization_id = c.organization_id AND d.release_id = c.release_id
          AND d.id = c.deployment_id
         WHERE c.organization_id = $1 AND d.release_id = $2 AND d.name = 'gemini-chat'",
    )
    .bind(org.0)
    .bind(source)
    .bind(release)
    .bind(deployment_id)
    .execute(&mut *tx)
    .await;
    let message = refused.unwrap_err().to_string();
    assert!(message.contains("realtime"), "{message}");
    tx.rollback().await.ok();
}

/// Sets `policy`'s tokens per minute and recounts its counter.
async fn limit_tokens(pool: &PgPool, policy: Uuid, tokens_per_minute: i32) {
    sqlx::query("UPDATE gateway.rate_limit_policy SET tokens_per_minute = $2 WHERE id = $1")
        .bind(policy)
        .bind(tokens_per_minute)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("SELECT gateway.seed_rate_limit_counter($1)")
        .bind(policy)
        .execute(pool)
        .await
        .unwrap();
}

/// The tokens `policy` counts in its window: its counter's ring and its
/// release rows'.
async fn window_tokens(pool: &PgPool, policy: Uuid) -> i64 {
    sqlx::query_scalar(
        "SELECT ((SELECT COALESCE(sum(t), 0) FROM unnest(c.token_slots) t)
              + COALESCE((SELECT sum(t) FROM gateway.rate_limit_release x, unnest(x.token_slots) t
                          WHERE x.policy_id = c.policy_id), 0))::BIGINT
         FROM gateway.rate_limit_counter c WHERE c.policy_id = $1",
    )
    .bind(policy)
    .fetch_one(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn a_hold_grows_by_only_what_the_conversation_adds() {
    let Some(app_url) = database_url() else {
        return;
    };
    let pool = PgPoolOptions::new()
        .max_connections(4)
        .connect(&app_url)
        .await
        .unwrap();
    gateway::persistence::migrations::run(&pool).await.unwrap();
    let instructions = "Be brief.".len() as i64;
    let update = json!({"type": "session.update",
                        "session": {"type": "realtime", "instructions": "Be brief."}});

    // A budget for the larger hold, not for it and the smaller together.
    let (org, bearer, _) = seed(&pool, 2 * hold(BASE_INPUT) - 1).await;
    let stack = stack(&app_url).await;
    let (mut socket, _) = open(&stack, Some("voice"), Some(&bearer), None)
        .await
        .unwrap();
    until(&mut socket, "session.created").await;
    send(&mut socket, update.clone()).await;
    until(&mut socket, "session.updated").await;
    send(&mut socket, json!({"type": "response.create"})).await;
    let done = until(&mut socket, "response.done").await;
    assert_eq!(done["response"]["status"], "completed");
    let held = reservations_when(&pool, org, |held| held.len() == 3).await;
    assert_eq!(
        held[1],
        (
            Some(1),
            "settled".to_owned(),
            hold(BASE_INPUT + instructions),
            Some(RESPONSE_COST)
        )
    );
    // The budget holds exactly what is held, and was charged what was used.
    let (reserved, consumed): (i64, i64) = sqlx::query_as(
        "SELECT reserved_minor, consumed_minor FROM gateway.quota_bucket WHERE organization_id = $1",
    )
    .bind(org.0)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        (reserved, consumed),
        (hold(BASE_INPUT + instructions + 180), RESPONSE_COST)
    );
    socket.close(None).await.unwrap();

    // Tokens per minute room for the larger hold, not for both: the growth
    // counts what it adds, and settling counts what was used.
    let (org, bearer, policy) = seed(&pool, 1_000_000_000).await;
    let first = BASE_INPUT + OUTPUT_CAP;
    limit_tokens(&pool, policy, (2 * first) as i32 - 1).await;
    let (mut socket, _) = open(&stack, Some("voice"), Some(&bearer), None)
        .await
        .unwrap();
    until(&mut socket, "session.created").await;
    send(&mut socket, update).await;
    until(&mut socket, "session.updated").await;
    send(&mut socket, json!({"type": "response.create"})).await;
    let done = until(&mut socket, "response.done").await;
    assert_eq!(done["response"]["status"], "completed");
    let held = reservations_when(&pool, org, |held| held.len() == 3).await;
    assert_eq!(held[1].1, "settled");
    // The 180 tokens used, and the next hold.
    assert_eq!(
        window_tokens(&pool, policy).await,
        180 + BASE_INPUT + instructions + 180 + OUTPUT_CAP
    );
    socket.close(None).await.unwrap();
}

#[tokio::test]
async fn a_session_keeps_one_concurrency_slot_from_open_to_close() {
    let Some(app_url) = database_url() else {
        return;
    };
    let pool = PgPoolOptions::new()
        .max_connections(4)
        .connect(&app_url)
        .await
        .unwrap();
    gateway::persistence::migrations::run(&pool).await.unwrap();
    let (org, bearer, policy) = seed(&pool, 1_000_000_000).await;
    sqlx::query("UPDATE gateway.rate_limit_policy SET max_concurrent = 1 WHERE id = $1")
        .bind(policy)
        .execute(&pool)
        .await
        .unwrap();
    let stack = stack(&app_url).await;
    let (mut socket, _) = open(&stack, Some("voice"), Some(&bearer), None)
        .await
        .unwrap();
    until(&mut socket, "session.created").await;
    assert_eq!(in_flight(&pool, policy).await, 1);
    let (status, problem) = open(&stack, Some("voice"), Some(&bearer), None)
        .await
        .err()
        .unwrap();
    assert_eq!(status, 429, "{problem}");

    // Between one response settling and the next being held, the session
    // is still in flight: with the policy locked, as admission locks it,
    // the next hold waits, and the settled response has not given the slot
    // back.
    let mut lock = pool.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM gateway.rate_limit_policy WHERE id = $1 FOR UPDATE")
        .bind(policy)
        .execute(&mut *lock)
        .await
        .unwrap();
    send(&mut socket, json!({"type": "response.create"})).await;
    until(&mut socket, "response.done").await;
    reservations_when(&pool, org, |held| {
        held.iter().any(|held| held.1 == "settled")
    })
    .await;
    assert_eq!(in_flight(&pool, policy).await, 1);
    lock.rollback().await.unwrap();
    reservations_when(&pool, org, |held| held.len() == 3).await;
    assert_eq!(in_flight(&pool, policy).await, 1);

    // Closed, the slot is free.
    socket.close(None).await.unwrap();
    reservations_when(&pool, org, |held| held[0].1 == "released").await;
    assert_eq!(in_flight(&pool, policy).await, 0);
    let (socket, _) = open(&stack, Some("voice"), Some(&bearer), None)
        .await
        .unwrap();
    drop(socket);
}

/// A client that never takes a frame.
struct Stalled;

impl<Frame> futures::Sink<Frame> for Stalled {
    type Error = ();

    fn poll_ready(
        self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Result<(), ()>> {
        std::task::Poll::Pending
    }

    fn start_send(self: std::pin::Pin<&mut Self>, _: Frame) -> Result<(), ()> {
        Ok(())
    }

    fn poll_flush(
        self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Result<(), ()>> {
        std::task::Poll::Pending
    }

    fn poll_close(
        self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Result<(), ()>> {
        std::task::Poll::Pending
    }
}

/// Opens a session on `alias` straight through the facade, for a client
/// the test makes.
async fn open_direct(
    stack: &Stack,
    pool: &PgPool,
    bearer: &str,
    alias: &str,
) -> gateway::application::realtime::RealtimeSession {
    let identity = IdentityStore::new(
        pool.clone(),
        ApiKeyPepper::from_bytes(PEPPER.as_bytes()).unwrap(),
    )
    .verify_bearer_key(bearer, ApiKeyScope::Inference)
    .await
    .unwrap()
    .unwrap();
    stack
        .state
        .inference()
        .open_realtime(
            &identity,
            alias,
            gateway::domain::inference::CorrelationId::new(),
        )
        .await
        .unwrap()
}

fn refusal_text() -> gateway::application::realtime::RefusalText {
    Box::new(|_| ("refused".to_owned(), "refused".to_owned()))
}

#[tokio::test]
async fn a_peer_that_stops_reading_or_a_dropped_task_releases_the_session() {
    use gateway::application::realtime::SessionEnd;
    let Some(app_url) = database_url() else {
        return;
    };
    let pool = PgPoolOptions::new()
        .max_connections(4)
        .connect(&app_url)
        .await
        .unwrap();
    gateway::persistence::migrations::run(&pool).await.unwrap();
    let (org, bearer, policy) = seed(&pool, 1_000_000_000).await;
    let stack = stack(&app_url).await;
    let released = |count: usize| {
        let pool = pool.clone();
        async move {
            reservations_when(&pool, org, |held| {
                held.len() == count && held.iter().all(|held| held.1 == "released")
            })
            .await
        }
    };

    // A client that stops reading, in a session of one second: the
    // session ends at its end, though the write never finished, and what
    // it held is released before any farewell is written.
    let session = open_direct(&stack, &pool, &bearer, "voice-short").await;
    let run = tokio::spawn(session.run(Stalled, futures::stream::pending(), refusal_text()));
    let started = std::time::Instant::now();
    released(2).await;
    assert!(started.elapsed() < Duration::from_secs(4));
    assert_eq!(in_flight(&pool, policy).await, 0);
    let end = tokio::time::timeout(Duration::from_secs(15), run)
        .await
        .expect("the session outlived its end")
        .unwrap();
    assert_eq!(end, SessionEnd::Expired);

    // In a long session, a write the client does not take for the write
    // timeout ends it.
    let session = open_direct(&stack, &pool, &bearer, "voice").await;
    let started = std::time::Instant::now();
    let end = tokio::time::timeout(
        Duration::from_secs(20),
        session.run(Stalled, futures::stream::pending(), refusal_text()),
    )
    .await
    .expect("a stalled client held the session");
    assert_eq!(end, SessionEnd::ClientStalled);
    assert!(
        started.elapsed()
            >= gateway::application::realtime::SOCKET_WRITE_TIMEOUT - Duration::from_millis(100)
    );
    released(4).await;

    // The session's task dropped mid-session: what it holds is still
    // released, on a task of its own.
    let session = open_direct(&stack, &pool, &bearer, "voice").await;
    let client = futures::sink::drain().sink_map_err(|never| match never {});
    let run = tokio::spawn(session.run(client, futures::stream::pending(), refusal_text()));
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(in_flight(&pool, policy).await, 1);
    run.abort();
    assert!(run.await.unwrap_err().is_cancelled());
    released(6).await;
    assert_eq!(in_flight(&pool, policy).await, 0);
}

#[tokio::test]
async fn a_grown_hold_is_counted_in_the_current_window() {
    let Some(app_url) = database_url() else {
        return;
    };
    let pool = PgPoolOptions::new()
        .max_connections(4)
        .connect(&app_url)
        .await
        .unwrap();
    gateway::persistence::migrations::run(&pool).await.unwrap();
    let (org, bearer, policy) = seed(&pool, 1_000_000_000).await;
    let instructions = "Be brief.".len() as i64;
    let first = BASE_INPUT + OUTPUT_CAP;
    let next = BASE_INPUT + instructions + 180 + OUTPUT_CAP;
    // Room for the 180 tokens used, the next hold and less than another
    // session's first; without the growth counted now, room for that too.
    let limit = 180 + next + first - 1;
    limit_tokens(&pool, policy, limit as i32).await;
    let stack = stack(&app_url).await;
    let (mut socket, _) = open(&stack, Some("voice"), Some(&bearer), None)
        .await
        .unwrap();
    until(&mut socket, "session.created").await;

    // The first hold was made two minutes ago: its tokens have left the
    // window, as a recount finds.
    sqlx::query(
        "UPDATE gateway.accounting_reservation SET created_at = created_at - interval '2 minutes'
         WHERE organization_id = $1 AND realtime_response = 1",
    )
    .bind(org.0)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("SELECT gateway.seed_rate_limit_counter($1)")
        .bind(policy)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(window_tokens(&pool, policy).await, 0);

    // It grows, and is counted again now; the response settles at the 180
    // tokens it used, in the window it was counted in, and the next is
    // held.
    send(
        &mut socket,
        json!({"type": "session.update",
               "session": {"type": "realtime", "instructions": "Be brief."}}),
    )
    .await;
    until(&mut socket, "session.updated").await;
    send(&mut socket, json!({"type": "response.create"})).await;
    until(&mut socket, "response.done").await;
    reservations_when(&pool, org, |held| held.len() == 3).await;
    assert_eq!(window_tokens(&pool, policy).await, 180 + next);

    // Another session does not fit what is left.
    let (status, problem) = open(&stack, Some("voice"), Some(&bearer), None)
        .await
        .err()
        .unwrap();
    assert_eq!(status, 429, "{problem}");

    // The counter is exact: a recount finds what it holds, and after the
    // next hold is released too.
    let counted = window_tokens(&pool, policy).await;
    sqlx::query("SELECT gateway.seed_rate_limit_counter($1)")
        .bind(policy)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(window_tokens(&pool, policy).await, counted);
    socket.close(None).await.unwrap();
    reservations_when(&pool, org, |held| {
        held.iter()
            .any(|held| held.0 == Some(2) && held.1 == "released")
    })
    .await;
    assert_eq!(window_tokens(&pool, policy).await, 180);
    sqlx::query("SELECT gateway.seed_rate_limit_counter($1)")
        .bind(policy)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(window_tokens(&pool, policy).await, 180);
}

#[tokio::test]
async fn a_failed_release_leaves_the_sessions_own_released() {
    let Some(app_url) = database_url() else {
        return;
    };
    let pool = PgPoolOptions::new()
        .max_connections(4)
        .connect(&app_url)
        .await
        .unwrap();
    gateway::persistence::migrations::run(&pool).await.unwrap();
    let (org, bearer, policy) = seed(&pool, 1_000_000_000).await;
    let stack = stack(&app_url).await;
    // A fault for this organization only: the first release of a response's
    // hold fails, as a database would that is down; later ones succeed.
    let tag = Uuid::new_v4().simple().to_string();
    let (sequence, function, trigger) = (
        format!("gateway.realtime_fault_{tag}"),
        format!("gateway.realtime_fault_{tag}()"),
        format!("realtime_fault_{tag}"),
    );
    sqlx::query(&format!("CREATE SEQUENCE {sequence}"))
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(&format!(
        "CREATE FUNCTION {function} RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
             IF nextval('{sequence}') = 1 THEN
                 RAISE EXCEPTION 'injected release failure';
             END IF;
             RETURN NEW;
         END;
         $$"
    ))
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(&format!(
        "CREATE TRIGGER {trigger} BEFORE UPDATE OF state ON gateway.accounting_reservation
         FOR EACH ROW WHEN (NEW.organization_id = '{}' AND NEW.realtime_response = 1
                            AND NEW.state = 'released')
         EXECUTE FUNCTION {function}",
        org.0
    ))
    .execute(&pool)
    .await
    .unwrap();

    // The provider will not open the session: the response's hold fails to
    // release, the session's own is released anyway, and the hold is
    // released by the session's cleanup.
    let refused = open(&stack, Some("voice-down"), Some(&bearer), None).await;
    let held = reservations_when(&pool, org, |held| {
        held.len() == 2 && held.iter().all(|held| held.1 == "released")
    })
    .await;
    sqlx::query(&format!(
        "DROP TRIGGER {trigger} ON gateway.accounting_reservation"
    ))
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(&format!("DROP FUNCTION {function}"))
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(&format!("DROP SEQUENCE {sequence}"))
        .execute(&pool)
        .await
        .unwrap();
    assert!(refused.is_err());
    assert_eq!(held[0], own("released"));
    assert_eq!(in_flight(&pool, policy).await, 0);
}
