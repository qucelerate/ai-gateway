//! Model access per team, service account, API key and user (D-056): each
//! may have a list of allowed aliases and patterns, set through the admin
//! API. A request may use an alias only when it matches every list that
//! applies to its key (the key's, its service account's, that account's
//! team's and its owner's); otherwise it is refused with
//! `403 model_not_permitted` before the catalog is read, so an unknown alias
//! is refused alike, and the model listing shows only permitted aliases.
//! The lists are read live by the data plane as it verifies the key.
//!
//! Needs `GATEWAY_TEST_DATABASE_URL` and `GATEWAY_TEST_DATA_PLANE_DATABASE_URL`
//! (as `model_status_integration` does).

use std::{sync::Arc, time::Duration};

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
    application::trace_objects::{MemoryTraceObjects, TraceObjects},
    domain::{
        auth::AuthCrypto,
        identity::{ApiKeyScope, MembershipRole},
    },
    persistence::{AdminStore, AuthStore, model_access::ModelAccessStore},
};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use sqlx::{PgPool, postgres::PgPoolOptions};
use tower::ServiceExt;
use uuid::Uuid;

const PEPPER: &str = "model-access-test-pepper-000000000000";
const HMAC_KEY: &[u8] = b"model-access-integration-hmac-01";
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

/// Chat aliases `claude-haiku`, `claude-sonnet` and `gpt-4o` on one
/// deployment, and the embeddings alias `embed-small` on another.
fn manifest() -> CatalogManifest {
    let capability = |operation: &str| {
        json!({
            "operation": operation, "max_input_bytes": 4096, "max_output_tokens": 64,
            "max_tokens_per_byte": 1, "tokenizer": "configured",
            "reservation_ttl_seconds": 60, "chat_input_count_mode": "unsupported"
        })
    };
    let price = |deployment: &str, operation: &str| {
        json!({
            "deployment": deployment, "operation": operation, "input_minor_per_token": 3,
            "output_minor_per_token": 11, "cached_input_minor_per_token": 0,
            "reasoning_minor_per_token": 0, "other_minor_per_token": 0, "currency": "USD",
            "source": "model-access-test", "source_version": "v1", "confidence": "known"
        })
    };
    serde_json::from_value(json!({
        "release": {"version": "model-access-1"},
        "providers": [{"adapter_instance_key": "openai-main", "family": "openai"}],
        "deployments": [
            {"name": "chat-a", "model": "gpt-a", "location": null,
             "adapter_instance_key": "openai-main",
             "capabilities": [capability("chat"), capability("chat_batch")]},
            {"name": "embed-a", "model": "embed-a", "location": null,
             "adapter_instance_key": "openai-main",
             "capabilities": [capability("embeddings")]}
        ],
        "prices": [
            price("chat-a", "chat"), price("chat-a", "chat_batch"),
            price("embed-a", "embeddings")
        ],
        "routes": [
            {"alias": "claude-haiku", "operation": "chat", "deployment": "chat-a"},
            {"alias": "claude-sonnet", "operation": "chat", "deployment": "chat-a"},
            {"alias": "gpt-4o", "operation": "chat", "deployment": "chat-a"},
            {"alias": "gpt-4o", "operation": "chat_batch", "deployment": "chat-a"},
            {"alias": "embed-small", "operation": "embeddings", "deployment": "embed-a"}
        ]
    }))
    .unwrap()
}

struct Seeded {
    org: OrganizationId,
    admin: UserAccountId,
    reader: UserAccountId,
    /// A team, its member `team_owner`, and their service account's key.
    team: Uuid,
    team_key: String,
    /// A service account with no team, owned by `solo_owner`, and two keys.
    solo_owner: Uuid,
    solo_account: gateway::ServiceAccountId,
    solo_key_a: (Uuid, String),
    solo_key_b: String,
    owner: UserAccountId,
    identity: IdentityStore,
}

