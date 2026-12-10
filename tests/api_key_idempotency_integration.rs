//! Keys that generate a missing `Idempotency-Key` (D-048), end to end: a
//! gateway connected as the least-privilege `gateway_data_plane` role (so
//! verification reads the key's setting with that role's grants) serves a
//! fake OpenAI provider. A `generated` key serves chat, streaming chat and
//! batch creation without the header, each such request reserving under a
//! key of its own (`auto-<uuid>`); a key the client sends still replays; a
//! `required` key is refused with 400 `idempotency_key_required` as before.
//!
//! Needs `GATEWAY_TEST_DATABASE_URL` (the application role) and
//! `GATEWAY_TEST_DATA_PLANE_DATABASE_URL` (the `gateway_data_plane` role on
//! the same database).

use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use axum::{Json, Router, body::Body, extract::State, response::Response, routing::post};
use gateway::{
    ApiKeyIdempotency, ApiKeyPepper, AppConfig, CatalogManifest, CatalogStore, GatewayCommand,
    IdentityStore, OrganizationId,
    domain::identity::{ApiKeyScope, MembershipRole},
};
use serde_json::{Value, json};
use sqlx::{PgPool, postgres::PgPoolOptions};
use uuid::Uuid;

const PEPPER: &str = "api-key-idempotency-test-pepper-0000";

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

/// OpenAI chat completions, plain or streamed, counting the calls it serves.
async fn provider(State(calls): State<Arc<AtomicUsize>>, Json(body): Json<Value>) -> Response {
    calls.fetch_add(1, Ordering::SeqCst);
    let usage = json!({"prompt_tokens": 5, "completion_tokens": 7});
    if body["stream"] == true {
        let chunk = |value: Value| format!("data: {value}\n\n");
        let text = [
            chunk(json!({"id": "c", "model": "m", "choices": [
                {"index": 0, "delta": {"content": "hello"}, "finish_reason": null}]})),
            chunk(json!({"id": "c", "model": "m", "choices": [
                {"index": 0, "delta": {}, "finish_reason": "stop"}]})),
            chunk(json!({"id": "c", "model": "m", "choices": [], "usage": usage})),
            "data: [DONE]\n\n".to_owned(),
        ]
        .concat();
        Response::builder()
            .header("content-type", "text/event-stream")
            .body(Body::from(text))
            .unwrap()
    } else {
        Response::builder()
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "id": "c", "model": "m",
                    "choices": [{"index": 0, "message": {"role": "assistant", "content": "hello"},
                                 "finish_reason": "stop"}],
                    "usage": usage,
                })
                .to_string(),
            ))
            .unwrap()
    }
}

async fn serve(app: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{address}")
}

fn manifest() -> CatalogManifest {
    let capability = |operation: &str| {
        json!({
            "operation": operation, "max_input_bytes": 4096, "max_output_tokens": 64,
            "max_tokens_per_byte": 1, "tokenizer": "configured", "reservation_ttl_seconds": 60,
            "chat_input_count_mode": "unsupported"
        })
    };
    let price = |operation: &str| {
        json!({
            "deployment": "chat-a", "operation": operation, "input_minor_per_token": 3,
            "output_minor_per_token": 11, "cached_input_minor_per_token": 0,
            "reasoning_minor_per_token": 0, "other_minor_per_token": 0, "currency": "USD",
            "source": "idempotency-test", "source_version": "v1", "confidence": "known"
        })
    };
    serde_json::from_value(json!({
        "release": {"version": "idem-1"},
        "providers": [{"adapter_instance_key": "openai-main", "family": "openai"}],
        "deployments": [{"name": "chat-a", "model": "gpt-idempotency", "location": null,
                         "adapter_instance_key": "openai-main",
                         "capabilities": [capability("chat"), capability("chat_stream"),
                                          capability("chat_batch")]}],
        "prices": [price("chat"), price("chat_stream"), price("chat_batch")],
        "routes": [
            {"alias": "chat", "operation": "chat", "deployment": "chat-a"},
            {"alias": "chat", "operation": "chat_stream", "deployment": "chat-a"},
            {"alias": "chat", "operation": "chat_batch", "deployment": "chat-a"}
        ]
    }))
    .unwrap()
}

