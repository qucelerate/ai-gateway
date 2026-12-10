//! Images in chat through the inference API (D-036), against fake OpenAI
//! and Anthropic providers: image parts reach each provider in its own
//! shape, in order; a route that does not take images, and a part the
//! gateway cannot read, are refused before anything is held or sent; and
//! the reservation bounds each image by its pixels.
//!
//! Needs `GATEWAY_TEST_DATABASE_URL` and `GATEWAY_TEST_DATA_PLANE_DATABASE_URL`
//! (as `data_plane_integration` does).

use std::sync::{Arc, Mutex};

use axum::{Json, Router, body::Body, extract::State, response::Response, routing::post};
use base64::Engine as _;
use gateway::{
    ApiKeyPepper, AppConfig, CatalogManifest, CatalogStore, GatewayCommand, IdentityStore,
    OrganizationId,
    domain::identity::{ApiKeyScope, MembershipRole},
};
use serde_json::{Value, json};
use sqlx::{PgPool, postgres::PgPoolOptions};
use uuid::Uuid;

const PEPPER: &str = "images-test-pepper-0000000000000000000";

fn database_urls() -> Option<(String, String)> {
    let app = std::env::var("GATEWAY_TEST_DATABASE_URL").ok();
    let data_plane = std::env::var("GATEWAY_TEST_DATA_PLANE_DATABASE_URL").ok();
    match (app, data_plane) {
        (Some(app), Some(data_plane)) => Some((app, data_plane)),
        _ if std::env::var_os("CI").is_some() || std::env::var_os("GITHUB_ACTIONS").is_some() => {
            panic!(
                "GATEWAY_TEST_DATABASE_URL and GATEWAY_TEST_DATA_PLANE_DATABASE_URL must be set in CI"
            )
        }
        _ => None,
    }
}

/// The bodies each fake provider received.
#[derive(Clone, Default)]
struct Seen(Arc<Mutex<Vec<Value>>>);

impl Seen {
    fn bodies(&self) -> Vec<Value> {
        self.0.lock().unwrap().clone()
    }
}

fn json_response(value: Value) -> Response {
    Response::builder()
        .header("content-type", "application/json")
        .body(Body::from(value.to_string()))
        .unwrap()
}

async fn serve(app: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{address}")
}

/// OpenAI's Chat Completions, answering with text; it counts an image as
/// 900 tokens, text as 5.
async fn openai(State(seen): State<Seen>, Json(body): Json<Value>) -> Response {
    seen.0.lock().unwrap().push(body.clone());
    let input = if body.to_string().contains("image_url") {
        900
    } else {
        5
    };
    json_response(json!({
        "id": "c", "object": "chat.completion", "model": body["model"],
        "choices": [{"index": 0, "message": {"role": "assistant", "content": "A red square."},
                     "finish_reason": "stop"}],
        "usage": {"prompt_tokens": input, "completion_tokens": 5},
    }))
}

/// Anthropic's Messages API, answering with text.
async fn anthropic(State(seen): State<Seen>, Json(body): Json<Value>) -> Response {
    seen.0.lock().unwrap().push(body.clone());
    json_response(json!({
        "id": "msg_1", "type": "message", "role": "assistant", "model": body["model"],
        "content": [{"type": "text", "text": "A red square."}],
        "stop_reason": "end_turn", "stop_sequence": null,
        "usage": {"input_tokens": 900, "output_tokens": 5}
    }))
}

/// A PNG whole in its structure (IHDR, IDAT, IEND), which is what the
/// gateway checks; it does not decode pixels.
fn png(width: u32, height: u32) -> Vec<u8> {
    let mut data = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
    data.extend_from_slice(&width.to_be_bytes());
    data.extend_from_slice(&height.to_be_bytes());
    data.extend_from_slice(&[8, 6, 0, 0, 0, 0, 0, 0, 0]);
    data.extend_from_slice(b"\0\0\0\x02IDAT\x78\x9c\0\0\0\0");
    data.extend_from_slice(b"\0\0\0\0IEND\xae\x42\x60\x82");
    data
}

fn base64(data: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(data)
}