async fn seed(pool: &PgPool) -> Seeded {
    let identity = IdentityStore::new(
        pool.clone(),
        ApiKeyPepper::from_bytes(PEPPER.as_bytes()).unwrap(),
    );
    let suffix = Uuid::new_v4().simple().to_string();
    let org = identity
        .create_organization(&format!("model-access-{suffix}"), "Model access test")
        .await
        .unwrap()
        .id;
    let member = |role: Option<&'static str>| {
        let identity = identity.clone();
        async move {
            let user = identity
                .create_user(org, None, None, None, Some("member"))
                .await
                .unwrap()
                .id;
            identity
                .add_organization_membership(org, user, MembershipRole::Member)
                .await
                .unwrap();
            if let Some(role) = role {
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
            }
            user
        }
    };
    let admin = member(Some("organization_admin")).await;
    let reader = member(Some("read_only_member")).await;
    let team_owner = member(None).await;
    let solo_owner = member(None).await;
    // Keys are created by an owner, as the console's actor.
    let owner = identity
        .create_user(org, None, None, None, Some("owner"))
        .await
        .unwrap()
        .id;
    identity
        .add_organization_membership(org, owner, MembershipRole::Owner)
        .await
        .unwrap();
    let team = identity.create_team(org, "model-access").await.unwrap().id;
    identity
        .add_team_membership(org, team, team_owner, MembershipRole::Member)
        .await
        .unwrap();
    let scopes = [ApiKeyScope::Inference, ApiKeyScope::Embeddings];
    let team_account = identity
        .create_service_account(org, team_owner, Some(team), "team-app")
        .await
        .unwrap()
        .id;
    let team_key = identity
        .create_api_key(org, team_account, &scopes, None, owner)
        .await
        .unwrap()
        .bearer;
    let solo_account = identity
        .create_service_account(org, solo_owner, None, "solo-app")
        .await
        .unwrap()
        .id;
    let solo_a = identity
        .create_api_key(org, solo_account, &scopes, None, owner)
        .await
        .unwrap();
    let solo_key_b = identity
        .create_api_key(org, solo_account, &scopes, None, owner)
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
        admin,
        reader,
        team: team.0,
        team_key,
        solo_owner: solo_owner.0,
        solo_account,
        solo_key_a: (solo_a.id.0, solo_a.bearer),
        solo_key_b,
        owner,
        identity,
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

/// A request's status and problem body.
async fn infer(
    client: &reqwest::Client,
    base: &str,
    bearer: &str,
    path: &str,
    body: Value,
) -> (u16, Value) {
    let response = client
        .post(format!("{base}{path}"))
        .bearer_auth(bearer)
        .header("idempotency-key", Uuid::new_v4().to_string())
        .json(&body)
        .send()
        .await
        .unwrap();
    let status = response.status().as_u16();
    (status, response.json().await.unwrap_or(Value::Null))
}

/// Chat with `model`: its status and problem code, if any.
async fn chat(
    client: &reqwest::Client,
    base: &str,
    bearer: &str,
    model: &str,
) -> (u16, Option<String>) {
    let (status, body) = infer(
        client,
        base,
        bearer,
        "/api/inference/v1/chat/completions",
        json!({
            "model": model,
            "messages": [{"role": "user", "content": "hello"}],
            "max_tokens": 16
        }),
    )
    .await;
    (status, body["code"].as_str().map(str::to_owned))
}

