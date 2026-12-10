//! Gemini Live (`BidiGenerateContent`) through the gateway (Phase 18 M2),
//! against a fake OpenAI Realtime WebSocket server: a client speaking
//! Gemini Live, as `@google/genai`'s `ai.live.connect` does, opens with a
//! browser client secret in `?key=` (or a key in a header, from a server),
//! sends its `setup` and is answered `setupComplete` once the session
//! confirms it; text, audio (resampled from 16 kHz) and a function call's
//! response reach the provider as OpenAI's events, and the provider's
//! audio, transcripts, function calls and usage come back as Gemini Live's
//! messages, each response settled at the usage it reports. A gateway key
//! in the URL, a secret from another origin (or, minted without one, from
//! a page), a secret for another alias and Google's ephemeral tokens are
//! refused.
//!
//! Needs `GATEWAY_TEST_DATABASE_URL`; runs the API profile.

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{
    Router,
    extract::{
        State, WebSocketUpgrade,
        ws::{Message as ServerMessage, WebSocket},
    },
    response::{IntoResponse, Response},
};
use base64::Engine as _;
use futures::{SinkExt, StreamExt};
use gateway::{
    ApiKeyPepper, AppConfig, CatalogManifest, CatalogStore, GatewayCommand, IdentityStore,
    OrganizationId,
    domain::identity::{ApiKeyScope, MembershipRole},
};
use serde_json::{Value, json};
use sqlx::{PgPool, postgres::PgPoolOptions};
use tokio_tungstenite::tungstenite::{Message, client::IntoClientRequest};
use uuid::Uuid;

const PEPPER: &str = "gemini-live-test-pepper-000000000000000";
const OUTPUT_CAP: i64 = 1000;
/// What the fake's usage costs: 20 text in at 2, 50 uncached audio in at
/// 10, 30 cached at 1; 20 text out at 4, 60 audio out at 20.
const RESPONSE_COST: i64 = 40 + 500 + 30 + 80 + 1200;
const LIVE_PATH: &str = "/api/inference/gemini/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent";
const PAGE: &str = "https://app.example.com";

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

/// Every event the fake provider received.
#[derive(Clone, Default)]
struct Upstream(Arc<Mutex<Vec<Value>>>);

impl Upstream {
    fn events(&self) -> Vec<Value> {
        self.0.lock().unwrap().clone()
    }
}

fn usage() -> Value {
    json!({"total_tokens": 180, "input_tokens": 100, "output_tokens": 80,
           "input_token_details": {"text_tokens": 40, "audio_tokens": 60, "cached_tokens": 30,
               "cached_tokens_details": {"text_tokens": 20, "audio_tokens": 10}},
           "output_token_details": {"text_tokens": 20, "audio_tokens": 60}})
}

/// A spoken answer, with the user's transcript, as OpenAI's GA API sends
/// one.
fn answer(id: &str) -> Vec<Value> {
    vec![
        json!({"type": "response.created", "response": {"id": id, "status": "in_progress"}}),
        json!({"type": "conversation.item.input_audio_transcription.completed",
               "item_id": "item_1", "content_index": 0, "transcript": "what time is it"}),
        json!({"type": "response.output_audio.delta", "response_id": id,
               "delta": "QVVESU9CWVRFUw=="}),
        json!({"type": "response.output_audio_transcript.delta", "response_id": id,
               "delta": "it is noon"}),
        json!({"type": "response.done", "response": {
            "id": id, "status": "completed",
            "output": [{"type": "message", "role": "assistant", "content": [
                {"type": "output_audio", "transcript": "it is noon"}]}],
            "usage": usage()}}),
    ]
}

/// A response calling `weather`.
fn call(id: &str) -> Vec<Value> {
    let item = json!({"type": "function_call", "call_id": "call_w1", "name": "weather",
                      "arguments": "{\"city\":\"Paris\"}"});
    vec![
        json!({"type": "response.created", "response": {"id": id, "status": "in_progress"}}),
        json!({"type": "response.output_item.done", "response_id": id, "item": item}),
        json!({"type": "response.done", "response": {
            "id": id, "status": "completed", "output": [item], "usage": usage()}}),
    ]
}