/// `vision` routes to a GPT deployment set to take images, `plain` to one
/// not, `mixed` to both; `claude` to a Claude deployment that takes them.
fn manifest() -> CatalogManifest {
    let deployment = |name: &str, model: &str, key: &str, images: bool| {
        let capability = |operation: &str| {
            json!({"operation": operation, "max_input_bytes": 65536, "max_output_tokens": 64,
                   "max_tokens_per_byte": 1, "tokenizer": "configured",
                   "reservation_ttl_seconds": 60, "chat_input_count_mode": "unsupported",
                   "images": images})
        };
        json!({
            "name": name, "model": model, "location": null, "adapter_instance_key": key,
            "capabilities": [capability("chat"), capability("chat_stream")]
        })
    };
    let price = |deployment: &str, operation: &str| {
        json!({
            "deployment": deployment, "operation": operation, "input_minor_per_token": 1,
            "output_minor_per_token": 2, "cached_input_minor_per_token": 0,
            "reasoning_minor_per_token": 0, "other_minor_per_token": 0, "currency": "USD",
            "source": "images-test", "source_version": "v1", "confidence": "known"
        })
    };
    let mut prices = Vec::new();
    for deployment in ["gpt-vision", "gpt-plain", "claude-vision"] {
        for operation in ["chat", "chat_stream"] {
            prices.push(price(deployment, operation));
        }
    }
    let mut routes = Vec::new();
    for operation in ["chat", "chat_stream"] {
        routes.extend([
            json!({"alias": "vision", "operation": operation, "deployment": "gpt-vision"}),
            json!({"alias": "plain", "operation": operation, "deployment": "gpt-plain"}),
            json!({"alias": "mixed", "operation": operation, "deployment": "gpt-vision"}),
            json!({"alias": "mixed", "operation": operation, "deployment": "gpt-plain",
                   "priority": 2}),
            json!({"alias": "claude", "operation": operation, "deployment": "claude-vision"}),
        ]);
    }
    serde_json::from_value(json!({
        "release": {"version": "images-1"},
        "providers": [
            {"adapter_instance_key": "openai-main", "family": "openai"},
            {"adapter_instance_key": "anthropic-main", "family": "anthropic"}
        ],
        "deployments": [
            deployment("gpt-vision", "gpt-vision", "openai-main", true),
            deployment("gpt-plain", "gpt-plain", "openai-main", false),
            deployment("claude-vision", "claude-test", "anthropic-main", true)
        ],
        "prices": prices,
        "routes": routes
    }))
    .unwrap()
}

async fn seed(pool: &PgPool) -> (OrganizationId, String) {
    let identity = IdentityStore::new(
        pool.clone(),
        ApiKeyPepper::from_bytes(PEPPER.as_bytes()).unwrap(),
    );
    let suffix = Uuid::new_v4().simple().to_string();
    let org = identity
        .create_organization(&format!("images-{suffix}"), "Images test")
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
        .create_service_account(org, user, None, "images")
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
    let manifest = manifest();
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
    async fn post(&self, path: &str, body: Value) -> (u16, String) {
        let response = self
            .client
            .post(format!("{}/api/inference/v1/{path}", self.base))
            .bearer_auth(&self.bearer)
            .header("idempotency-key", Uuid::new_v4().to_string())
            .json(&body)
            .send()
            .await
            .unwrap();
        (response.status().as_u16(), response.text().await.unwrap())
    }

    async fn chat(&self, body: Value) -> (u16, Value) {
        let (status, text) = self.post("chat/completions", body).await;
        (status, serde_json::from_str(&text).unwrap_or(Value::Null))
    }
}

