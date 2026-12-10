//! Audio through the inference API (D-038), against fake OpenAI and Gemini
//! providers: transcription priced by the second holds and settles the
//! clip's seconds, priced by tokens holds its audio, prompt and transcript
//! bounds and settles audio tokens at their own rate; speech priced by the
//! character holds and settles its characters, priced by tokens holds its
//! audio output bound and settles audio tokens at theirs; Gemini's PCM comes
//! back as WAV; audio in chat reaches OpenAI and Gemini in their shapes and
//! is held at its bound; refusals (bad forms and bodies, an alias that takes
//! no audio, options a deployment cannot serve) come before anything is held
//! or sent; the catalog refuses audio on Anthropic; and traces keep what the
//! audio is, never its data.
//!
//! Needs `GATEWAY_TEST_DATABASE_URL`; runs the API profile, since data
//! planes keep no trace content.

use std::sync::{Arc, Mutex};

use axum::{
    Router,
    body::{Body, Bytes},
    extract::State,
    http::{HeaderMap, Method, Uri},
    response::Response,
};
use base64::Engine as _;
use gateway::{
    ApiKeyPepper, AppConfig, CatalogManifest, CatalogStore, GatewayCommand, IdentityStore,
    OrganizationId,
    domain::{
        credentials::CredentialCipher,
        identity::{ApiKeyScope, MembershipRole},
        trace_content::{TraceDocument, content_aad, open_content},
    },
};
use serde_json::{Value, json};
use sqlx::{PgPool, postgres::PgPoolOptions};
use uuid::Uuid;

const PEPPER: &str = "audio-test-pepper-0000000000000000000";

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

/// `ms` of 16 kHz mono 16-bit silence, as a WAV file.
fn wav(ms: u32) -> Vec<u8> {
    let data = 16_000 * 2 * ms / 1000;
    let mut wav = b"RIFF".to_vec();
    wav.extend_from_slice(&(36 + data).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&16_000u32.to_le_bytes());
    wav.extend_from_slice(&32_000u32.to_le_bytes());
    wav.extend_from_slice(&2u16.to_le_bytes());
    wav.extend_from_slice(&16u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data.to_le_bytes());
    wav.resize(wav.len() + data as usize, 0);
    wav
}

fn base64(data: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(data)
}

/// Every request a fake provider received: its path and body.
#[derive(Clone, Default)]
struct Seen(Arc<Mutex<Vec<(String, Vec<u8>)>>>);

impl Seen {
    fn requests(&self) -> Vec<(String, Vec<u8>)> {
        self.0.lock().unwrap().clone()
    }

    fn last_json(&self) -> (String, Value) {
        let (path, body) = self.requests().pop().unwrap();
        (path, serde_json::from_slice(&body).unwrap())
    }
}

fn respond(content_type: &str, body: impl Into<Body>) -> Response {
    Response::builder()
        .header("content-type", content_type)
        .body(body.into())
        .unwrap()
}

async fn serve(app: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{address}")
}

/// A fake provider answering each request with `answer(path, body)`.
async fn fake(answer: fn(&str, &[u8]) -> Response) -> (String, Seen) {
    #[derive(Clone)]
    struct Fake {
        seen: Seen,
        answer: fn(&str, &[u8]) -> Response,
    }
    async fn handle(State(fake): State<Fake>, uri: Uri, body: Bytes) -> Response {
        fake.seen
            .0
            .lock()
            .unwrap()
            .push((uri.path().to_owned(), body.to_vec()));
        (fake.answer)(uri.path(), &body)
    }
    let seen = Seen::default();
    let base = serve(Router::new().fallback(handle).with_state(Fake {
        seen: seen.clone(),
        answer,
    }))
    .await;
    (base, seen)
}

/// The first value of form field `name` in a multipart body.
fn form_field(body: &[u8], name: &str) -> Option<String> {
    let text = String::from_utf8_lossy(body);
    let marker = format!("name=\"{name}\"\r\n\r\n");
    let start = text.find(&marker)? + marker.len();
    let end = text[start..].find("\r\n")?;
    Some(text[start..start + end].to_owned())
}

