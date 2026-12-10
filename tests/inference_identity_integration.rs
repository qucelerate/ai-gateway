//! Zero-inference HTTP identity proof using the real least-privilege key verifier.
use axum::{Router, routing::post};
use gateway::{
    ApiKeyPepper, AppConfig, GatewayCommand, IdentityStore,
    domain::identity::{
        ApiKeyScope, CreatedApiKey, MembershipRole, OrganizationId, ServiceAccountId, UserAccountId,
    },
};
use serde_json::Value;
use sqlx::{PgPool, postgres::PgPoolOptions};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use uuid::Uuid;
const PEPPER: &str = "identity-test-pepper-00000000000000";
const PATH: &str = "/api/inference/v1/identity";
fn urls() -> Option<(String, String)> {
    let app = std::env::var("GATEWAY_TEST_DATABASE_URL").ok();
    let data = std::env::var("GATEWAY_TEST_DATA_PLANE_DATABASE_URL").ok();
    if std::env::var("GATEWAY_KEY_IDENTITY_TEST").ok().as_deref() == Some("owned-v1") {
        for (raw, user) in [
            (app.as_deref(), "control_recovery_app"),
            (data.as_deref(), "gateway_identity_data"),
        ] {
            let url = reqwest::Url::parse(raw.expect("owned URL required")).unwrap();
            assert_eq!(url.scheme(), "postgresql");
            assert_eq!(url.host_str(), Some("127.0.0.1"));
            assert_eq!(url.port(), Some(55461));
            assert_eq!(url.path(), "/gateway_key_identity_test");
            assert_eq!(url.username(), user);
            assert!(url.query().is_none() && url.fragment().is_none());
        }
        return Some((app.unwrap(), data.unwrap()));
    }
    if std::env::var_os("CI").is_some() || std::env::var_os("GITHUB_ACTIONS").is_some() {
        return Some((
            app.expect("CI app URL required"),
            data.expect("CI data URL required"),
        ));
    }
    None
}
struct Owner {
    org: OrganizationId,
    account: ServiceAccountId,
    user: UserAccountId,
    key: CreatedApiKey,
}
async fn seed(pool: &PgPool, scopes: &[ApiKeyScope]) -> Owner {
    let store = IdentityStore::new(
        pool.clone(),
        ApiKeyPepper::from_bytes(PEPPER.as_bytes()).unwrap(),
    );
    let org = store
        .create_organization(
            &format!("identity-{}", Uuid::new_v4().simple()),
            "Private organization name",
        )
        .await
        .unwrap()
        .id;
    let user = store
        .create_user(
            org,
            None,
            None,
            Some("private-owner@example.test"),
            Some("Private owner"),
        )
        .await
        .unwrap()
        .id;
    store
        .add_organization_membership(org, user, MembershipRole::Owner)
        .await
        .unwrap();
    let account = store
        .create_service_account(org, user, None, "Private account")
        .await
        .unwrap()
        .id;
    let key = store
        .create_api_key(org, account, scopes, None, user)
        .await
        .unwrap();
    Owner {
        org,
        account,
        user,
        key,
    }
}
async fn serve(app: Router) -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://{address}"), task)
}
async fn endpoint(
    data_url: &str,
    issuer: bool,
    provider: &str,
) -> (String, tokio::task::JoinHandle<()>) {
    let config = AppConfig::from_lookup(GatewayCommand::Run, &|name| match name {
        "DATABASE_URL" => Some(data_url.into()),
        "GATEWAY_PROFILE" => Some("data-plane".into()),
        "API_KEY_PEPPER" => Some(PEPPER.into()),
        "GATEWAY_IDENTITY_ISSUER" if issuer => Some("gateway-private-test".into()),
        "OPENAI_API_KEY" => Some("private-provider-test-key-never-called".into()),
        "OPENAI_BASE_URL" => Some(format!("{provider}/v1")),
        _ => None,
    })
    .unwrap();
    let state = gateway::application::connect(&config).await.unwrap();
    serve(gateway::transport::data_plane_router(state)).await
}
async fn get(
    client: &reqwest::Client,
    base: &str,
    bearer: Option<&str>,
    suffix: &str,
) -> (u16, Value) {
    let mut request = client.get(format!("{base}{PATH}{suffix}"));
    if let Some(key) = bearer {
        request = request.bearer_auth(key);
    }
    let response = request.send().await.unwrap();
    let status = response.status().as_u16();
    assert_eq!(response.headers()["cache-control"], "no-store");
    let content_type = response.headers()["content-type"].to_str().unwrap();
    assert_eq!(
        content_type,
        if status >= 400 {
            "application/problem+json"
        } else {
            "application/json"
        }
    );
    let text = response.text().await.unwrap();
    assert!(
        !text.contains("private-owner@example.test")
            && !text.contains("Private owner")
            && !text.contains("Private organization")
            && !text.contains("private-provider-test-key")
    );
    if let Some(key) = bearer {
        assert!(!text.contains(key));
    }
    (status, serde_json::from_str(&text).unwrap())
}
/// Validate real authenticated scope responses against source and both mirrors.
fn assert_scope_schema(body: &Value) {
    for raw in [
        include_str!("../openapi/inference-v1.source.json"),
        include_str!("../openapi/inference-v1.json"),
        include_str!("../apps/docs/public/openapi/inference-v1.json"),
    ] {
        let document: Value = serde_json::from_str(raw).unwrap();
        let schema =
            &document["components"]["schemas"]["InferenceKeyIdentity"]["properties"]["scopes"];
        let scopes = body["scopes"].as_array().unwrap();
        assert!(scopes.len() <= schema["maxItems"].as_u64().unwrap() as usize);
        let allowed = schema["items"]["enum"].as_array().unwrap();
        for scope in scopes {
            assert!(
                allowed.contains(scope),
                "authenticated scope missing from identity schema"
            );
        }
    }
}

