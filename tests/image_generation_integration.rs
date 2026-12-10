//! Image generation through the inference API (D-037), against fake
//! OpenAI, Gemini and Bedrock providers: each provider is sent its own
//! request shape; a deployment priced by tokens holds `n` times its output
//! bound in full and settles on the reported tokens, one priced per image
//! holds and settles its images; a size or quality the route does not take,
//! and a body out of bounds, are refused before anything is held or sent; a
//! family whose adapter cannot generate images is refused by the catalog;
//! and traces keep what the images are, never their data.
//!
//! Needs `GATEWAY_TEST_DATABASE_URL`; runs the API profile, since data
//! planes keep no trace content.

use std::sync::{Arc, Mutex};

use axum::{
    Router,
    body::{Body, Bytes},
    extract::State,
    http::{Method, Uri},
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

const PEPPER: &str = "image-generation-test-pepper-000000000";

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

/// A PNG whole in its structure (IHDR, IDAT, IEND), which is what the
/// gateway reads; it does not decode pixels.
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

/// Every request a fake provider received: its path and body.
#[derive(Clone, Default)]
struct Seen(Arc<Mutex<Vec<(String, Value)>>>);

impl Seen {
    fn requests(&self) -> Vec<(String, Value)> {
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

/// A fake provider answering every request with `answer(body)`.
async fn fake(answer: fn(&Value) -> Value) -> (String, Seen) {
    #[derive(Clone)]
    struct Fake {
        seen: Seen,
        answer: fn(&Value) -> Value,
    }
    async fn handle(State(fake): State<Fake>, uri: Uri, body: Bytes) -> Response {
        let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
        fake.seen
            .0
            .lock()
            .unwrap()
            .push((uri.path().to_owned(), body.clone()));
        json_response((fake.answer)(&body))
    }
    let seen = Seen::default();
    let base = serve(Router::new().fallback(handle).with_state(Fake {
        seen: seen.clone(),
        answer,
    }))
    .await;
    (base, seen)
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

/// An S3 bucket that keeps what is put and answers 404 otherwise.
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

/// OpenAI's `images/generations` for `gpt-image-1`: `n` images, base64,
/// with token usage.
fn openai_images(body: &Value) -> Value {
    let n = body["n"].as_u64().unwrap_or(1);
    json!({
        "created": 1_764_547_200,
        "data": (0..n).map(|_| json!({"b64_json": base64(&png(1024, 1024))})).collect::<Vec<_>>(),
        "usage": {"input_tokens": 12, "output_tokens": 4160 * n, "total_tokens": 12 + 4160 * n},
    })
}

/// Imagen's `:predict`: `sampleCount` predictions, no usage.
fn imagen(body: &Value) -> Value {
    let n = body["parameters"]["sampleCount"].as_u64().unwrap_or(1);
    json!({"predictions": (0..n).map(|_| json!({
        "bytesBase64Encoded": base64(&png(1024, 1024)), "mimeType": "image/png"
    })).collect::<Vec<_>>()})
}

/// Nova Canvas's `InvokeModel`: `numberOfImages` images, no usage.
fn canvas(body: &Value) -> Value {
    let n = body["imageGenerationConfig"]["numberOfImages"]
        .as_u64()
        .unwrap_or(1);
    json!({"images": (0..n).map(|_| base64(&png(1280, 720))).collect::<Vec<_>>()})
}

/// `gpt-image` priced by tokens; `imagen` and `canvas` per image.
fn manifest() -> Value {
    let capability = |options: Value| {
        json!({"operation": "image_generation", "max_input_bytes": 65536,
               "max_output_tokens": 64, "max_tokens_per_byte": 1, "tokenizer": "configured",
               "reservation_ttl_seconds": 60, "chat_input_count_mode": "unsupported",
               "image_options": options})
    };
    let price = |deployment: &str, input: i64, output: i64, images: Option<Value>| {
        let mut price = json!({
            "deployment": deployment, "operation": "image_generation",
            "input_minor_per_token": input, "output_minor_per_token": output,
            "cached_input_minor_per_token": 0, "reasoning_minor_per_token": 0,
            "other_minor_per_token": 0, "currency": "USD", "source": "image-test",
            "source_version": "v1", "confidence": "known"
        });
        if let Some(images) = images {
            price["image_prices"] = images;
        }
        price
    };
    json!({
        "release": {"version": "image-generation-1"},
        "providers": [
            {"adapter_instance_key": "openai-main", "family": "openai"},
            {"adapter_instance_key": "gemini-main", "family": "gemini"},
            {"adapter_instance_key": "bedrock-main", "family": "bedrock"}
        ],
        "deployments": [
            {"name": "gpt-image", "model": "gpt-image-1", "location": null,
             "adapter_instance_key": "openai-main",
             "capabilities": [capability(json!([
                 {"size": "1024x1024", "quality": "medium", "output_tokens": 1056},
                 {"size": "1024x1024", "quality": "high", "output_tokens": 4160}
             ]))]},
            {"name": "imagen", "model": "imagen-4.0-generate-001", "location": null,
             "adapter_instance_key": "gemini-main",
             "capabilities": [capability(json!([{"size": "1:1", "quality": "standard"}]))]},
            {"name": "canvas", "model": "amazon.nova-canvas-v1:0", "location": null,
             "adapter_instance_key": "bedrock-main",
             "capabilities": [capability(json!([
                 {"size": "1280x720", "quality": "standard"},
                 {"size": "1280x720", "quality": "premium"}
             ]))]}
        ],
        "prices": [
            price("gpt-image", 5, 40, None),
            price("imagen", 0, 0, Some(json!([
                {"size": "1:1", "quality": "standard", "minor_per_image": 40_000}
            ]))),
            price("canvas", 0, 0, Some(json!([
                {"size": "1280x720", "quality": "standard", "minor_per_image": 40_000},
                {"size": "1280x720", "quality": "premium", "minor_per_image": 80_000}
            ])))
        ],
        "routes": [
            {"alias": "gpt-image", "operation": "image_generation", "deployment": "gpt-image"},
            {"alias": "imagen", "operation": "image_generation", "deployment": "imagen"},
            {"alias": "canvas", "operation": "image_generation", "deployment": "canvas"}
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
        .create_organization(&format!("image-generation-{suffix}"), "Image test")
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
    async fn generate(&self, body: Value) -> (u16, Value) {
        let response = self
            .client
            .post(format!("{}/api/inference/v1/images/generations", self.base))
            .bearer_auth(&self.bearer)
            .header("idempotency-key", Uuid::new_v4().to_string())
            .json(&body)
            .send()
            .await
            .unwrap();
        let status = response.status().as_u16();
        (status, response.json().await.unwrap_or(Value::Null))
    }
}

/// A reservation's deployment, amount, output cap, images and their price,
/// size and quality, state, and its usage row's amount and images.
type Held = (
    String,
    i64,
    Option<i64>,
    i32,
    i64,
    Option<String>,
    Option<String>,
    String,
    Option<i64>,
    Option<i64>,
);

async fn reservations(pool: &PgPool, org: OrganizationId) -> Vec<Held> {
    sqlx::query_as(
        "SELECT r.deployment, r.reserved_minor, r.output_token_cap, r.images,
                r.image_price_minor, r.image_size, r.image_quality, r.state,
                u.amount_minor, u.images
         FROM gateway.accounting_reservation r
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
async fn images_are_generated_held_settled_and_traced_by_their_pricing() {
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

    let (openai_base, openai_seen) = fake(openai_images).await;
    let (gemini_base, gemini_seen) = fake(imagen).await;
    let (bedrock_base, bedrock_seen) = fake(canvas).await;
    let (store_base, store) = store().await;
    let vars = [
        ("DATABASE_URL", app_url.clone()),
        ("GATEWAY_PROFILE", "api".to_owned()),
        ("BIND_ADDR", "127.0.0.1:0".to_owned()),
        ("API_KEY_PEPPER", PEPPER.to_owned()),
        ("GATEWAY_CREDENTIAL_ENCRYPTION_KEY", "A".repeat(43)),
        ("OPENAI_API_KEY", "sk-images".to_owned()),
        ("OPENAI_BASE_URL", format!("{openai_base}/v1")),
        ("GEMINI_API_KEY", "gemini-images".to_owned()),
        ("GEMINI_BASE_URL", format!("{gemini_base}/v1beta")),
        ("BEDROCK_AWS_REGION", "us-east-1".to_owned()),
        ("BEDROCK_AWS_ACCESS_KEY_ID", "AKIDEXAMPLE".to_owned()),
        ("BEDROCK_AWS_SECRET_ACCESS_KEY", "bedrock-secret".to_owned()),
        ("BEDROCK_BASE_URL", bedrock_base.clone()),
        (
            "GATEWAY_INSTANCE_ID",
            format!("image-generation-test-{}", Uuid::new_v4().simple()),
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
    // The prompt's input bound: its 12 bytes and one of framing, at one
    // token per byte.
    let prompt = "a lighthouse";
    let input_bound = 13;

    // Priced by tokens: two images at `high` hold twice its output bound,
    // in full, and settle on the tokens reported. As for every output cap,
    // the hold also covers reasoning up to the cap at the output rate.
    let (status, body) = stack
        .generate(json!({"model": "gpt-image", "prompt": prompt, "n": 2, "quality": "high"}))
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["model"], "gpt-image");
    assert_eq!(body["created"], 1_764_547_200);
    assert_eq!(body["data"].as_array().unwrap().len(), 2);
    assert_eq!(body["data"][0]["b64_json"], base64(&png(1024, 1024)));
    assert!(body["data"][0].get("url").is_none());
    assert_eq!(body["usage"]["images"], 2);
    assert_eq!(body["usage"]["output_tokens"], 8320);
    let (path, sent) = openai_seen.requests().pop().unwrap();
    assert_eq!(path, "/v1/images/generations");
    assert_eq!(
        sent,
        json!({"model": "gpt-image-1", "prompt": prompt, "n": 2, "size": "1024x1024",
               "quality": "high", "output_format": "png"})
    );
    let held = reservations(&pool, org).await;
    assert_eq!(
        held[0],
        (
            "gpt-image".to_owned(),
            input_bound * 5 + 2 * 4160 * (40 + 40),
            Some(2 * 4160),
            2,
            0,
            Some("1024x1024".to_owned()),
            Some("high".to_owned()),
            "settled".to_owned(),
            Some(12 * 5 + 8320 * 40),
            Some(2),
        )
    );

    // Priced per image (Imagen, by `:predict`): the route's default size
    // and quality, two images held and charged at its price.
    let (status, body) = stack
        .generate(json!({"model": "imagen", "prompt": prompt, "n": 2}))
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["data"].as_array().unwrap().len(), 2);
    assert_eq!(body["usage"]["images"], 2);
    assert_eq!(body["usage"]["input_tokens"], Value::Null);
    let (path, sent) = gemini_seen.requests().pop().unwrap();
    assert_eq!(path, "/v1beta/models/imagen-4.0-generate-001:predict");
    assert_eq!(sent["instances"][0]["prompt"], prompt);
    assert_eq!(sent["parameters"]["sampleCount"], 2);
    assert_eq!(sent["parameters"]["aspectRatio"], "1:1");
    // Nothing prices Imagen's output tokens, so it holds no output cap.
    let held = reservations(&pool, org).await;
    assert_eq!(
        held[1],
        (
            "imagen".to_owned(),
            2 * 40_000,
            None,
            2,
            40_000,
            Some("1:1".to_owned()),
            Some("standard".to_owned()),
            "settled".to_owned(),
            Some(2 * 40_000),
            Some(2),
        )
    );

    // Priced per image (Nova Canvas, by `InvokeModel`): the quality asked
    // for picks its price.
    let (status, body) = stack
        .generate(json!({"model": "canvas", "prompt": prompt, "quality": "premium"}))
        .await;
    assert_eq!(status, 200, "{body}");
    let (path, sent) = bedrock_seen.requests().pop().unwrap();
    assert_eq!(path, "/model/amazon.nova-canvas-v1%3A0/invoke");
    assert_eq!(
        sent,
        json!({"taskType": "TEXT_IMAGE", "textToImageParams": {"text": prompt},
               "imageGenerationConfig": {"numberOfImages": 1, "width": 1280, "height": 720,
                                         "quality": "premium"}})
    );
    let held = reservations(&pool, org).await;
    assert_eq!(
        (&held[2].1, &held[2].4, &held[2].7, &held[2].8),
        (&80_000, &80_000, &"settled".to_owned(), &Some(80_000))
    );

    // A size or quality the route does not take, a format the model cannot
    // write, and bodies out of bounds are refused; nothing is held or sent.
    let before = (
        reservations(&pool, org).await.len(),
        openai_seen.requests().len() + gemini_seen.requests().len() + bedrock_seen.requests().len(),
    );
    for (body, code) in [
        (
            json!({"model": "canvas", "prompt": prompt, "quality": "ultra"}),
            "image_options_unsupported",
        ),
        (
            json!({"model": "canvas", "prompt": prompt, "size": "2048x2048"}),
            "image_options_unsupported",
        ),
        (
            json!({"model": "gpt-image", "prompt": prompt, "size": "1536x1024", "quality": "medium"}),
            "image_options_unsupported",
        ),
        (
            json!({"model": "canvas", "prompt": prompt, "output_format": "jpeg"}),
            "image_options_unsupported",
        ),
        (
            json!({"model": "canvas", "prompt": prompt, "n": 5}),
            "image_request_invalid",
        ),
        (
            json!({"model": "canvas", "prompt": "", "n": 1}),
            "image_request_invalid",
        ),
        (
            json!({"model": "canvas", "prompt": "x".repeat(32_001)}),
            "image_request_invalid",
        ),
        (
            json!({"model": "canvas", "prompt": prompt, "output_format": "gif"}),
            "image_request_invalid",
        ),
    ] {
        let (status, problem) = stack.generate(body.clone()).await;
        assert_eq!(status, 422, "{body} {problem}");
        assert_eq!(problem["code"], code, "{body} {problem}");
    }
    let (status, problem) = stack
        .generate(json!({"model": "canvas", "prompt": prompt, "style": "vivid"}))
        .await;
    assert_eq!(status / 100, 4, "{problem}");
    // An alias that does not generate images is unknown to the endpoint.
    let (status, problem) = stack
        .generate(json!({"model": "no-such-alias", "prompt": prompt}))
        .await;
    assert_eq!(
        (status, problem["code"].as_str()),
        (404, Some("model_unavailable"))
    );
    // The refused format reached no provider and held nothing: it was
    // refused before a reservation was made.
    let after = reservations(&pool, org).await;
    assert_eq!(
        (
            after.len(),
            openai_seen.requests().len()
                + gemini_seen.requests().len()
                + bedrock_seen.requests().len()
        ),
        before
    );

    // Traces keep the prompt and what each image is, never its data.
    let documents = traces(&pool, org, &store, 3).await;
    let image_data = base64(&png(1024, 1024));
    for document in &documents {
        let text = serde_json::to_string(document).unwrap();
        assert!(!text.contains(&image_data), "{text}");
        assert!(!text.contains(&base64(&png(1280, 720))), "{text}");
        assert_eq!(document.request["prompt"], prompt);
    }
    let gpt = documents
        .iter()
        .find(|document| document.request["quality"] == "high")
        .unwrap();
    assert_eq!(gpt.request["n"], 2);
    assert_eq!(gpt.request["size"], "1024x1024");
    assert_eq!(gpt.request["output_format"], "png");
    let image = &gpt.response["images"][0];
    assert_eq!(image["media_type"], "image/png");
    assert_eq!(image["width"], 1024);
    assert_eq!(image["height"], 1024);
    assert_eq!(image["bytes"], png(1024, 1024).len());
    assert_eq!(image["sha256"].as_str().unwrap().len(), 64);
}

#[tokio::test]
async fn families_whose_adapters_cannot_generate_images_are_refused_by_the_catalog() {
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
    let mut value = manifest();
    value["release"]["version"] = "image-generation-anthropic".into();
    value["providers"]
        .as_array_mut()
        .unwrap()
        .push(json!({"adapter_instance_key": "anthropic-main", "family": "anthropic"}));
    value["deployments"][0]["adapter_instance_key"] = "anthropic-main".into();
    let refused: CatalogManifest = serde_json::from_value(value).unwrap();
    assert!(refused.validate().is_err());
    assert!(refused.digest().is_err());
    // The database refuses the capability however it is written: copy a
    // chat capability of an Anthropic deployment as image generation.
    let mut value = manifest();
    value["release"]["version"] = "image-generation-anthropic-chat".into();
    value["providers"]
        .as_array_mut()
        .unwrap()
        .push(json!({"adapter_instance_key": "anthropic-main", "family": "anthropic"}));
    value["deployments"].as_array_mut().unwrap().push(json!({
        "name": "claude", "model": "claude-test", "location": null,
        "adapter_instance_key": "anthropic-main",
        "capabilities": [{"operation": "chat", "max_input_bytes": 65536,
                          "max_output_tokens": 64, "max_tokens_per_byte": 1,
                          "tokenizer": "configured", "reservation_ttl_seconds": 60,
                          "chat_input_count_mode": "unsupported"}]
    }));
    let manifest: CatalogManifest = serde_json::from_value(value).unwrap();
    CatalogStore::new(pool.clone())
        .apply(org, &manifest, manifest.digest().unwrap())
        .await
        .unwrap();
    // Sealed and active releases take no rows, so the copy goes into a new
    // release, in a transaction rolled back after.
    let mut tx = pool.begin().await.unwrap();
    let copy: Uuid = sqlx::query_scalar(
        "INSERT INTO gateway.catalog_release (id, organization_id, version, digest)
         VALUES (gen_random_uuid(), $1, 'image-generation-guard', sha256(gen_random_uuid()::TEXT::BYTEA))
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
    .bind(copy)
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    let deployment: Uuid = sqlx::query_scalar(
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
    .bind(copy)
    .bind(account)
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    let refused = sqlx::query(
        "INSERT INTO gateway.catalog_capability
         SELECT (jsonb_populate_record(c, jsonb_build_object(
                    'id', gen_random_uuid(), 'release_id', $3::UUID,
                    'deployment_id', $4::UUID, 'operation', 'image_generation',
                    'image_options', '[{\"size\": \"1024x1024\", \"quality\": \"high\"}]'::jsonb))).*
         FROM gateway.catalog_capability c
         JOIN gateway.catalog_deployment d
           ON d.organization_id = c.organization_id AND d.release_id = c.release_id
          AND d.id = c.deployment_id
         WHERE c.organization_id = $1 AND d.release_id = $2 AND d.name = 'claude'
           AND c.operation = 'chat'",
    )
    .bind(org.0)
    .bind(source)
    .bind(copy)
    .bind(deployment)
    .execute(&mut *tx)
    .await
    .unwrap_err();
    tx.rollback().await.ok();
    assert!(
        refused
            .to_string()
            .contains("image generation is unsupported"),
        "{refused}"
    );
}