/// OpenAI: Whisper reports no usage (so the measure settles it), GPT-4o
/// transcribe its tokens; `tts-1` returns the audio alone, other speech
/// models stream events with usage; chat counts the audio it hears.
fn openai(path: &str, body: &[u8]) -> Response {
    match path {
        "/v1/audio/transcriptions" => match form_field(body, "model").as_deref() {
            Some("whisper-1") => respond(
                "application/json",
                json!({"text": "hello world"}).to_string(),
            ),
            _ => respond(
                "application/json",
                json!({"text": "hello world", "usage": {
                    "type": "tokens", "input_tokens": 120, "output_tokens": 9,
                    "total_tokens": 129,
                    "input_token_details": {"text_tokens": 20, "audio_tokens": 100}}})
                .to_string(),
            ),
        },
        "/v1/audio/speech" => {
            let body: Value = serde_json::from_slice(body).unwrap();
            if body.get("stream_format").is_none() {
                return respond("audio/mpeg", &b"ID3fake-mp3"[..]);
            }
            let events = format!(
                "data: {}\n\ndata: {}\n\n",
                json!({"type": "speech.audio.delta", "audio": base64(b"ID3streamed")}),
                json!({"type": "speech.audio.done", "usage": {
                    "input_tokens": 5, "output_tokens": 40, "total_tokens": 45}}),
            );
            respond("text/event-stream", events)
        }
        _ => {
            let body: Value = serde_json::from_slice(body).unwrap();
            let audio = body.to_string().contains("input_audio");
            respond(
                "application/json",
                json!({
                    "id": "c", "object": "chat.completion", "model": body["model"],
                    "choices": [{"index": 0, "message": {"role": "assistant", "content": "You said hello."},
                                 "finish_reason": "stop"}],
                    "usage": {"prompt_tokens": if audio { 50 } else { 20 }, "completion_tokens": 5,
                              "prompt_tokens_details": {"audio_tokens": if audio { 30 } else { 0 }}},
                })
                .to_string(),
            )
        }
    }
}

/// Gemini: speech (`responseModalities` AUDIO) returns a second of 24 kHz
/// PCM; chat counts the audio it hears by modality.
fn gemini(_path: &str, body: &[u8]) -> Response {
    let body: Value = serde_json::from_slice(body).unwrap();
    if body["generationConfig"]["responseModalities"] == json!(["AUDIO"]) {
        return respond(
            "application/json",
            json!({
                "candidates": [{"content": {"role": "model", "parts": [{"inlineData": {
                    "mimeType": "audio/L16;codec=pcm;rate=24000",
                    "data": base64(&[0u8; 48_000])}}]}, "finishReason": "STOP"}],
                "usageMetadata": {"promptTokenCount": 7, "candidatesTokenCount": 25,
                    "candidatesTokensDetails": [{"modality": "AUDIO", "tokenCount": 25}]},
            })
            .to_string(),
        );
    }
    respond(
        "application/json",
        json!({
            "candidates": [{"content": {"role": "model", "parts": [{"text": "You said hello."}]},
                            "finishReason": "STOP", "index": 0}],
            "usageMetadata": {"promptTokenCount": 40, "candidatesTokenCount": 3,
                "totalTokenCount": 43,
                "promptTokensDetails": [{"modality": "TEXT", "tokenCount": 10},
                                        {"modality": "AUDIO", "tokenCount": 30}]},
            "modelVersion": "gemini-2.5-flash",
        })
        .to_string(),
    )
}

/// Every object a fake S3 trace store was sent, by path.
#[derive(Clone, Default)]
struct Store(Arc<Mutex<Vec<(String, Vec<u8>)>>>);