/// An organization with a budget, a rate limit, a catalog and two inference
/// keys on one service account: one `required`, one `generated`.
async fn seed(pool: &PgPool) -> (OrganizationId, String, String) {
    let identity = IdentityStore::new(
        pool.clone(),
        ApiKeyPepper::from_bytes(PEPPER.as_bytes()).unwrap(),
    );
    let suffix = Uuid::new_v4().simple().to_string();
    let org = identity
        .create_organization(&format!("idem-{suffix}"), "Idempotency test")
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
        .create_service_account(org, user, None, "sdk-app")
        .await
        .unwrap()
        .id;
    let key = |setting| {
        identity.create_api_key_with_idempotency(
            org,
            account,
            &[ApiKeyScope::Inference],
            None,
            user,
            setting,
        )
    };
    let required = key(ApiKeyIdempotency::Required).await.unwrap();
    assert_eq!(required.idempotency, ApiKeyIdempotency::Required);
    let generated = key(ApiKeyIdempotency::Generated).await.unwrap();
    assert_eq!(generated.idempotency, ApiKeyIdempotency::Generated);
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
         VALUES ($1, $2, 'organization', 1000, 10)",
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
    (org, required.bearer, generated.bearer)
}

/// A chat request as an OpenAI SDK sends it: `key` is the
/// `Idempotency-Key`, or none at all.
async fn chat(
    client: &reqwest::Client,
    base: &str,
    bearer: &str,
    key: Option<&str>,
    stream: bool,
) -> (reqwest::StatusCode, String) {
    let path = if stream {
        "/api/inference/v1/chat/completions/stream"
    } else {
        "/api/inference/v1/chat/completions"
    };
    let mut request = client
        .post(format!("{base}{path}"))
        .bearer_auth(bearer)
        .header("x-stainless-retry-count", "0")
        .json(&json!({
            "model": "chat",
            "messages": [{"role": "user", "content": "hello"}],
            "max_tokens": 16
        }));
    if let Some(key) = key {
        request = request.header("idempotency-key", key);
    }
    let response = request.send().await.unwrap();
    let status = response.status();
    (status, response.text().await.unwrap())
}

