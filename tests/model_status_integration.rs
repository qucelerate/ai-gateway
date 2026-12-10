//! An organization's status for each catalog model (D-052): `approved` by
//! default, or `restricted`, set through the admin API and carried to data
//! planes in the configuration version it publishes. Routing never sends a
//! request made with an API key to a restricted model: an alias that
//! reaches only restricted deployments is refused with `model_restricted`
//! on every surface (chat, embeddings, the Gemini-compatible API), route
//! and failover candidates serving one are skipped, and the model listing
//! leaves such aliases out.
//!
//! Needs `GATEWAY_TEST_DATABASE_URL` and `GATEWAY_TEST_DATA_PLANE_DATABASE_URL`
//! (as `routing_policy_integration` does).

use std::time::Duration;

use axum::{
    Json, Router,
    body::Body,
    http::{Method, StatusCode, header::COOKIE},
    response::Response,
    routing::post,
};
use gateway::{
    ApiKeyPepper, AppConfig, CatalogManifest, CatalogStore, GatewayCommand, IdentityStore,
    OrganizationId, UserAccountId,
    domain::{
        auth::AuthCrypto,
        identity::{ApiKeyScope, MembershipRole},
    },
    persistence::{AdminStore, AuthStore, model_cards::ModelCardStore, reporting::ReportingStore},
};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use sqlx::{PgPool, postgres::PgPoolOptions};
use tower::ServiceExt;
use uuid::Uuid;

const PEPPER: &str = "model-status-test-pepper-0000000000000";
const HMAC_KEY: &[u8] = b"model-status-integration-hmac-01";
const SESSION_COOKIE: &str = "__Host-gateway_session";
const BROWSER_COOKIE: &str = "__Host-gateway_oidc_browser";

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

/// OpenAI chat completions that always succeed.
async fn chat_provider(Json(body): Json<Value>) -> Response {
    json_response(json!({
        "id": "c", "model": body["model"],
        "choices": [{"index": 0, "message": {"role": "assistant", "content": "hello"},
                     "finish_reason": "stop"}],
        "usage": {"prompt_tokens": 5, "completion_tokens": 7},
    }))
}

/// OpenAI embeddings that always succeed.
async fn embeddings_provider(Json(body): Json<Value>) -> Response {
    json_response(json!({
        "object": "list", "model": body["model"],
        "data": [{"object": "embedding", "index": 0, "embedding": [0.25, 0.5]}],
        "usage": {"prompt_tokens": 2, "total_tokens": 2},
    }))
}

fn json_response(body: Value) -> Response {
    Response::builder()
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap()
}

async fn serve(app: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{address}")
}

/// `both` splits chat between `chat-a` (model `gpt-a`) and `chat-b`
/// (`gpt-b`); `a-only` routes chat to `chat-a` alone, and `embed-a`
/// embeddings to `embed-a`, another deployment of `gpt-a`.
fn manifest() -> CatalogManifest {
    let capability = |operation: &str| {
        json!({
            "operation": operation, "max_input_bytes": 4096, "max_output_tokens": 64,
            "max_tokens_per_byte": 1, "tokenizer": "configured",
            "reservation_ttl_seconds": 60, "chat_input_count_mode": "unsupported"
        })
    };
    let deployment = |name: &str, model: &str, operation: &str| {
        json!({
            "name": name, "model": model, "location": null,
            "adapter_instance_key": "openai-main",
            "capabilities": [capability(operation)]
        })
    };
    let price = |deployment: &str, operation: &str| {
        json!({
            "deployment": deployment, "operation": operation, "input_minor_per_token": 3,
            "output_minor_per_token": 11, "cached_input_minor_per_token": 0,
            "reasoning_minor_per_token": 0, "other_minor_per_token": 0, "currency": "USD",
            "source": "model-status-test", "source_version": "v1", "confidence": "known"
        })
    };
    serde_json::from_value(json!({
        "release": {"version": "model-status-1"},
        "providers": [{"adapter_instance_key": "openai-main", "family": "openai"}],
        "deployments": [
            deployment("chat-a", "gpt-a", "chat"),
            deployment("chat-b", "gpt-b", "chat"),
            deployment("embed-a", "gpt-a", "embeddings")
        ],
        "prices": [
            price("chat-a", "chat"), price("chat-b", "chat"), price("embed-a", "embeddings")
        ],
        "routes": [
            {"alias": "both", "operation": "chat", "deployment": "chat-a"},
            {"alias": "both", "operation": "chat", "deployment": "chat-b"},
            {"alias": "a-only", "operation": "chat", "deployment": "chat-a"},
            {"alias": "embed-a", "operation": "embeddings", "deployment": "embed-a"}
        ]
    }))
    .unwrap()
}