impl Store {
    fn object(&self, name: &str) -> Vec<u8> {
        self.0
            .lock()
            .unwrap()
            .iter()
            .find(|(path, _)| path.ends_with(name))
            .map(|(_, body)| body.clone())
            .unwrap()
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

fn capability(operation: &str, audio_input: bool) -> Value {
    json!({"operation": operation, "max_input_bytes": 65536, "max_output_tokens": 4096,
           "max_tokens_per_byte": 1, "tokenizer": "configured", "reservation_ttl_seconds": 60,
           "chat_input_count_mode": "unsupported", "audio_input": audio_input})
}

fn price(deployment: &str, operation: &str, prices: Value) -> Value {
    let mut price = json!({
        "deployment": deployment, "operation": operation,
        "input_minor_per_token": 0, "output_minor_per_token": 0,
        "cached_input_minor_per_token": 0, "reasoning_minor_per_token": 0,
        "other_minor_per_token": 0, "currency": "USD", "source": "audio-test",
        "source_version": "v1", "confidence": "known"
    });
    for (key, value) in prices.as_object().unwrap() {
        price[key] = value.clone();
    }
    price
}

fn deployment(name: &str, model: &str, key: &str, capabilities: Value) -> Value {
    json!({"name": name, "model": model, "location": null, "adapter_instance_key": key,
           "capabilities": capabilities})
}

fn manifest() -> Value {
    json!({
        "release": {"version": "audio-1"},
        "providers": [
            {"adapter_instance_key": "openai-main", "family": "openai"},
            {"adapter_instance_key": "gemini-main", "family": "gemini"}
        ],
        "deployments": [
            deployment("whisper", "whisper-1", "openai-main", json!([capability("transcription", false)])),
            deployment("transcribe", "gpt-4o-transcribe", "openai-main", json!([capability("transcription", false)])),
            deployment("tts", "tts-1", "openai-main", json!([capability("speech", false)])),
            deployment("mini-tts", "gpt-4o-mini-tts", "openai-main", json!([capability("speech", false)])),
            deployment("gemini-tts", "gemini-2.5-flash-preview-tts", "gemini-main", json!([capability("speech", false)])),
            deployment("gpt-audio", "gpt-4o-audio-preview", "openai-main", json!([capability("chat", true)])),
            deployment("gpt-text", "gpt-4o-mini", "openai-main", json!([capability("chat", false)])),
            deployment("gemini-chat", "gemini-2.5-flash", "gemini-main", json!([capability("chat", true)]))
        ],
        "prices": [
            price("whisper", "transcription", json!({"minor_per_second": 100})),
            price("transcribe", "transcription", json!({
                "input_minor_per_token": 3, "output_minor_per_token": 10,
                "audio_input_minor_per_token": 6})),
            price("tts", "speech", json!({"minor_per_character": 2})),
            price("mini-tts", "speech", json!({
                "input_minor_per_token": 2, "output_minor_per_token": 5,
                "audio_output_minor_per_token": 50})),
            price("gemini-tts", "speech", json!({
                "input_minor_per_token": 1, "output_minor_per_token": 2,
                "audio_output_minor_per_token": 20})),
            price("gpt-audio", "chat", json!({
                "input_minor_per_token": 1, "output_minor_per_token": 2,
                "audio_input_minor_per_token": 40})),
            price("gpt-text", "chat", json!({"input_minor_per_token": 1, "output_minor_per_token": 2})),
            price("gemini-chat", "chat", json!({
                "input_minor_per_token": 1, "output_minor_per_token": 2})),
        ],
        "routes": [
            {"alias": "whisper", "operation": "transcription", "deployment": "whisper"},
            {"alias": "transcribe", "operation": "transcription", "deployment": "transcribe"},
            {"alias": "tts", "operation": "speech", "deployment": "tts"},
            {"alias": "mini-tts", "operation": "speech", "deployment": "mini-tts"},
            {"alias": "gemini-tts", "operation": "speech", "deployment": "gemini-tts"},
            {"alias": "gpt-audio", "operation": "chat", "deployment": "gpt-audio"},
            {"alias": "gpt-text", "operation": "chat", "deployment": "gpt-text"},
            {"alias": "gemini-chat", "operation": "chat", "deployment": "gemini-chat"}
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
        .create_organization(&format!("audio-{suffix}"), "Audio test")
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
        .create_service_account(org, user, None, "audio")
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
                 'USD', 1000000000000)",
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
    (org, bearer)
}

struct Stack {
    base: String,
    bearer: String,
    client: reqwest::Client,
}

impl Stack {
    async fn transcribe(&self, form: reqwest::multipart::Form) -> (u16, HeaderMap, Bytes) {
        let response = self
            .client
            .post(format!(
                "{}/api/inference/v1/audio/transcriptions",
                self.base
            ))
            .bearer_auth(&self.bearer)
            .header("idempotency-key", Uuid::new_v4().to_string())
            .multipart(form)
            .send()
            .await
            .unwrap();
        let status = response.status().as_u16();
        let headers = response.headers().clone();
        (status, headers, response.bytes().await.unwrap())
    }

    async fn post(&self, path: &str, body: Value) -> (u16, HeaderMap, Bytes) {
        let response = self
            .client
            .post(format!("{}/api/inference/v1/{path}", self.base))
            .bearer_auth(&self.bearer)
            .header("idempotency-key", Uuid::new_v4().to_string())
            .json(&body)
            .send()
            .await
            .unwrap();
        let status = response.status().as_u16();
        let headers = response.headers().clone();
        (status, headers, response.bytes().await.unwrap())
    }
}

fn json_of(body: &Bytes) -> Value {
    serde_json::from_slice(body).unwrap_or(Value::Null)
}

fn clip_form(model: &str, clip: Vec<u8>) -> reqwest::multipart::Form {
    reqwest::multipart::Form::new()
        .text("model", model.to_owned())
        .part(
            "file",
            reqwest::multipart::Part::bytes(clip).file_name("clip.wav"),
        )
}

/// A reservation's deployment, amount, output cap, state, its trace's
/// input bound, and its usage row's amount, audio input and output tokens,
/// seconds and characters.
type Held = (
    String,
    i64,
    Option<i64>,
    String,
    i64,
    Option<i64>,
    Option<i64>,
    Option<i64>,
    Option<i64>,
    Option<i64>,
);

async fn reservations(pool: &PgPool, org: OrganizationId) -> Vec<Held> {
    sqlx::query_as(
        "SELECT r.deployment, r.reserved_minor, r.output_token_cap, r.state, t.input_bound,
                u.amount_minor, u.audio_input_tokens, u.audio_output_tokens, u.audio_seconds,
                u.characters
         FROM gateway.accounting_reservation r
         JOIN gateway.inference_trace t ON t.id = r.trace_id
         LEFT JOIN gateway.accounting_usage u ON u.reservation_id = r.id
         WHERE r.organization_id = $1 ORDER BY r.created_at",
    )
    .bind(org.0)
    .fetch_all(pool)
    .await
    .unwrap()
}

/// The trace documents recorded for `org`, decrypted, once `count` are.
async fn traces(
    pool: &PgPool,
    org: OrganizationId,
    store: &Store,
    count: usize,
) -> Vec<TraceDocument> {
    type Row = (
        Uuid,
        String,
        Option<String>,
        Option<String>,
        Option<Vec<u8>>,
    );
    for _ in 0..100 {
        let rows: Vec<Row> = sqlx::query_as(
            "SELECT trace_id, state, object_name, key_id, sealed_key
             FROM gateway.inference_trace_content WHERE organization_id = $1
             ORDER BY started_at",
        )
        .bind(org.0)
        .fetch_all(pool)
        .await
        .unwrap();
        if rows.iter().filter(|row| row.1 == "stored").count() >= count {
            return rows
                .into_iter()
                .filter(|row| row.1 == "stored")
                .map(|(trace_id, _, object, key_id, sealed_key)| {
                    let sealed = store.object(object.as_deref().unwrap());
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
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("trace content was not recorded");
}

#[tokio::test]
async fn audio_is_transcribed_spoken_and_heard_held_settled_and_traced() {
    let Some(app_url) = database_url() else {
        return;
    };
    let pool = PgPoolOptions::new()
        .max_connections(4)
        .connect(&app_url)
        .await
        .unwrap();
    gateway::persistence::migrations::run(&pool).await.unwrap();
    let (org, bearer) = seed(&pool).await;

    let (openai_base, openai_seen) = fake(openai).await;
    let (gemini_base, gemini_seen) = fake(gemini).await;
    let (store_base, store) = store().await;
    let vars = [
        ("DATABASE_URL", app_url.clone()),
        ("GATEWAY_PROFILE", "api".to_owned()),
        ("BIND_ADDR", "127.0.0.1:0".to_owned()),
        ("API_KEY_PEPPER", PEPPER.to_owned()),
        ("GATEWAY_CREDENTIAL_ENCRYPTION_KEY", "A".repeat(43)),
        ("OPENAI_API_KEY", "sk-audio".to_owned()),
        ("OPENAI_BASE_URL", format!("{openai_base}/v1")),
        ("GEMINI_API_KEY", "gemini-audio".to_owned()),
        ("GEMINI_BASE_URL", format!("{gemini_base}/v1beta")),
        (
            "GATEWAY_INSTANCE_ID",
            format!("audio-test-{}", Uuid::new_v4().simple()),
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
    let stack = Stack {
        base: serve(gateway::transport::router(state)).await,
        bearer,
        client: gateway::tls::http_client(),
    };
    // A 2.5 second clip: 3 seconds held, 192 audio tokens at 64 a second.
    let clip = wav(2500);

    // Whisper, priced by the second, reports nothing: the clip's measured
    // seconds are held and settled.
    let (status, _, body) = stack.transcribe(clip_form("whisper", clip.clone())).await;
    let body = json_of(&body);
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["text"], "hello world");
    assert_eq!(body["usage"]["audio_seconds"], 3);
    let (path, sent) = openai_seen.requests().pop().unwrap();
    assert_eq!(path, "/v1/audio/transcriptions");
    assert_eq!(form_field(&sent, "model").as_deref(), Some("whisper-1"));
    assert_eq!(
        form_field(&sent, "response_format").as_deref(),
        Some("json")
    );
    assert!(String::from_utf8_lossy(&sent).contains("filename=\"audio.wav\""));
    let held = reservations(&pool, org).await;
    assert_eq!(
        held[0],
        (
            "whisper".to_owned(),
            300,
            None,
            "settled".to_owned(),
            1 + 192,
            Some(300),
            None,
            None,
            Some(3),
            None,
        )
    );

    // GPT-4o transcribe, priced by tokens: the clip's audio tokens and the
    // prompt's (one byte of framing) at the dearest input rate, and the
    // transcript's bound (3 s at 32 a second, plus 256) in full at the
    // output rate and reasoning (the output rate) on top. Settled with its
    // audio tokens at their own rate; `text` returns the transcript alone.
    let (status, headers, body) = stack
        .transcribe(clip_form("transcribe", clip.clone()).text("response_format", "text"))
        .await;
    assert_eq!(status, 200);
    assert_eq!(&body[..], b"hello world");
    assert!(
        headers["content-type"]
            .to_str()
            .unwrap()
            .starts_with("text/plain")
    );
    let held = reservations(&pool, org).await;
    assert_eq!(
        held[1],
        (
            "transcribe".to_owned(),
            193 * 6 + 352 * (10 + 10),
            Some(352),
            "settled".to_owned(),
            193,
            Some(20 * 3 + 100 * 6 + 9 * 10),
            Some(100),
            None,
            // The seconds heard are kept, though the route charges none.
            Some(3),
            None,
        )
    );

    // tts-1, priced by the character: the input's 13 characters held and
    // settled; the audio returned as it came, its usage in headers.
    let speech = json!({"model": "tts", "input": "Hello, world.", "voice": "alloy"});
    let (status, headers, body) = stack.post("audio/speech", speech).await;
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&body));
    assert_eq!(&body[..], b"ID3fake-mp3");
    assert_eq!(headers["content-type"], "audio/mpeg");
    assert_eq!(headers["x-gateway-usage-characters"], "13");
    assert_eq!(headers["x-gateway-usage-completeness"], "complete");
    assert!(headers.get("x-gateway-usage-output-tokens").is_none());
    let (path, sent) = openai_seen.last_json();
    assert_eq!(path, "/v1/audio/speech");
    assert_eq!(
        sent,
        json!({"model": "tts-1", "input": "Hello, world.", "voice": "alloy",
               "response_format": "mp3"})
    );
    let held = reservations(&pool, org).await;
    assert_eq!(
        (&held[2].0, held[2].1, &held[2].3, held[2].5, held[2].9),
        (
            &"tts".to_owned(),
            26,
            &"settled".to_owned(),
            Some(26),
            Some(13)
        )
    );

    // gpt-4o-mini-tts, priced by tokens: asked to stream for its usage, its
    // audio joined; the input (13 bytes and two of framing) held at the
    // input rate, the audio bound (13 characters at 16, plus 256) at the
    // audio output rate with reasoning at the output rate, and settled with
    // its output tokens as audio.
    let speech = json!({"model": "mini-tts", "input": "Hello, world.", "voice": "nova",
                        "response_format": "wav", "speed": 1.25});
    let (status, headers, body) = stack.post("audio/speech", speech).await;
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&body));
    assert_eq!(&body[..], b"ID3streamed");
    assert_eq!(headers["content-type"], "audio/wav");
    assert_eq!(headers["x-gateway-usage-output-tokens"], "40");
    assert_eq!(headers["x-gateway-usage-audio-output-tokens"], "40");
    let (_, sent) = openai_seen.last_json();
    assert_eq!(sent["stream_format"], "sse");
    assert_eq!(sent["speed"], 1.25);
    let held = reservations(&pool, org).await;
    assert_eq!(
        held[3],
        (
            "mini-tts".to_owned(),
            15 * 2 + 464 * (50 + 5),
            Some(464),
            "settled".to_owned(),
            15,
            Some(5 * 2 + 40 * 50),
            None,
            Some(40),
            None,
            Some(13),
        )
    );

    // Gemini speech: PCM wrapped as WAV, a second of it.
    let speech = json!({"model": "gemini-tts", "input": "Hello, world.", "voice": "Kore",
                        "response_format": "wav"});
    let (status, headers, body) = stack.post("audio/speech", speech).await;
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&body));
    assert_eq!(&body[..4], b"RIFF");
    assert_eq!(body.len(), 44 + 48_000);
    assert_eq!(headers["content-type"], "audio/wav");
    let (path, sent) = gemini_seen.last_json();
    assert_eq!(
        path,
        "/v1beta/models/gemini-2.5-flash-preview-tts:generateContent"
    );
    assert_eq!(
        sent["generationConfig"]["speechConfig"]["voiceConfig"]["prebuiltVoiceConfig"]["voiceName"],
        "Kore"
    );
    let held = reservations(&pool, org).await;
    assert_eq!(
        (held[4].1, held[4].5, held[4].7),
        (15 + 464 * (20 + 2), Some(7 + 25 * 20), Some(25))
    );

    // Audio in chat: OpenAI is sent the part as it came, and the clip is
    // held at 64 tokens a second at the dearest input rate, on top of what
    // the text alone holds; settled with its audio tokens at their rate.
    let ask = |model: &str, audio: bool| {
        let mut content = vec![json!({"type": "text", "text": "What is said?"})];
        if audio {
            content.push(json!({"type": "input_audio",
                                "input_audio": {"data": base64(&clip), "format": "wav"}}));
        }
        json!({"model": model, "messages": [{"role": "user", "content": content}]})
    };
    let (status, _, body) = stack
        .post("chat/completions", ask("gpt-audio", false))
        .await;
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&body));
    let (status, _, body) = stack.post("chat/completions", ask("gpt-audio", true)).await;
    let body = json_of(&body);
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["usage"]["audio_input_tokens"], 30);
    let (_, sent) = openai_seen.last_json();
    assert_eq!(
        sent["messages"][0]["content"][1],
        json!({"type": "input_audio", "input_audio": {"data": base64(&clip), "format": "wav"}})
    );
    let held = reservations(&pool, org).await;
    let (text, audio) = (&held[5], &held[6]);
    assert_eq!(audio.4 - text.4, 192);
    assert_eq!(audio.1 - text.1, 192 * 40);
    assert_eq!(audio.5, Some(20 + 30 * 40 + 5 * 2));
    assert_eq!(audio.6, Some(30));