/// The fake OpenAI realtime session: confirms every update, and answers
/// each response.create by what the conversation's last item asks: a call
/// for weather, else a spoken answer.
async fn fake_session(mut socket: WebSocket, upstream: Upstream) {
    let send = |value: Value| ServerMessage::Text(value.to_string().into());
    if socket
        .send(send(
            json!({"type": "session.created", "session": {"type": "realtime"}}),
        ))
        .await
        .is_err()
    {
        return;
    }
    let mut responses = 0;
    let mut wants_call = false;
    while let Some(Ok(message)) = socket.next().await {
        let ServerMessage::Text(text) = message else {
            continue;
        };
        let event: Value = serde_json::from_str(text.as_str()).unwrap();
        upstream.0.lock().unwrap().push(event.clone());
        let events = match event["type"].as_str().unwrap_or("") {
            "session.update" => vec![json!({"type": "session.updated",
                                           "session": event["session"]})],
            "conversation.item.create" => {
                wants_call = event["item"]["content"][0]["text"]
                    .as_str()
                    .is_some_and(|text| text.contains("weather"));
                Vec::new()
            }
            "response.create" => {
                responses += 1;
                let id = format!("resp_{responses}");
                if wants_call { call(&id) } else { answer(&id) }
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
    async fn handle(State(upstream): State<Upstream>, upgrade: WebSocketUpgrade) -> Response {
        upgrade
            .on_upgrade(move |socket| fake_session(socket, upstream))
            .into_response()
    }
    let upstream = Upstream::default();
    let base = serve(Router::new().fallback(handle).with_state(upstream.clone())).await;
    (base, upstream)
}

fn realtime_deployment(name: &str) -> Value {
    json!({"name": name, "model": "gpt-realtime", "location": null,
           "adapter_instance_key": "openai-main",
           "capabilities": [{"operation": "realtime", "max_input_bytes": 65536,
               "max_output_tokens": OUTPUT_CAP, "max_tokens_per_byte": 1,
               "tokenizer": "configured", "reservation_ttl_seconds": 60,
               "chat_input_count_mode": "unsupported", "tools": true,
               "realtime": {"max_session_seconds": 1800, "max_input_tokens": 4096}}]})
}

fn price(deployment: &str) -> Value {
    json!({
        "deployment": deployment, "operation": "realtime",
        "input_minor_per_token": 2, "output_minor_per_token": 4,
        "cached_input_minor_per_token": 1, "reasoning_minor_per_token": 0,
        "other_minor_per_token": 0, "currency": "USD", "source": "gemini-live-test",
        "source_version": "v1", "confidence": "known",
        "audio_input_minor_per_token": 10, "audio_output_minor_per_token": 20
    })
}

fn manifest() -> Value {
    json!({
        "release": {"version": "gemini-live-1"},
        "providers": [{"adapter_instance_key": "openai-main", "family": "openai"}],
        "deployments": [realtime_deployment("voice"), realtime_deployment("voice-two")],
        "prices": [price("voice"), price("voice-two")],
        "routes": [
            {"alias": "voice", "operation": "realtime", "deployment": "voice"},
            {"alias": "voice-two", "operation": "realtime", "deployment": "voice-two"}
        ]
    })
}

async fn seed(pool: &PgPool) -> (OrganizationId, String) {
    let identity = IdentityStore::new(
        pool.clone(),
        ApiKeyPepper::from_bytes(PEPPER.as_bytes()).unwrap(),
    );
    let suffix = Uuid::new_v4().simple().to_string();
    let org = identity
        .create_organization(&format!("gemini-live-{suffix}"), "Gemini Live test")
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
        .create_service_account(org, user, None, "gemini-live")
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
                 'USD', 1000000000)",
    )
    .bind(Uuid::new_v4())
    .bind(org.0)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO gateway.rate_limit_policy
             (id, organization_id, scope_kind, requests_per_minute, max_concurrent)
         VALUES ($1, $2, 'organization', 100000, 50)",
    )
    .bind(Uuid::new_v4())
    .bind(org.0)
    .execute(pool)
    .await
    .unwrap();
    let manifest: CatalogManifest = serde_json::from_value(manifest()).unwrap();
    CatalogStore::new(pool.clone())
        .apply(org, &manifest, manifest.digest().unwrap())
        .await
        .unwrap();
    (org, bearer)
}

struct Stack {
    base: String,
    client: reqwest::Client,
    key: String,
    upstream: Upstream,
}