struct Seeded {
    org: OrganizationId,
    bearer: String,
    admin: UserAccountId,
    reader: UserAccountId,
}

async fn seed(pool: &PgPool) -> Seeded {
    let identity = IdentityStore::new(
        pool.clone(),
        ApiKeyPepper::from_bytes(PEPPER.as_bytes()).unwrap(),
    );
    let suffix = Uuid::new_v4().simple().to_string();
    let org = identity
        .create_organization(&format!("model-status-{suffix}"), "Model status test")
        .await
        .unwrap()
        .id;
    let user = |role: &'static str| {
        let identity = identity.clone();
        async move {
            let user = identity
                .create_user(org, None, None, None, Some(role))
                .await
                .unwrap()
                .id;
            identity
                .add_organization_membership(org, user, MembershipRole::Member)
                .await
                .unwrap();
            sqlx::query(
                "INSERT INTO gateway.admin_role_binding
                     (id, organization_id, user_id, team_id, role, enabled)
                 VALUES ($1, $2, $3, NULL, $4, true)",
            )
            .bind(Uuid::new_v4())
            .bind(org.0)
            .bind(user.0)
            .bind(role)
            .execute(pool)
            .await
            .unwrap();
            user
        }
    };
    let admin = user("organization_admin").await;
    let reader = user("read_only_member").await;
    let owner = identity
        .create_user(org, None, None, None, Some("organization_owner"))
        .await
        .unwrap()
        .id;
    identity
        .add_organization_membership(org, owner, MembershipRole::Owner)
        .await
        .unwrap();
    let account = identity
        .create_service_account(org, owner, None, "model-status")
        .await
        .unwrap()
        .id;
    let bearer = identity
        .create_api_key(
            org,
            account,
            &[ApiKeyScope::Inference, ApiKeyScope::Embeddings],
            None,
            owner,
        )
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
    Seeded {
        org,
        bearer,
        admin,
        reader,
    }
}

async fn session(pool: &PgPool, crypto: &AuthCrypto, user: UserAccountId) -> (String, String) {
    let browser = crypto.opaque_token().as_str().to_owned();
    let session = crypto.new_session(user, &browser, Duration::from_secs(3600));
    sqlx::query(
        "INSERT INTO gateway.session
             (id, token_digest, user_id, browser_binding_digest, expires_at)
         VALUES ($1, $2, $3, $4, to_timestamp($5))",
    )
    .bind(session.id)
    .bind(&session.token_digest)
    .bind(user.0)
    .bind(&session.browser_binding_digest)
    .bind(session.expires_at as i64)
    .execute(pool)
    .await
    .unwrap();
    (session.token.clone(), browser)
}