    // Gemini hears it as `inlineData`, its audio tokens from the modality
    // breakdown; with no audio price they fall back to the input price.
    let (status, _, body) = stack
        .post("chat/completions", ask("gemini-chat", true))
        .await;
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&body));
    let (_, sent) = gemini_seen.last_json();
    assert_eq!(
        sent["contents"][0]["parts"][1],
        json!({"inlineData": {"mimeType": "audio/wav", "data": base64(&clip)}})
    );
    let held = reservations(&pool, org).await;
    assert_eq!((held[7].5, held[7].6), (Some(40 + 3 * 2), Some(30)));

    // Refusals: nothing more is held or sent.
    let before = (
        reservations(&pool, org).await.len(),
        openai_seen.requests().len() + gemini_seen.requests().len(),
    );
    let forms = [
        (
            reqwest::multipart::Form::new().text("model", "whisper"),
            "file is required",
        ),
        (clip_form("whisper", b"not audio at all".to_vec()), ""),
        (clip_form("whisper", vec![0; 25_000_001]), ""),
        (clip_form("whisper", clip[..clip.len() - 10].to_vec()), ""),
        (
            clip_form("whisper", clip.clone()).text("response_format", "srt"),
            "response_format must be json, text or verbose_json",
        ),
        (
            clip_form("whisper", clip.clone()).text("temperature", "2"),
            "temperature must be a number from 0 to 1",
        ),
        (
            clip_form("whisper", clip.clone()).text("stream", "true"),
            "",
        ),
        (
            clip_form("whisper", clip.clone()).text("model", "again"),
            "each form field is given at most once",
        ),
    ];
    for (form, detail) in forms {
        let (status, _, body) = stack.transcribe(form).await;
        let problem = json_of(&body);
        assert_eq!(status, 422, "{problem}");
        assert_eq!(problem["code"], "audio_request_invalid", "{problem}");
        if !detail.is_empty() {
            assert_eq!(problem["detail"], detail);
        }
    }
    for (body, code) in [
        (
            json!({"model": "tts", "input": "", "voice": "alloy"}),
            "audio_request_invalid",
        ),
        (
            json!({"model": "tts", "input": "x".repeat(4097), "voice": "alloy"}),
            "audio_request_invalid",
        ),
        (
            json!({"model": "tts", "input": "hi", "voice": "alloy", "speed": 5}),
            "audio_request_invalid",
        ),
        (
            json!({"model": "tts", "input": "hi", "voice": "alloy", "response_format": "ogg"}),
            "audio_request_invalid",
        ),
        (
            json!({"model": "gemini-tts", "input": "hi", "voice": "Kore"}),
            "audio_options_unsupported",
        ),
        (
            json!({"model": "gemini-tts", "input": "hi", "voice": "Kore",
                   "response_format": "pcm", "speed": 1.5}),
            "audio_options_unsupported",
        ),
        (
            json!({"model": "gemini-tts", "input": "hi", "voice": "Kore",
                   "response_format": "wav", "instructions": "softly"}),
            "audio_options_unsupported",
        ),
    ] {
        let (status, _, response) = stack.post("audio/speech", body.clone()).await;
        let problem = json_of(&response);
        assert_eq!(status, 422, "{body} {problem}");
        assert_eq!(problem["code"], code, "{body} {problem}");
    }
    let chats = [
        (ask("gpt-text", true), "audio_input_unsupported"),
        (
            json!({"model": "gpt-audio", "messages": [{"role": "user", "content": [
                {"type": "input_audio", "input_audio": {"data": base64(&clip), "format": "mp3"}}]}]}),
            "chat_content_invalid",
        ),
        (
            json!({"model": "gpt-audio", "messages": [{"role": "user", "content": [
                {"type": "input_audio", "input_audio": {"data": "%%%", "format": "wav"}}]}]}),
            "chat_content_invalid",
        ),
        (
            json!({"model": "gpt-audio", "messages": [{"role": "user", "content": [
                {"type": "input_audio", "input_audio": {"data": base64(&clip), "format": "ogg"}}]}]}),
            "chat_content_invalid",
        ),
        (
            json!({"model": "gpt-audio", "messages": [
                {"role": "user", "content": "hi"},
                {"role": "assistant", "content": [{"type": "input_audio",
                    "input_audio": {"data": base64(&clip), "format": "wav"}}]}]}),
            "chat_content_invalid",
        ),
    ];
    for (body, code) in chats {
        let (status, _, response) = stack.post("chat/completions", body).await;
        let problem = json_of(&response);
        assert_eq!(status, 422, "{problem}");
        assert_eq!(problem["code"], code, "{problem}");
    }
    let (status, _, body) = stack.transcribe(clip_form("tts", clip.clone())).await;
    assert_eq!(
        (status, json_of(&body)["code"].as_str()),
        (404, Some("model_unavailable"))
    );
    assert_eq!(
        (
            reservations(&pool, org).await.len(),
            openai_seen.requests().len() + gemini_seen.requests().len(),
        ),
        before
    );

    // Traces keep what the audio is, the transcript and the text spoken,
    // never the audio.
    let documents = traces(&pool, org, &store, 8).await;
    for document in &documents {
        let text = serde_json::to_string(document).unwrap();
        assert!(!text.contains(&base64(&clip)), "{text}");
        assert!(!text.contains(&base64(b"ID3streamed")), "{text}");
    }
    let whisper = documents
        .iter()
        .find(|document| document.request.get("audio").is_some())
        .unwrap();
    assert_eq!(whisper.request["audio"]["format"], "wav");
    assert_eq!(whisper.request["audio"]["bytes"], clip.len());
    assert_eq!(whisper.request["audio"]["duration_ms"], 2500);
    assert_eq!(whisper.request["audio"]["duration_source"], "container");
    assert_eq!(
        whisper.request["audio"]["sha256"].as_str().unwrap().len(),
        64
    );
    assert_eq!(whisper.response["text"], "hello world");
    let spoken = documents
        .iter()
        .find(|document| document.request["voice"] == "Kore")
        .unwrap();
    assert_eq!(spoken.request["input"], "Hello, world.");
    assert_eq!(spoken.response["format"], "wav");
    assert_eq!(spoken.response["bytes"], 44 + 48_000);
    assert_eq!(spoken.response["duration_ms"], 1000);
    let heard = documents
        .iter()
        .find(|document| document.request.to_string().contains("\"audio\":[{"))
        .unwrap();
    let message = &heard.request["messages"][0];
    assert_eq!(message["audio"][0]["format"], "wav");
    assert_eq!(message["audio"][0]["duration_ms"], 2500);

    // An M4A clip's duration is only bounded by its size: held at that
    // bound, but with Whisper reporting nothing, not charged at it; the
    // charge is left unknown for reconciliation.
    let m4a = {
        let boxed = |kind: &[u8; 4], body: &[u8]| {
            let mut data = u32::try_from(body.len() + 8)
                .unwrap()
                .to_be_bytes()
                .to_vec();
            data.extend_from_slice(kind);
            data.extend_from_slice(body);
            data
        };
        let mut data = boxed(b"ftyp", b"M4A \0\0\0\0isom");
        data.extend(boxed(b"moov", &[0; 8]));
        data.extend(boxed(b"mdat", &[0; 4000]));
        data
    };
    let (status, _, body) = stack.transcribe(clip_form("whisper", m4a.clone())).await;
    assert_eq!(status, 200, "{}", json_of(&body));
    let held = reservations(&pool, org).await;
    let bounded = held.iter().find(|held| held.3 != "settled").unwrap();
    assert_eq!(bounded.3, "unknown", "{bounded:?}");
    assert_eq!(bounded.5, None, "{bounded:?}");

    // Priced by tokens, the same clip settles at the tokens reported: its
    // unmeasured seconds are not priced, so they leave nothing unknown.
    let settled = |held: &[Held]| {
        held.iter()
            .filter(|held| held.0 == "transcribe" && held.3 == "settled")
            .count()
    };
    let before = settled(&reservations(&pool, org).await);
    let (status, _, body) = stack.transcribe(clip_form("transcribe", m4a)).await;
    assert_eq!(status, 200, "{}", json_of(&body));
    let after = reservations(&pool, org).await;
    assert_eq!(settled(&after), before + 1, "{after:?}");
}