impl Stack {
    /// Mints a browser client secret with `body`.
    async fn mint(&self, body: Value) -> String {
        let response = self
            .client
            .post(format!("{}/api/inference/v1/client_secrets", self.base))
            .bearer_auth(&self.key)
            .json(&body)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status().as_u16(), 200, "{body}");
        let minted: Value = response.json().await.unwrap();
        minted["value"].as_str().unwrap().to_owned()
    }
}

async fn stack(app_url: &str, key: String) -> Stack {
    let (openai_base, upstream) = fake_upstream().await;
    let vars = [
        ("DATABASE_URL", app_url.to_owned()),
        ("GATEWAY_PROFILE", "api".to_owned()),
        ("BIND_ADDR", "127.0.0.1:0".to_owned()),
        ("API_KEY_PEPPER", PEPPER.to_owned()),
        ("GATEWAY_CREDENTIAL_ENCRYPTION_KEY", "A".repeat(43)),
        ("OPENAI_API_KEY", "sk-live".to_owned()),
        ("OPENAI_BASE_URL", format!("{openai_base}/v1")),
        (
            "GATEWAY_INSTANCE_ID",
            format!("gemini-live-test-{}", Uuid::new_v4().simple()),
        ),
        ("GATEWAY_CONFIG_POLL_SECONDS", "1".to_owned()),
    ];
    let config = AppConfig::from_lookup(GatewayCommand::Run, &|name: &str| {
        vars.iter()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| value.clone())
    })
    .unwrap();
    let state = gateway::application::connect(&config).await.unwrap();
    Stack {
        base: serve(gateway::transport::router(state)).await,
        client: gateway::tls::http_client(),
        key,
        upstream,
    }
}