/// The idempotency keys of the organization's reservations, oldest first,
/// each with whether its trace exists.
async fn reservations(pool: &PgPool, org: OrganizationId) -> Vec<(String, bool)> {
    sqlx::query_as(
        "SELECT r.idempotency_key,
                EXISTS (SELECT 1 FROM gateway.inference_trace t WHERE t.id = r.trace_id)
         FROM gateway.accounting_reservation r
         WHERE r.organization_id = $1 ORDER BY r.created_at, r.id",
    )
    .bind(org.0)
    .fetch_all(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn a_generating_key_serves_requests_without_an_idempotency_key() {
    let Some((app_url, data_plane_url)) = database_urls() else {
        return;
    };
    let pool = PgPoolOptions::new()
        .max_connections(4)
        .connect(&app_url)
        .await
        .unwrap();
    // Migrating also grants the data plane role its access.
    gateway::persistence::migrations::run(&pool).await.unwrap();
    let (org, required, generated) = seed(&pool).await;

    let calls = Arc::new(AtomicUsize::new(0));
    let provider_base = serve(
        Router::new()
            .route("/v1/chat/completions", post(provider))
            .with_state(calls.clone()),
    )
    .await;
    let vars = [
        ("DATABASE_URL", data_plane_url.clone()),
        ("GATEWAY_PROFILE", "data-plane".to_owned()),
        ("BIND_ADDR", "127.0.0.1:0".to_owned()),
        ("API_KEY_PEPPER", PEPPER.to_owned()),
        ("OPENAI_API_KEY", "sk-idempotency".to_owned()),
        ("OPENAI_BASE_URL", format!("{provider_base}/v1")),
        (
            "GATEWAY_INSTANCE_ID",
            format!("idempotency-test-{}", Uuid::new_v4().simple()),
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
    let base = serve(gateway::transport::data_plane_router(state)).await;
    let client = gateway::tls::http_client();

    // A `required` key is refused without the header, exactly as before,
    // before anything is reserved or sent.
    let (status, body) = chat(&client, &base, &required, None, false).await;
    assert_eq!(status, 400, "{body}");
    let problem: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(problem["code"], "idempotency_key_required");
    let (status, body) = chat(&client, &base, &required, None, true).await;
    assert_eq!(status, 400, "{body}");
    assert!(reservations(&pool, org).await.is_empty());
    assert_eq!(calls.load(Ordering::SeqCst), 0);

    // A `generated` key serves it, and two identical headerless requests (an
    // SDK's request and its automatic retry) are two requests.
    let (status, body) = chat(&client, &base, &generated, None, false).await;
    assert_eq!(status, 200, "{body}");
    let (status, body) = chat(&client, &base, &generated, None, false).await;
    assert_eq!(status, 200, "{body}");
    let (status, body) = chat(&client, &base, &generated, None, true).await;
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("event: response.completed"), "{body}");
    assert_eq!(calls.load(Ordering::SeqCst), 3);
    let rows = reservations(&pool, org).await;
    assert_eq!(rows.len(), 3, "{rows:?}");
    for (key, traced) in &rows {
        // The generated key is the reservation's, and its trace is there.
        assert!(key.contains("auto-"), "{key}");
        assert!(traced, "{key}");
    }
    assert_ne!(rows[0].0, rows[1].0);

    // A key the client sends is honored, never replaced: the same key again
    // is the same request, refused as finished without calling the provider
    // (answers are never stored or replayed).
    let sent = Uuid::new_v4().to_string();
    let (status, first) = chat(&client, &base, &generated, Some(&sent), false).await;
    assert_eq!(status, 200, "{first}");
    let (status, again) = chat(&client, &base, &generated, Some(&sent), false).await;
    assert_eq!(status, 409, "{again}");
    let problem: Value = serde_json::from_str(&again).unwrap();
    assert_eq!(problem["code"], "idempotency_terminal");
    assert_eq!(calls.load(Ordering::SeqCst), 4);
    let rows = reservations(&pool, org).await;
    assert_eq!(rows.len(), 4, "{rows:?}");
    assert!(rows.iter().any(|(key, _)| key.contains(&sent)), "{rows:?}");
    // And an invalid one is refused, never replaced.
    let (status, body) = chat(&client, &base, &generated, Some(" "), false).await;
    assert_eq!(status, 400, "{body}");
    let problem: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(problem["code"], "idempotency_key_invalid");

    // Creating a batch is inference too.
    let line = json!({"custom_id": "a", "method": "POST", "url": "/v1/chat/completions",
                      "body": {"model": "chat", "messages": [{"role": "user", "content": "hi"}],
                               "max_tokens": 8}});
    let form = format!(
        "--b\r\nContent-Disposition: form-data; name=\"purpose\"\r\n\r\nbatch\r\n\
         --b\r\nContent-Disposition: form-data; name=\"file\"; filename=\"in.jsonl\"\r\n\r\n\
         {line}\r\n--b--\r\n"
    );
    let file: Value = client
        .post(format!("{base}/api/inference/v1/files"))
        .bearer_auth(&generated)
        .header("content-type", "multipart/form-data; boundary=b")
        .body(form)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let create_batch = |bearer: &str| {
        client
            .post(format!("{base}/api/inference/v1/batches"))
            .bearer_auth(bearer)
            .json(
                &json!({"input_file_id": file["id"], "endpoint": "/v1/chat/completions",
                          "completion_window": "24h"}),
            )
            .send()
    };
    let refused = create_batch(&required).await.unwrap();
    assert_eq!(refused.status(), 400);
    let batch = create_batch(&generated).await.unwrap();
    assert_eq!(batch.status(), 200, "{}", batch.text().await.unwrap());
    let key: String =
        sqlx::query_scalar("SELECT idempotency_key FROM gateway.batch WHERE organization_id = $1")
            .bind(org.0)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(key.starts_with("auto-"), "{key}");
}