#[tokio::test]
async fn the_catalog_refuses_audio_where_no_adapter_hears_it() {
    let Some(app_url) = database_url() else {
        return;
    };
    let pool = PgPoolOptions::new()
        .max_connections(2)
        .connect(&app_url)
        .await
        .unwrap();
    gateway::persistence::migrations::run(&pool).await.unwrap();
    let (org, _) = seed(&pool).await;
    let anthropic = |operation: &str, audio_input: bool| {
        let mut value = manifest();
        value["release"]["version"] = format!("audio-anthropic-{operation}").into();
        value["providers"]
            .as_array_mut()
            .unwrap()
            .push(json!({"adapter_instance_key": "anthropic-main", "family": "anthropic"}));
        value["deployments"]
            .as_array_mut()
            .unwrap()
            .push(deployment(
                "claude",
                "claude-test",
                "anthropic-main",
                json!([capability(operation, audio_input)]),
            ));
        value["prices"].as_array_mut().unwrap().push(price(
            "claude",
            operation,
            match operation {
                "transcription" => json!({"minor_per_second": 1}),
                "speech" => json!({"minor_per_character": 1}),
                _ => json!({"input_minor_per_token": 1}),
            },
        ));
        serde_json::from_value::<CatalogManifest>(value).unwrap()
    };
    // Audio in Anthropic chat, and transcription or speech on Anthropic.
    for refused in [
        anthropic("chat", true),
        anthropic("transcription", false),
        anthropic("speech", false),
    ] {
        assert!(refused.validate().is_err());
    }
    // The database refuses it however it is written.
    let mut value = manifest();
    value["release"]["version"] = "audio-anthropic-plain".into();
    value["providers"]
        .as_array_mut()
        .unwrap()
        .push(json!({"adapter_instance_key": "anthropic-main", "family": "anthropic"}));
    value["deployments"]
        .as_array_mut()
        .unwrap()
        .push(deployment(
            "claude",
            "claude-test",
            "anthropic-main",
            json!([capability("chat", false)]),
        ));
    let manifest: CatalogManifest = serde_json::from_value(value).unwrap();
    CatalogStore::new(pool.clone())
        .apply(org, &manifest, manifest.digest().unwrap())
        .await
        .unwrap();
    let mut tx = pool.begin().await.unwrap();
    let release: Uuid = sqlx::query_scalar(
        "INSERT INTO gateway.catalog_release (id, organization_id, version, digest)
         VALUES (gen_random_uuid(), $1, 'audio-guard', sha256(gen_random_uuid()::TEXT::BYTEA))
         RETURNING id",
    )
    .bind(org.0)
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    let source: Uuid = sqlx::query_scalar(
        "SELECT release_id FROM gateway.catalog_deployment WHERE organization_id = $1 AND name = 'claude'",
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
         WHERE p.organization_id = $1 AND p.release_id = $2 AND p.family = 'anthropic'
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
         WHERE d.organization_id = $1 AND d.release_id = $2 AND d.name = 'claude'
         RETURNING id",
    )
    .bind(org.0)
    .bind(source)
    .bind(release)
    .bind(account)
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    for (operation, audio_input) in [("chat", true), ("transcription", false)] {
        sqlx::query("SAVEPOINT attempt")
            .execute(&mut *tx)
            .await
            .unwrap();
        let refused = sqlx::query(
            "INSERT INTO gateway.catalog_capability
             SELECT (jsonb_populate_record(c, jsonb_build_object(
                        'id', gen_random_uuid(), 'release_id', $3::UUID,
                        'deployment_id', $4::UUID, 'operation', $5::TEXT,
                        'audio_input', $6::BOOLEAN))).*
             FROM gateway.catalog_capability c
             JOIN gateway.catalog_deployment d
               ON d.organization_id = c.organization_id AND d.release_id = c.release_id
              AND d.id = c.deployment_id
             WHERE c.organization_id = $1 AND d.release_id = $2 AND d.name = 'claude'
               AND c.operation = 'chat'",
        )
        .bind(org.0)
        .bind(source)
        .bind(release)
        .bind(deployment_id)
        .bind(operation)
        .bind(audio_input)
        .execute(&mut *tx)
        .await;
        assert!(refused.is_err(), "{operation}");
        sqlx::query("ROLLBACK TO SAVEPOINT attempt")
            .execute(&mut *tx)
            .await
            .unwrap();
    }
    tx.rollback().await.ok();
}