#[tokio::test]
async fn verified_key_identity_is_isolated_zero_inference_metadata() {
    let Some((app_url, data_url)) = urls() else {
        return;
    };
    let pool = PgPoolOptions::new()
        .max_connections(4)
        .connect(&app_url)
        .await
        .unwrap();
    if std::env::var("GATEWAY_KEY_IDENTITY_TEST").ok().as_deref() == Some("owned-v1") {
        sqlx::query("CREATE SCHEMA IF NOT EXISTS gateway")
            .execute(&pool)
            .await
            .unwrap();
    }
    gateway::persistence::migrations::run(&pool).await.unwrap();
    if std::env::var("GATEWAY_KEY_IDENTITY_TEST").ok().as_deref() == Some("owned-v1") {
        sqlx::query("GRANT gateway_data_plane TO gateway_identity_data")
            .execute(&pool)
            .await
            .unwrap();
    }
    let data_pool = PgPoolOptions::new()
        .max_connections(2)
        .connect(&data_url)
        .await
        .unwrap();
    assert!(
        sqlx::query("SELECT * FROM gateway.session")
            .execute(&data_pool)
            .await
            .is_err()
    );
    let owner = seed(
        &pool,
        &[
            ApiKeyScope::Inference,
            ApiKeyScope::Embeddings,
            ApiKeyScope::CatalogRead,
            ApiKeyScope::AdminRead,
            ApiKeyScope::Mcp,
        ],
    )
    .await;
    let inference_mcp = seed(&pool, &[ApiKeyScope::Inference, ApiKeyScope::Mcp]).await;
    let other = seed(&pool, &[ApiKeyScope::Inference]).await;
    let narrow = seed(&pool, &[ApiKeyScope::CatalogRead]).await;
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = calls.clone();
    let (provider, provider_task) = serve(Router::new().route(
        "/v1/chat/completions",
        post(move || {
            let seen = seen.clone();
            async move {
                seen.fetch_add(1, Ordering::SeqCst);
                "unexpected provider call"
            }
        }),
    ))
    .await;
    let (base, task) = endpoint(&data_url, true, &provider).await;
    let (missing, missing_task) = endpoint(&data_url, false, &provider).await;
    let client = gateway::tls::http_client_builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    for key in [
        None,
        Some("gw_invalid"),
        Some("gwa_agent-not-an-api-key"),
        Some("gwb_browser-not-an-api-key"),
    ] {
        assert_eq!(get(&client, &base, key, "").await.0, 401);
    }
    assert_eq!(
        get(&client, &base, Some(&narrow.key.bearer), "").await.0,
        403
    );
    let (status, body) = get(&client, &base, Some(&owner.key.bearer), "").await;
    assert_eq!(status, 200);
    assert_eq!(
        body,
        serde_json::json!({"organization_id":owner.org,"service_account_id":owner.account,"api_key_id":owner.key.id,"scopes":["admin-read","catalog-read","embeddings","inference","mcp"],"deployment_issuer":"gateway-private-test"})
    );
    assert_scope_schema(&body);
    let (status, mcp_body) = get(&client, &base, Some(&inference_mcp.key.bearer), "").await;
    assert_eq!(status, 200);
    assert_eq!(mcp_body["scopes"], serde_json::json!(["inference", "mcp"]));
    assert_eq!(
        mcp_body["api_key_id"],
        serde_json::to_value(inference_mcp.key.id).unwrap()
    );
    assert_scope_schema(&mcp_body);
    let (_, body) = get(&client, &base, Some(&other.key.bearer), "").await;
    assert_eq!(
        body["organization_id"],
        serde_json::to_value(other.org).unwrap()
    );
    assert_ne!(
        body["organization_id"],
        serde_json::to_value(owner.org).unwrap()
    );
    assert_eq!(
        get(
            &client,
            &base,
            Some(&owner.key.bearer),
            &format!("?organization_id={}", other.org.0)
        )
        .await
        .0,
        400
    );
    assert_eq!(
        get(
            &client,
            &base,
            Some(&owner.key.bearer),
            "?service_account_id=private"
        )
        .await
        .0,
        400
    );
    let (missing_status, missing_body) = get(&client, &missing, Some(&owner.key.bearer), "").await;
    assert_eq!(missing_status, 503);
    assert_eq!(missing_body["code"], "identity_unavailable");
    assert_eq!(get(&client, &missing, None, "").await.0, 401);
    // Unconfigured identity metadata must not disable the existing inference route.
    let incomplete = client
        .post(format!("{missing}/api/inference/v1/chat/completions"))
        .bearer_auth(&owner.key.bearer)
        .json(&serde_json::json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(incomplete.status().as_u16(), 400);
    let store = IdentityStore::new(
        pool.clone(),
        ApiKeyPepper::from_bytes(PEPPER.as_bytes()).unwrap(),
    );
    let successor = store
        .rotate_api_key(owner.org, owner.key.id, owner.user)
        .await
        .unwrap();
    let (status, rotated) = get(&client, &base, Some(&successor.bearer), "").await;
    assert_eq!(status, 200);
    assert_eq!(
        rotated["organization_id"],
        serde_json::to_value(owner.org).unwrap()
    );
    assert_eq!(
        rotated["service_account_id"],
        serde_json::to_value(owner.account).unwrap()
    );
    assert_eq!(
        rotated["api_key_id"],
        serde_json::to_value(successor.id).unwrap()
    );
    assert_ne!(successor.id, owner.key.id);
    assert_eq!(
        get(&client, &base, Some(&owner.key.bearer), "").await.0,
        200
    );
    for column in ["revoked_at", "disabled_at", "expires_at"] {
        let sql = match column {
            "revoked_at" => {
                "UPDATE gateway.api_key SET status='revoked',revoked_at=NOW() WHERE id=$1"
            }
            "disabled_at" => {
                "UPDATE gateway.api_key SET status='disabled',disabled_at=NOW() WHERE id=$1"
            }
            _ => "UPDATE gateway.api_key SET expires_at=NOW()-INTERVAL '1 day' WHERE id=$1",
        };
        sqlx::query(sql)
            .bind(owner.key.id.0)
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(
            get(&client, &base, Some(&owner.key.bearer), "").await.0,
            401
        );
        sqlx::query("UPDATE gateway.api_key SET status='active',revoked_at=NULL,disabled_at=NULL,expires_at=NULL WHERE id=$1").bind(owner.key.id.0).execute(&pool).await.unwrap();
    }
    sqlx::query("UPDATE gateway.service_account SET enabled=false WHERE id=$1")
        .bind(owner.account.0)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        get(&client, &base, Some(&owner.key.bearer), "").await.0,
        401
    );
    sqlx::query("UPDATE gateway.service_account SET enabled=true WHERE id=$1")
        .bind(owner.account.0)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE gateway.user_account SET enabled=false WHERE id=$1")
        .bind(owner.user.0)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        get(&client, &base, Some(&owner.key.bearer), "").await.0,
        401
    );
    sqlx::query("UPDATE gateway.user_account SET enabled=true WHERE id=$1")
        .bind(owner.user.0)
        .execute(&pool)
        .await
        .unwrap();
    let reservations: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM gateway.accounting_reservation WHERE organization_id=$1",
    )
    .bind(owner.org.0)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(reservations, 0);
    let traces: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM gateway.inference_trace WHERE organization_id=$1")
            .bind(owner.org.0)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(traces, 0);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    task.abort();
    missing_task.abort();
    provider_task.abort();
    data_pool.close().await;
    pool.close().await;
}