/// An admin request; a write sends `if_match` and a fresh idempotency key.
async fn send(
    router: &Router,
    method: Method,
    uri: &str,
    session: &(String, String),
    if_match: &str,
    body: Option<Value>,
) -> (StatusCode, Option<String>, Value) {
    let mut builder = axum::http::Request::builder()
        .method(method.clone())
        .uri(uri)
        .header(
            COOKIE,
            format!(
                "{SESSION_COOKIE}={}; {BROWSER_COOKIE}={}",
                session.0, session.1
            ),
        );
    if method != Method::GET {
        builder = builder
            .header("idempotency-key", Uuid::new_v4().to_string())
            .header("if-match", if_match)
            .header("origin", "https://gateway.example");
    }
    if body.is_some() {
        builder = builder.header("content-type", "application/json");
    }
    let response = router
        .clone()
        .oneshot(
            builder
                .body(body.map_or_else(Body::empty, |body| Body::from(body.to_string())))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let etag = response
        .headers()
        .get("etag")
        .map(|value| value.to_str().unwrap().to_owned());
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        etag,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

/// A request's status and problem code, if any.
async fn infer(
    client: &reqwest::Client,
    base: &str,
    bearer: &str,
    path: &str,
    body: Value,
    idempotency_key: &str,
) -> (u16, Option<String>) {
    let response = client
        .post(format!("{base}{path}"))
        .bearer_auth(bearer)
        .header("idempotency-key", idempotency_key)
        .json(&body)
        .send()
        .await
        .unwrap();
    let status = response.status().as_u16();
    let body: Value = response.json().await.unwrap_or(Value::Null);
    (status, body["code"].as_str().map(str::to_owned))
}

async fn chat_as(
    client: &reqwest::Client,
    base: &str,
    bearer: &str,
    model: &str,
    idempotency_key: &str,
) -> (u16, Option<String>) {
    infer(
        client,
        base,
        bearer,
        "/api/inference/v1/chat/completions",
        json!({
            "model": model,
            "messages": [{"role": "user", "content": "hello"}],
            "max_tokens": 16
        }),
        idempotency_key,
    )
    .await
}

async fn chat(
    client: &reqwest::Client,
    base: &str,
    bearer: &str,
    model: &str,
) -> (u16, Option<String>) {
    chat_as(client, base, bearer, model, &Uuid::new_v4().to_string()).await
}

async fn embed(
    client: &reqwest::Client,
    base: &str,
    bearer: &str,
    model: &str,
) -> (u16, Option<String>) {
    infer(
        client,
        base,
        bearer,
        "/api/inference/v1/embeddings",
        json!({"model": model, "input": ["hello"]}),
        &Uuid::new_v4().to_string(),
    )
    .await
}

/// A Gemini-API `generateContent` call's status and body.
async fn gemini(client: &reqwest::Client, base: &str, bearer: &str, model: &str) -> (u16, Value) {
    let response = client
        .post(format!(
            "{base}/api/inference/gemini/v1beta/models/{model}:generateContent"
        ))
        .header("x-goog-api-key", bearer)
        .header("idempotency-key", Uuid::new_v4().to_string())
        .json(&json!({
            "contents": [{"role": "user", "parts": [{"text": "hello"}]}],
            "generationConfig": {"maxOutputTokens": 16},
        }))
        .send()
        .await
        .unwrap();
    let status = response.status().as_u16();
    (status, response.json().await.unwrap_or(Value::Null))
}

/// Sends chat to `model` until it answers `status` (the data plane polls
/// its configuration every second), at most for 20 seconds.
async fn until(
    client: &reqwest::Client,
    base: &str,
    bearer: &str,
    model: &str,
    status: u16,
) -> (u16, Option<String>) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    loop {
        let answer = chat(client, base, bearer, model).await;
        if answer.0 == status || tokio::time::Instant::now() > deadline {
            return answer;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

async fn latest_document(pool: &PgPool, org: OrganizationId) -> Value {
    sqlx::query_scalar(
        "SELECT v.document FROM gateway.config_feed f
         JOIN gateway.config_version v
           ON v.organization_id = f.organization_id AND v.id = f.version_id
         WHERE f.organization_id = $1 AND f.kind = 'version'
         ORDER BY f.sequence DESC LIMIT 1",
    )
    .bind(org.0)
    .fetch_one(pool)
    .await
    .unwrap()
}

/// Reservations of `org` by the deployment that served them.
async fn served(pool: &PgPool, org: OrganizationId) -> Vec<(String, i64)> {
    sqlx::query_as(
        "SELECT d.name, count(*)
         FROM gateway.accounting_reservation r
         JOIN gateway.catalog_deployment d
           ON d.organization_id = r.organization_id AND d.release_id = r.catalog_release_id
          AND d.id = r.catalog_deployment_id
         WHERE r.organization_id = $1
         GROUP BY d.name ORDER BY d.name",
    )
    .bind(org.0)
    .fetch_all(pool)
    .await
    .unwrap()
}

fn count(counts: &[(String, i64)], name: &str) -> i64 {
    counts
        .iter()
        .find(|(deployment, _)| deployment == name)
        .map_or(0, |(_, count)| *count)
}

/// The aliases the model listing shows the key.
async fn listed(client: &reqwest::Client, base: &str, bearer: &str) -> Vec<String> {
    let body: Value = client
        .get(format!("{base}/api/inference/v1/models"))
        .bearer_auth(bearer)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let mut ids: Vec<String> = body["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|model| model["id"].as_str().unwrap().to_owned())
        .collect();
    ids.sort();
    ids
}

#[tokio::test]
async fn requests_never_reach_a_restricted_model() {
    let Some((app_url, data_plane_url)) = database_urls() else {
        return;
    };
    let pool = PgPoolOptions::new()
        .max_connections(4)
        .connect(&app_url)
        .await
        .unwrap();
    gateway::persistence::migrations::run(&pool).await.unwrap();
    let seeded = seed(&pool).await;
    let org = seeded.org;
    let crypto = AuthCrypto::new(HMAC_KEY, &[43_u8; 32]).unwrap();
    let admin = session(&pool, &crypto, seeded.admin).await;
    let reader = session(&pool, &crypto, seeded.reader).await;
    let router = gateway::transport::model_cards::router(
        AuthStore::new(pool.clone()),
        AdminStore::new(pool.clone()),
        Some(crypto.clone()),
        ModelCardStore::new(pool.clone()),
        ReportingStore::new(pool.clone()),
        gateway::persistence::trace_policy::TracePolicyStore::new(pool.clone()),
        std::sync::Arc::new(gateway::domain::model_card_files::CardLibrary::default()),
        None,
    );
    let catalog = format!("/api/admin/v1/organizations/{}/catalog", org.0);
    let path = format!("{catalog}/models/gpt-a/status");

    // Never set: approved, version 0, no ETag; the configuration version
    // carries no restricted models.
    let (status, etag, body) = send(&router, Method::GET, &path, &reader, "", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(etag, None);
    assert_eq!(
        body,
        json!({"model": "gpt-a", "status": "approved", "version": 0,
               "updated_at": null, "updated_by": null})
    );
    assert!(
        latest_document(&pool, org)
            .await
            .get("restricted_models")
            .is_none()
    );

    let provider_base = serve(
        Router::new()
            .route("/v1/chat/completions", post(chat_provider))
            .route("/v1/embeddings", post(embeddings_provider)),
    )
    .await;
    let vars = [
        ("DATABASE_URL", data_plane_url.clone()),
        ("GATEWAY_PROFILE", "data-plane".to_owned()),
        ("BIND_ADDR", "127.0.0.1:0".to_owned()),
        ("API_KEY_PEPPER", PEPPER.to_owned()),
        ("OPENAI_API_KEY", "sk-model-status".to_owned()),
        ("OPENAI_BASE_URL", format!("{provider_base}/v1")),
        (
            "GATEWAY_INSTANCE_ID",
            format!("model-status-test-{}", Uuid::new_v4().simple()),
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
        .with_trace_objects(Some(std::sync::Arc::new(
            gateway::application::trace_objects::MemoryTraceObjects::default(),
        )));
    let base = serve(gateway::transport::data_plane_router(state)).await;
    let client = gateway::tls::http_client();
    let bearer = &seeded.bearer;
    assert_eq!(chat(&client, &base, bearer, "a-only").await.0, 200);
    assert_eq!(chat(&client, &base, bearer, "both").await.0, 200);
    assert_eq!(embed(&client, &base, bearer, "embed-a").await.0, 200);
    let (status, body) = gemini(&client, &base, bearer, "a-only").await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        listed(&client, &base, bearer).await,
        ["a-only", "both", "embed-a"]
    );
    // A request of `both` that went to `chat-a`, to retry once its model
    // is restricted.
    let mut a_key = None;
    for n in 0..64 {
        let key = format!("a-retry-{}-{n}", Uuid::new_v4().simple());
        let before = served(&pool, org).await;
        assert_eq!(chat_as(&client, &base, bearer, "both", &key).await.0, 200);
        if count(&served(&pool, org).await, "chat-a") != count(&before, "chat-a") {
            a_key = Some(key);
            break;
        }
    }
    let a_key = a_key.expect("one of 64 requests went to chat-a");

    // A reader cannot set it; an unknown status is refused.
    let (status, _, body) = send(
        &router,
        Method::PUT,
        &path,
        &reader,
        "\"v0\"",
        Some(json!({"status": "restricted"})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    for (input, code) in [
        (json!({"status": "under_review"}), "invalid_model_status"),
        (
            json!({"status": "restricted", "reason": "x"}),
            "request_body_unprocessable",
        ),
    ] {
        let (status, _, problem) = send(
            &router,
            Method::PUT,
            &path,
            &admin,
            "*",
            Some(input.clone()),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{input} {problem}"
        );
        assert_eq!(problem["code"], code, "{input} {problem}");
    }

    // Restricted: created at version 1, audited, and carried in the
    // configuration version.
    let (status, etag, body) = send(
        &router,
        Method::PUT,
        &path,
        &admin,
        "\"v0\"",
        Some(json!({"status": "restricted"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(etag.as_deref(), Some("\"v1\""));
    assert_eq!(body["status"], "restricted");
    assert_eq!(body["version"], 1);
    assert_eq!(body["updated_by"]["id"], json!(seeded.admin.0));
    let audited: Vec<String> = sqlx::query_scalar(
        "SELECT outcome FROM gateway.audit_event
         WHERE organization_id = $1 AND action = 'model_status.set'
           AND entity_type = 'model_status'
         ORDER BY outcome",
    )
    .bind(org.0)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(audited, ["denied", "succeeded"]);
    assert_eq!(
        latest_document(&pool, org).await["restricted_models"],
        json!(["gpt-a"])
    );

    // Once the data plane loads it: an alias that reaches only `gpt-a` is
    // refused on every surface, before anything is reserved.
    assert_eq!(
        until(&client, &base, bearer, "a-only", 403).await,
        (403, Some("model_restricted".into()))
    );
    let before = served(&pool, org).await;
    assert_eq!(
        embed(&client, &base, bearer, "embed-a").await,
        (403, Some("model_restricted".into()))
    );
    let (status, body) = gemini(&client, &base, bearer, "a-only").await;
    assert_eq!(status, 403, "{body}");
    assert!(body.to_string().contains("model_restricted"), "{body}");
    // Its retry is refused rather than replayed on `chat-b` under its key.
    assert_eq!(
        chat_as(&client, &base, bearer, "both", &a_key).await,
        (403, Some("model_restricted".into()))
    );
    assert_eq!(served(&pool, org).await, before, "nothing was reserved");
    // `both` skips `chat-a` and is served by `chat-b`.
    for _ in 0..30 {
        assert_eq!(chat(&client, &base, bearer, "both").await.0, 200);
    }
    let after = served(&pool, org).await;
    assert_eq!(count(&after, "chat-b") - count(&before, "chat-b"), 30);
    assert_eq!(count(&after, "chat-a"), count(&before, "chat-a"));
    // The listing shows only what the key can still reach.
    assert_eq!(listed(&client, &base, bearer).await, ["both"]);

    // The card and the model list show it.
    let (status, _, card) = send(
        &router,
        Method::GET,
        &format!("{catalog}/models/gpt-a/card"),
        &reader,
        "",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{card}");
    assert_eq!(card["organization_status"]["status"], "restricted");
    assert_eq!(card["organization_status"]["version"], 1);
    let (status, _, list) = send(
        &router,
        Method::GET,
        &format!("{catalog}/model-cards"),
        &reader,
        "",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{list}");
    let statuses: Vec<(String, String)> = list["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| {
            (
                item["model"].as_str().unwrap().to_owned(),
                item["status"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    assert_eq!(
        statuses,
        [
            ("gpt-a".to_owned(), "restricted".to_owned()),
            ("gpt-b".to_owned(), "approved".to_owned())
        ]
    );

    // A stale If-Match is refused.
    let (status, _, problem) = send(
        &router,
        Method::PUT,
        &path,
        &admin,
        "\"v0\"",
        Some(json!({"status": "approved"})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{problem}");
    assert_eq!(problem["code"], "version_conflict");

    // Both models restricted: `both` has nothing left.
    let (status, _, _) = send(
        &router,
        Method::PUT,
        &format!("{catalog}/models/gpt-b/status"),
        &admin,
        "\"v0\"",
        Some(json!({"status": "restricted"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(
        latest_document(&pool, org).await["restricted_models"],
        json!(["gpt-a", "gpt-b"])
    );
    assert_eq!(
        until(&client, &base, bearer, "both", 403).await,
        (403, Some("model_restricted".into()))
    );

    // Approved again: everything is served, and the document is as before.
    for (model, version) in [("gpt-a", "\"v1\""), ("gpt-b", "*")] {
        let (status, _, body) = send(
            &router,
            Method::PUT,
            &format!("{catalog}/models/{model}/status"),
            &admin,
            version,
            Some(json!({"status": "approved"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["version"], 2);
    }
    assert!(
        latest_document(&pool, org)
            .await
            .get("restricted_models")
            .is_none()
    );
    assert_eq!(until(&client, &base, bearer, "a-only", 200).await.0, 200);
    assert_eq!(embed(&client, &base, bearer, "embed-a").await.0, 200);
    let (status, etag, body) = send(&router, Method::GET, &path, &reader, "", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(etag.as_deref(), Some("\"v2\""));
    assert_eq!(body["status"], "approved");
}