async fn reservations(pool: &PgPool, org: OrganizationId) -> Vec<(String, i64)> {
    sqlx::query_as(
        "SELECT r.deployment, t.input_bound
         FROM gateway.accounting_reservation r
         JOIN gateway.inference_trace t ON t.id = r.trace_id
         WHERE r.organization_id = $1 ORDER BY r.created_at",
    )
    .bind(org.0)
    .fetch_all(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn images_reach_each_provider_in_its_shape_and_are_bounded() {
    let Some((app_url, data_plane_url)) = database_urls() else {
        return;
    };
    let pool = PgPoolOptions::new()
        .max_connections(4)
        .connect(&app_url)
        .await
        .unwrap();
    gateway::persistence::migrations::run(&pool).await.unwrap();
    let (org, bearer) = seed(&pool).await;

    let openai_seen = Seen::default();
    let anthropic_seen = Seen::default();
    let openai_base = serve(
        Router::new()
            .route("/v1/chat/completions", post(openai))
            .with_state(openai_seen.clone()),
    )
    .await;
    let anthropic_base = serve(
        Router::new()
            .route("/v1/messages", post(anthropic))
            .with_state(anthropic_seen.clone()),
    )
    .await;
    let vars = [
        ("DATABASE_URL", data_plane_url.clone()),
        ("GATEWAY_PROFILE", "data-plane".to_owned()),
        ("BIND_ADDR", "127.0.0.1:0".to_owned()),
        ("API_KEY_PEPPER", PEPPER.to_owned()),
        ("OPENAI_API_KEY", "sk-images".to_owned()),
        ("OPENAI_BASE_URL", format!("{openai_base}/v1")),
        ("ANTHROPIC_API_KEY", "anthropic-images".to_owned()),
        ("ANTHROPIC_BASE_URL", anthropic_base.clone()),
        (
            "GATEWAY_INSTANCE_ID",
            format!("images-test-{}", Uuid::new_v4().simple()),
        ),
        ("GATEWAY_CONFIG_POLL_SECONDS", "1".to_owned()),
    ];
    let config = AppConfig::from_lookup(GatewayCommand::Run, &|name: &str| {
        vars.iter()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| value.clone())
    })
    .unwrap();
    let state = gateway::application::connect(&config)
        .await
        .unwrap()
        .with_trace_objects(Some(Arc::new(
            gateway::application::trace_objects::MemoryTraceObjects::default(),
        )));
    let stack = Stack {
        base: serve(gateway::transport::data_plane_router(state)).await,
        bearer,
        client: gateway::tls::http_client(),
    };
    let image = png(1024, 768);
    let url = format!("data:image/png;base64,{}", base64(&image));
    let ask = json!([{"role": "user", "content": [
        {"type": "text", "text": "What is this?"},
        {"type": "image_url", "image_url": {"url": url, "detail": "low"}},
        {"type": "text", "text": "Be brief."}
    ]}]);

    // OpenAI gets the parts as they were sent, in order.
    let (status, body) = stack
        .chat(json!({"model": "vision", "messages": ask, "max_tokens": 32}))
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["choices"][0]["message"]["content"], "A red square.");
    let sent = openai_seen.bodies().pop().unwrap();
    assert_eq!(sent["messages"][0]["content"], ask[0]["content"]);
    // The reservation bounds the image by its pixels, not its bytes: at
    // `low` detail, one token per 512 pixels plus 2,560 (above OpenAI's
    // 2,833), and the text.
    let held = reservations(&pool, org).await;
    assert!(held[0].1 >= 1024 * 768 / 512 + 2_560, "{held:?}");
    assert!(held[0].1 < 2 * (1024 * 768 / 512 + 2_560), "{held:?}");

    // Anthropic gets base64 image blocks, between the text blocks.
    let (status, body) = stack
        .chat(json!({"model": "claude", "messages": ask}))
        .await;
    assert_eq!(status, 200, "{body}");
    let sent = anthropic_seen.bodies().pop().unwrap();
    assert_eq!(
        sent["messages"][0]["content"],
        json!([
            {"type": "text", "text": "What is this?"},
            {"type": "image", "source": {"type": "base64", "media_type": "image/png",
                                         "data": base64(&image)}},
            {"type": "text", "text": "Be brief."}
        ])
    );

    // A route that does not take images, or only some of whose deployments
    // do, refuses them; so are parts the gateway cannot read. Nothing is
    // held or sent.
    let before = (
        openai_seen.bodies().len(),
        reservations(&pool, org).await.len(),
    );
    for model in ["plain", "mixed"] {
        let (status, body) = stack.chat(json!({"model": model, "messages": ask})).await;
        assert_eq!(status, 422, "{body}");
        assert_eq!(body["code"], "images_unsupported", "{body}");
    }
    let unreadable = [
        json!([{"role": "user", "content": [
            {"type": "image_url", "image_url": {"url": "https://example.com/a.png"}}]}]),
        json!([{"role": "user", "content": [
            {"type": "image_url", "image_url": {
                "url": format!("data:image/jpeg;base64,{}", base64(&image))}}]}]),
        json!([{"role": "user", "content": [{"type": "input_audio", "input_audio": {}}]}]),
        json!([{"role": "user", "content": "hi"},
               {"role": "assistant", "content": [
                   {"type": "image_url", "image_url": {"url": url}}]}]),
    ];
    for messages in unreadable {
        let (status, body) = stack
            .chat(json!({"model": "vision", "messages": messages}))
            .await;
        assert_eq!(status, 422, "{body}");
        assert_eq!(body["code"], "chat_content_invalid", "{body}");
    }
    assert_eq!(
        before,
        (
            openai_seen.bodies().len(),
            reservations(&pool, org).await.len()
        )
    );

    // Text-only parts are plain text, on any route.
    let (status, body) = stack
        .chat(
            json!({"model": "plain", "messages": [{"role": "user", "content": [
            {"type": "text", "text": "Hello"}, {"type": "text", "text": "there"}]}]}),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        openai_seen.bodies().pop().unwrap()["messages"][0]["content"],
        "Hello\nthere"
    );
}