async fn embed(
    client: &reqwest::Client,
    base: &str,
    bearer: &str,
    model: &str,
) -> (u16, Option<String>) {
    let (status, body) = infer(
        client,
        base,
        bearer,
        "/api/inference/v1/embeddings",
        json!({"model": model, "input": ["hello"]}),
    )
    .await;
    (status, body["code"].as_str().map(str::to_owned))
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

async fn model_status(client: &reqwest::Client, base: &str, bearer: &str, model: &str) -> u16 {
    client
        .get(format!("{base}/api/inference/v1/models/{model}"))
        .bearer_auth(bearer)
        .send()
        .await
        .unwrap()
        .status()
        .as_u16()
}

/// Sets `path`'s list to `aliases` (any state), returning the new ETag.
async fn set(router: &Router, admin: &(String, String), path: &str, aliases: &[&str]) -> String {
    let (status, etag, body) = send(
        router,
        Method::PUT,
        path,
        admin,
        "*",
        Some(json!({ "aliases": aliases })),
    )
    .await;
    assert!(
        status == StatusCode::CREATED || status == StatusCode::OK,
        "{status} {body}"
    );
    etag.unwrap()
}

async fn remove(router: &Router, admin: &(String, String), path: &str) {
    let (status, _, body) = send(router, Method::DELETE, path, admin, "*", None).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
}

#[tokio::test]
async fn each_scope_limits_the_aliases_its_keys_may_call() {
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
    let crypto = AuthCrypto::new(HMAC_KEY, &[47_u8; 32]).unwrap();
    let admin = session(&pool, &crypto, seeded.admin).await;
    let reader = session(&pool, &crypto, seeded.reader).await;
    let router = gateway::transport::model_access::router(
        AuthStore::new(pool.clone()),
        AdminStore::new(pool.clone()),
        Some(crypto.clone()),
        ModelAccessStore::new(pool.clone()),
    );
    let base_path = format!("/api/admin/v1/organizations/{}/model-access", org.0);
    let key_path = format!("{base_path}/api-keys/{}", seeded.solo_key_a.0);
    let account_path = format!("{base_path}/service-accounts/{}", seeded.solo_account.0);
    let team_path = format!("{base_path}/teams/{}", seeded.team);
    let user_path = format!("{base_path}/users/{}", seeded.solo_owner);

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
        ("OPENAI_API_KEY", "sk-model-access".to_owned()),
        ("OPENAI_BASE_URL", format!("{provider_base}/v1")),
        (
            "GATEWAY_INSTANCE_ID",
            format!("model-access-test-{}", Uuid::new_v4().simple()),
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
        .with_trace_objects(Some(
            Arc::new(MemoryTraceObjects::default()) as Arc<dyn TraceObjects>
        ));
    let base = serve(gateway::transport::data_plane_router(state)).await;
    let client = gateway::tls::http_client();
    let key_a = &seeded.solo_key_a.1;
    let key_b = &seeded.solo_key_b;
    let team_key = &seeded.team_key;
    let all = ["claude-haiku", "claude-sonnet", "embed-small", "gpt-4o"];

    // No list anywhere: every alias, as before.
    for key in [key_a, key_b, team_key] {
        assert_eq!(chat(&client, &base, key, "gpt-4o").await.0, 200);
        assert_eq!(chat(&client, &base, key, "claude-haiku").await.0, 200);
        assert_eq!(embed(&client, &base, key, "embed-small").await.0, 200);
        assert_eq!(listed(&client, &base, key).await, all);
    }
    // An unknown alias is unknown, and its model card is not found.
    let (unknown, _) = chat(&client, &base, key_a, "no-such-alias").await;
    assert_ne!(unknown, 403);
    let not_found = model_status(&client, &base, key_a, "no-such-alias").await;
    assert_eq!(not_found, 404);

    // Admin API: a reader may read but not write; entries are checked.
    let (status, _, body) = send(&router, Method::GET, &key_path, &reader, "", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "no list yet: {body}");
    let (status, _, body) = send(
        &router,
        Method::PUT,
        &key_path,
        &reader,
        "*",
        Some(json!({"aliases": ["gpt-4o"]})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    for (input, code) in [
        (json!({"aliases": ["gpt 4o"]}), "invalid_model_access"),
        (json!({"aliases": [""]}), "invalid_model_access"),
        (
            json!({"aliases": ["x".repeat(256)]}),
            "invalid_model_access",
        ),
        (
            json!({"aliases": (0..201).map(|n| format!("m{n}")).collect::<Vec<_>>()}),
            "invalid_model_access",
        ),
        (
            json!({"aliases": [], "note": "x"}),
            "request_body_unprocessable",
        ),
    ] {
        let (status, _, problem) =
            send(&router, Method::PUT, &key_path, &admin, "*", Some(input)).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{problem}");
        assert_eq!(problem["code"], code, "{problem}");
    }
    // A scope that is not the organization's is not found.
    let (status, _, body) = send(
        &router,
        Method::PUT,
        &format!("{base_path}/teams/{}", Uuid::new_v4()),
        &admin,
        "*",
        Some(json!({"aliases": ["gpt-4o"]})),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");

    // The key's own list: duplicates dropped, stored sorted, versioned.
    let (status, etag, body) = send(
        &router,
        Method::PUT,
        &key_path,
        &admin,
        "*",
        Some(json!({"aliases": ["gpt-4o", "embed-*", "gpt-4o"]})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(etag.as_deref(), Some("\"v1\""));
    assert_eq!(body["scope_kind"], "api-key");
    assert_eq!(body["scope_id"], seeded.solo_key_a.0.to_string());
    assert_eq!(body["aliases"], json!(["embed-*", "gpt-4o"]));
    assert_eq!(body["version"], 1);
    assert_eq!(body["updated_by"], seeded.admin.0.to_string());
    let (status, etag, read) = send(&router, Method::GET, &key_path, &reader, "", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(etag.as_deref(), Some("\"v1\""));
    assert_eq!(read, body);

    assert_eq!(chat(&client, &base, key_a, "gpt-4o").await.0, 200);
    assert_eq!(embed(&client, &base, key_a, "embed-small").await.0, 200);
    assert_eq!(
        chat(&client, &base, key_a, "claude-haiku").await,
        (403, Some("model_not_permitted".to_owned()))
    );
    // An alias outside the list is refused alike whether it exists or not.
    assert_eq!(
        chat(&client, &base, key_a, "no-such-alias").await,
        (403, Some("model_not_permitted".to_owned()))
    );
    // The detail names the alias asked for, never the list.
    let (_, problem) = infer(
        &client,
        &base,
        key_a,
        "/api/inference/v1/chat/completions",
        json!({"model": "claude-haiku", "messages": [{"role": "user", "content": "hi"}],
               "max_tokens": 16}),
    )
    .await;
    let detail = problem["detail"].as_str().unwrap();
    assert!(detail.contains("claude-haiku"), "{detail}");
    assert!(
        !detail.contains("gpt-4o") && !detail.contains("embed-"),
        "{detail}"
    );
    // The listing and the model card show only permitted aliases; a card
    // outside the list is as not found as an unknown one.
    assert_eq!(
        listed(&client, &base, key_a).await,
        ["embed-small", "gpt-4o"]
    );
    assert_eq!(model_status(&client, &base, key_a, "gpt-4o").await, 200);
    assert_eq!(
        model_status(&client, &base, key_a, "claude-haiku").await,
        not_found
    );
    // The account's other key is not limited by it.
    assert_eq!(chat(&client, &base, key_b, "claude-haiku").await.0, 200);
    assert_eq!(listed(&client, &base, key_b).await, all);

    // The key's service account: the two lists intersect.
    set(&router, &admin, &account_path, &["claude-*", "embed-small"]).await;
    assert_eq!(chat(&client, &base, key_b, "claude-sonnet").await.0, 200);
    assert_eq!(
        chat(&client, &base, key_b, "gpt-4o").await,
        (403, Some("model_not_permitted".to_owned()))
    );
    assert_eq!(
        chat(&client, &base, key_a, "gpt-4o").await,
        (403, Some("model_not_permitted".to_owned()))
    );
    assert_eq!(
        chat(&client, &base, key_a, "claude-haiku").await,
        (403, Some("model_not_permitted".to_owned()))
    );
    assert_eq!(embed(&client, &base, key_a, "embed-small").await.0, 200);
    assert_eq!(listed(&client, &base, key_a).await, ["embed-small"]);

    // A stale If-Match is a conflict; the current ETag deletes.
    let (status, _, body) = send(&router, Method::DELETE, &key_path, &admin, "\"v9\"", None).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], "version_conflict");
    let (status, _, body) = send(&router, Method::DELETE, &key_path, &admin, "\"v1\"", None).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let (status, _, _) = send(&router, Method::GET, &key_path, &reader, "", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    // Deleting restores what the other lists allow.
    assert_eq!(chat(&client, &base, key_a, "claude-haiku").await.0, 200);
    remove(&router, &admin, &account_path).await;
    assert_eq!(chat(&client, &base, key_a, "gpt-4o").await.0, 200);
    assert_eq!(listed(&client, &base, key_a).await, all);

    // The team's list covers its service accounts' keys only.
    set(&router, &admin, &team_path, &["claude-haiku"]).await;
    assert_eq!(chat(&client, &base, team_key, "claude-haiku").await.0, 200);
    assert_eq!(
        chat(&client, &base, team_key, "claude-sonnet").await,
        (403, Some("model_not_permitted".to_owned()))
    );
    assert_eq!(listed(&client, &base, team_key).await, ["claude-haiku"]);
    assert_eq!(chat(&client, &base, key_b, "claude-sonnet").await.0, 200);
    remove(&router, &admin, &team_path).await;
    assert_eq!(chat(&client, &base, team_key, "claude-sonnet").await.0, 200);

    // A user's list covers every service account they own, and its keys.
    set(&router, &admin, &user_path, &["embed-*"]).await;
    for key in [key_a, key_b] {
        assert_eq!(
            chat(&client, &base, key, "gpt-4o").await,
            (403, Some("model_not_permitted".to_owned()))
        );
        assert_eq!(embed(&client, &base, key, "embed-small").await.0, 200);
        assert_eq!(listed(&client, &base, key).await, ["embed-small"]);
    }
    assert_eq!(chat(&client, &base, team_key, "gpt-4o").await.0, 200);

    // A batch line outside the lists is refused before anything is held.
    let line = json!({
        "custom_id": "a", "method": "POST", "url": "/v1/chat/completions",
        "body": {"model": "gpt-4o", "messages": [{"role": "user", "content": "hello"}],
                 "max_tokens": 10}
    })
    .to_string();
    let form = format!(
        "--b\r\nContent-Disposition: form-data; name=\"purpose\"\r\n\r\nbatch\r\n\
         --b\r\nContent-Disposition: form-data; name=\"file\"; filename=\"in.jsonl\"\r\n\r\n\
         {line}\r\n--b--\r\n"
    );
    let file: Value = client
        .post(format!("{base}/api/inference/v1/files"))
        .bearer_auth(key_b)
        .header("content-type", "multipart/form-data; boundary=b")
        .body(form)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(file["id"].is_string(), "{file}");
    let held_before: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM gateway.accounting_reservation
         WHERE organization_id = $1 AND batch_id IS NOT NULL",
    )
    .bind(org.0)
    .fetch_one(&pool)
    .await
    .unwrap();
    let response = client
        .post(format!("{base}/api/inference/v1/batches"))
        .bearer_auth(key_b)
        .header("idempotency-key", "model-access-batch")
        .json(
            &json!({"input_file_id": file["id"], "endpoint": "/v1/chat/completions",
                      "completion_window": "24h"}),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(response.status().as_u16(), 400);
    let refused: Value = response.json().await.unwrap();
    assert_eq!(refused["code"], "batch_validation_failed", "{refused}");
    assert_eq!(
        refused["errors"]["data"][0]["code"], "model_not_permitted",
        "{refused}"
    );
    let held_after: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM gateway.accounting_reservation
         WHERE organization_id = $1 AND batch_id IS NOT NULL",
    )
    .bind(org.0)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(held_after, held_before);

    // An empty list permits nothing.
    set(&router, &admin, &user_path, &[]).await;
    assert_eq!(
        embed(&client, &base, key_b, "embed-small").await,
        (403, Some("model_not_permitted".to_owned()))
    );
    assert!(listed(&client, &base, key_b).await.is_empty());

    // The organization's lists, and their audit trail.
    let (status, _, page) = send(&router, Method::GET, &base_path, &reader, "", None).await;
    assert_eq!(status, StatusCode::OK, "{page}");
    let items = page["items"].as_array().unwrap();
    assert_eq!(items.len(), 1, "{page}");
    assert_eq!(items[0]["scope_kind"], "user");
    assert_eq!(items[0]["aliases"], json!([]));
    let audits: Vec<(String, Option<Value>, Option<Value>)> = sqlx::query_as(
        "SELECT action, before_metadata, after_metadata FROM gateway.audit_event
         WHERE organization_id = $1 AND entity_type = 'model_access'
           AND outcome = 'succeeded'
         ORDER BY occurred_at, action",
    )
    .bind(org.0)
    .fetch_all(&pool)
    .await
    .unwrap();
    let actions: Vec<&str> = audits.iter().map(|(action, ..)| action.as_str()).collect();
    assert_eq!(
        actions,
        [
            "model_access.set",
            "model_access.set",
            "model_access.deleted",
            "model_access.deleted",
            "model_access.set",
            "model_access.deleted",
            "model_access.set",
            "model_access.set",
        ]
    );
    let (_, before, after) = &audits[0];
    assert!(before.is_none());
    assert_eq!(
        after.as_ref().unwrap()["model_aliases"],
        json!(["embed-*", "gpt-4o"])
    );
    let (_, before, after) = audits.last().unwrap();
    assert_eq!(
        before.as_ref().unwrap()["model_aliases"],
        json!(["embed-*"])
    );
    assert_eq!(after.as_ref().unwrap()["model_aliases"], json!([]));
    remove(&router, &admin, &user_path).await;
    assert_eq!(chat(&client, &base, key_b, "gpt-4o").await.0, 200);

    // A list goes with the key, or the team, it belongs to.
    let spare_team = seeded
        .identity
        .create_team(org, "spare")
        .await
        .unwrap()
        .id
        .0;
    set(
        &router,
        &admin,
        &format!("{base_path}/teams/{spare_team}"),
        &["gpt-4o"],
    )
    .await;
    let spare_key = seeded
        .identity
        .create_api_key(
            org,
            seeded.solo_account,
            &[ApiKeyScope::Inference],
            None,
            seeded.owner,
        )
        .await
        .unwrap()
        .id
        .0;
    set(
        &router,
        &admin,
        &format!("{base_path}/api-keys/{spare_key}"),
        &["gpt-4o"],
    )
    .await;
    let lists = |pool: PgPool| async move {
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM gateway.model_access WHERE organization_id = $1",
        )
        .bind(org.0)
        .fetch_one(&pool)
        .await
        .unwrap()
    };
    assert_eq!(lists(pool.clone()).await, 2);
    sqlx::query("DELETE FROM gateway.team WHERE id = $1")
        .bind(spare_team)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM gateway.api_key WHERE id = $1")
        .bind(spare_key)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(lists(pool.clone()).await, 0);
}