type Client =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// Opens the Live socket as the SDK does, the key in `?key=` (or, with
/// `header_key`, in `x-goog-api-key`), from `origin` if any: the socket,
/// or the refusal's status and Google error.
async fn open(
    stack: &Stack,
    path: &str,
    query_key: Option<&str>,
    header_key: Option<&str>,
    origin: Option<&str>,
) -> Result<Client, (u16, Value)> {
    let url = format!(
        "{}{path}{}",
        stack.base.replacen("http", "ws", 1),
        query_key.map_or_else(String::new, |key| format!("?key={key}"))
    );
    let mut request = url.into_client_request().unwrap();
    if let Some(key) = header_key {
        request
            .headers_mut()
            .insert("x-goog-api-key", key.parse().unwrap());
    }
    if let Some(origin) = origin {
        request
            .headers_mut()
            .insert("origin", origin.parse().unwrap());
    }
    match tokio_tungstenite::connect_async(request).await {
        Ok((socket, _)) => Ok(socket),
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

async fn send(socket: &mut Client, message: Value) {
    socket
        .send(Message::text(message.to_string()))
        .await
        .unwrap();
}

/// The next message the gateway sends, or its close code and reason.
async fn next(socket: &mut Client) -> Result<Value, (u16, String)> {
    loop {
        let message = tokio::time::timeout(Duration::from_secs(10), socket.next())
            .await
            .expect("the gateway sent nothing for 10 s");
        match message {
            Some(Ok(Message::Text(text))) => {
                return Ok(serde_json::from_str(text.as_str()).unwrap());
            }
            Some(Ok(Message::Close(frame))) => {
                return Err(frame.map_or((1005, String::new()), |frame| {
                    (u16::from(frame.code), frame.reason.to_string())
                }));
            }
            Some(Ok(_)) => continue,
            Some(Err(_)) | None => return Err((1006, String::new())),
        }
    }
}

/// Messages until one with `field`, all returned.
async fn until(socket: &mut Client, field: &str) -> Vec<Value> {
    let mut seen = Vec::new();
    loop {
        let message = next(socket)
            .await
            .unwrap_or_else(|close| panic!("closed ({close:?}) before {field}: {seen:?}"));
        let done = message.get(field).is_some()
            || message
                .get("serverContent")
                .is_some_and(|content| content.get(field).is_some());
        seen.push(message);
        if done {
            return seen;
        }
    }
}

/// `org`'s settled responses' amounts, by response, once `count` settled.
async fn settled(pool: &PgPool, org: OrganizationId, count: usize) -> Vec<(i32, i64)> {
    for _ in 0..100 {
        let rows: Vec<(i32, i64)> = sqlx::query_as(
            "SELECT r.realtime_response, u.amount_minor
             FROM gateway.accounting_reservation r
             JOIN gateway.accounting_usage u ON u.reservation_id = r.id
             WHERE r.organization_id = $1 AND r.realtime_response > 0
             ORDER BY r.realtime_response",
        )
        .bind(org.0)
        .fetch_all(pool)
        .await
        .unwrap();
        if rows.len() >= count {
            return rows;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("{count} responses never settled");
}

#[tokio::test]
async fn gemini_live_sessions_are_translated_settled_and_guarded() {
    let Some(app_url) = database_url() else {
        return;
    };
    let pool = PgPoolOptions::new()
        .max_connections(4)
        .connect(&app_url)
        .await
        .unwrap();
    gateway::persistence::migrations::run(&pool).await.unwrap();
    let (org, key) = seed(&pool).await;
    let stack = stack(&app_url, key.clone()).await;

    // A server's secret (no origin), a page's, and one for another alias.
    let server_grant = stack
        .mint(json!({"model": "voice", "user": "caller"}))
        .await;
    let page_secret = stack.mint(json!({"model": "voice", "origin": PAGE})).await;
    let other_secret = stack.mint(json!({"model": "voice-two"})).await;

    for use_secret in [false, true] {
        let mut request = stack
            .client
            .get(format!("{}{LIVE_PATH}", stack.base))
            .header("Gateway-End-User-Version", "1")
            .header("Gateway-Admission-Deadline", "1");
        request = if use_secret {
            request.query(&[("key", &server_grant)])
        } else {
            request.header("x-goog-api-key", &key)
        };
        let response = request.send().await.unwrap();
        assert_eq!(response.status().as_u16(), 422);
        let body: Value = response.json().await.unwrap();
        assert_eq!(
            body["error"]["details"][0]["reason"],
            "admission_constraints_unsupported"
        );
    }

    sqlx::query("INSERT INTO gateway.end_user_setting (service_account_id, organization_id, id, currency, admission_constraints_required) SELECT id, organization_id, gen_random_uuid(), 'USD', TRUE FROM gateway.service_account WHERE organization_id = $1")
        .bind(org.0).execute(&pool).await.unwrap();
    for use_secret in [false, true] {
        let mut socket = open(
            &stack,
            LIVE_PATH,
            use_secret.then_some(server_grant.as_str()),
            (!use_secret).then_some(key.as_str()),
            None,
        )
        .await
        .unwrap();
        send(&mut socket, json!({"setup": {"model": "models/voice"}})).await;
        let (code, reason) = next(&mut socket).await.err().unwrap();
        assert_eq!(code, 1008);
        assert!(
            reason.starts_with("admission_constraints_required"),
            "{reason}"
        );
    }
    sqlx::query("DELETE FROM gateway.end_user_setting WHERE organization_id = $1")
        .bind(org.0)
        .execute(&pool)
        .await
        .unwrap();
    assert!(stack.upstream.events().is_empty());

    // The Live path is its own route, not the prefix's wildcard: a plain
    // GET is told it takes an upgrade, in Google's error shape.
    let plain = stack
        .client
        .get(format!("{}{LIVE_PATH}?key={server_grant}", stack.base))
        .send()
        .await
        .unwrap();
    assert_eq!(plain.status().as_u16(), 400);
    let body: Value = plain.json().await.unwrap();
    assert_eq!(
        body["error"]["details"][0]["reason"], "realtime_request_invalid",
        "{body}"
    );

    // Refused before the upgrade, in Google's error shape: the gateway's
    // key in the URL, a page's secret from another origin or from no page,
    // a server's secret from a page, Google's ephemeral tokens, and no
    // credential.
    let refusals = [
        (Some(key.as_str()), None, 403, "browser_credential_refused"),
        (
            Some(page_secret.as_str()),
            Some("https://evil.example"),
            403,
            "browser_credential_refused",
        ),
        (
            Some(page_secret.as_str()),
            None,
            403,
            "browser_credential_refused",
        ),
        (
            Some(server_grant.as_str()),
            Some(PAGE),
            403,
            "browser_credential_refused",
        ),
        (Some("gwbs_unknown"), None, 401, "invalid_api_key"),
        (None, None, 401, "authentication_required"),
    ];
    for (query_key, origin, status, reason) in refusals {
        let (got, body) = open(&stack, LIVE_PATH, query_key, None, origin)
            .await
            .err()
            .unwrap_or_else(|| panic!("{query_key:?} from {origin:?} was let in"));
        assert_eq!(got, status, "{body}");
        assert_eq!(body["error"]["details"][0]["reason"], reason, "{body}");
    }
    let constrained = LIVE_PATH.replace("BidiGenerateContent", "BidiGenerateContentConstrained");
    let (status, body) = open(&stack, &constrained, None, None, None)
        .await
        .err()
        .unwrap();
    assert_eq!(status, 403);
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("ephemeral tokens"),
        "{body}"
    );
    // A gateway key from a page is refused, header or not.
    let (status, _) = open(&stack, LIVE_PATH, None, Some(&key), Some(PAGE))
        .await
        .err()
        .unwrap();
    assert_eq!(status, 403);

    // A secret for another alias: the setup names the model, so the
    // socket opens and closes on it, holding nothing.
    let mut socket = open(&stack, LIVE_PATH, Some(&other_secret), None, None)
        .await
        .unwrap();
    send(&mut socket, json!({"setup": {"model": "models/voice"}})).await;
    let (code, reason) = next(&mut socket).await.err().unwrap();
    assert_eq!(code, 1008);
    assert!(reason.starts_with("browser_credential_refused"), "{reason}");
    // A setup field with no equivalent is refused by name.
    let mut socket = open(&stack, LIVE_PATH, Some(&server_grant), None, None)
        .await
        .unwrap();
    send(
        &mut socket,
        json!({"setup": {"model": "models/voice", "sessionResumption": {}}}),
    )
    .await;
    let (code, reason) = next(&mut socket).await.err().unwrap();
    assert_eq!(code, 1007);
    assert!(reason.contains("setup.sessionResumption"), "{reason}");
    assert!(stack.upstream.events().is_empty());
    let held: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM gateway.accounting_reservation WHERE organization_id = $1",
    )
    .bind(org.0)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(held, 0);

    // The page's secret from its own page opens a session.
    let mut socket = open(&stack, LIVE_PATH, Some(&page_secret), None, Some(PAGE))
        .await
        .unwrap();
    send(&mut socket, json!({"setup": {"model": "models/voice"}})).await;
    assert_eq!(
        next(&mut socket).await.unwrap(),
        json!({"setupComplete": {}})
    );
    socket.close(None).await.unwrap();

    // A server's session, with the secret in the URL as the SDK sends it.
    let before = stack.upstream.events().len();
    let mut socket = open(&stack, LIVE_PATH, Some(&server_grant), None, None)
        .await
        .unwrap();
    send(
        &mut socket,
        json!({"setup": {
            "model": "models/voice",
            "generationConfig": {"responseModalities": ["AUDIO"],
                "speechConfig": {"voiceConfig": {"prebuiltVoiceConfig": {"voiceName": "marin"}}}},
            "systemInstruction": {"parts": [{"text": "Be brief."}]},
            "tools": [{"functionDeclarations": [{"name": "weather",
                "parameters": {"type": "OBJECT", "properties": {"city": {"type": "STRING"}}}}]}],
            "inputAudioTranscription": {},
            "outputAudioTranscription": {},
        }}),
    )
    .await;
    assert_eq!(
        next(&mut socket).await.unwrap(),
        json!({"setupComplete": {}})
    );
    // The session capped the output first; the setup came next.
    let events = stack.upstream.events()[before..].to_vec();
    assert_eq!(
        events[0]["session"],
        json!({"type": "realtime", "max_output_tokens": OUTPUT_CAP})
    );
    let session = &events[1]["session"];
    assert_eq!(session["instructions"], "Be brief.");
    assert_eq!(session["max_output_tokens"], OUTPUT_CAP);
    assert_eq!(session["audio"]["output"]["voice"], "marin");
    assert_eq!(
        session["audio"]["input"]["transcription"]["model"],
        "whisper-1"
    );
    assert_eq!(
        session["tools"],
        json!([{"type": "function", "name": "weather",
                "parameters": {"type": "object", "properties": {"city": {"type": "string"}}}}])
    );

    // 16 kHz audio reaches the provider at 24 kHz.
    let pcm = vec![0_u8; 3_200];
    send(
        &mut socket,
        json!({"realtimeInput": {"audio": {"mimeType": "audio/pcm;rate=16000",
            "data": base64::engine::general_purpose::STANDARD.encode(&pcm)}}}),
    )
    .await;
    // A text turn: answered with audio and transcripts, its usage reported.
    send(
        &mut socket,
        json!({"clientContent": {"turns": [{"role": "user",
            "parts": [{"text": "What time is it?"}]}], "turnComplete": true}}),
    )
    .await;
    let messages = until(&mut socket, "turnComplete").await;
    let audio = messages
        .iter()
        .find_map(|message| message.pointer("/serverContent/modelTurn/parts/0/inlineData"))
        .unwrap();
    assert_eq!(
        audio,
        &json!({"mimeType": "audio/pcm;rate=24000", "data": "QVVESU9CWVRFUw=="})
    );
    assert!(
        messages.contains(&json!({"serverContent": {"inputTranscription":
        {"text": "what time is it"}}}))
    );
    assert!(
        messages.contains(&json!({"serverContent": {"outputTranscription":
        {"text": "it is noon"}}}))
    );
    assert!(messages.contains(&json!({"serverContent": {"generationComplete": true}})));
    let done = messages.last().unwrap();
    assert_eq!(done["usageMetadata"]["promptTokenCount"], 100);
    assert_eq!(done["usageMetadata"]["responseTokenCount"], 80);
    let events = stack.upstream.events();
    let append = events
        .iter()
        .rev()
        .find(|event| event["type"] == "input_audio_buffer.append")
        .unwrap();
    let appended = base64::engine::general_purpose::STANDARD
        .decode(append["audio"].as_str().unwrap())
        .unwrap();
    assert!(
        (4_700..=4_800).contains(&appended.len()),
        "{}",
        appended.len()
    );
    assert_eq!(settled(&pool, org, 1).await, vec![(1, RESPONSE_COST)]);

    // A function call round trip, by id.
    send(
        &mut socket,
        json!({"realtimeInput": {"text": "What is the weather in Paris?"}}),
    )
    .await;
    let messages = until(&mut socket, "toolCall").await;
    let call = messages.last().unwrap();
    assert_eq!(
        call["toolCall"],
        json!({"functionCalls": [{"id": "call_w1", "name": "weather",
                                   "args": {"city": "Paris"}}]})
    );
    assert_eq!(call["usageMetadata"]["totalTokenCount"], 180);
    send(
        &mut socket,
        json!({"toolResponse": {"functionResponses": [
            {"id": "call_w1", "name": "weather", "response": {"temperature": 21}}]}}),
    )
    .await;
    until(&mut socket, "turnComplete").await;
    let events = stack.upstream.events();
    let output = events
        .iter()
        .find(|event| event["item"]["type"] == "function_call_output")
        .unwrap();
    assert_eq!(output["item"]["call_id"], "call_w1");
    assert_eq!(output["item"]["output"], "{\"temperature\":21}");
    assert_eq!(
        settled(&pool, org, 3).await,
        vec![(1, RESPONSE_COST), (2, RESPONSE_COST), (3, RESPONSE_COST)]
    );
    // Settled for the secret's end user.
    let end_users: i64 = sqlx::query_scalar(
        "SELECT count(DISTINCT end_user_id) FROM gateway.accounting_reservation
         WHERE organization_id = $1 AND realtime_response > 0 AND end_user_id IS NOT NULL",
    )
    .bind(org.0)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(end_users, 1);
    socket.close(None).await.unwrap();

    // A server's key in a header, as on the Gemini API's other endpoints.
    let mut socket = open(&stack, LIVE_PATH, None, Some(&key), None)
        .await
        .unwrap();
    send(&mut socket, json!({"setup": {"model": "models/voice-two"}})).await;
    assert_eq!(
        next(&mut socket).await.unwrap(),
        json!({"setupComplete": {}})
    );
    // A client message with no equivalent closes the session, naming it.
    send(
        &mut socket,
        json!({"realtimeInput": {"video": {"mimeType": "image/jpeg", "data": "AAAA"}}}),
    )
    .await;
    let (code, reason) = next(&mut socket).await.err().unwrap();
    assert_eq!(code, 1007);
    assert!(reason.contains("realtimeInput.video"), "{reason}");

    // Every session ended: nothing stays claimed.
    for _ in 0..100 {
        let claimed: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM gateway.accounting_reservation
             WHERE organization_id = $1 AND state = 'claimed'",
        )
        .bind(org.0)
        .fetch_one(&pool)
        .await
        .unwrap();
        if claimed == 0 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("a session's reservations stayed claimed");
}
