#![allow(clippy::await_holding_lock)] // deliberate DB-guard serialization pattern in tests
//! Integration tests for the response cache admin API (D-045): RBAC,
//! validation, versioning, idempotency and audit of the policy; listing,
//! marking wrong and invalidating entries, which end (never delete) them and
//! clear their content; turning an alias off ending its entries in the same
//! commit; nothing crossing organizations. Through the real router.
//!
//! Run with `GATEWAY_TEST_DATABASE_URL` set; tests are skipped locally when it
//! is absent (matching the rest of the integration suite).

use std::{
    sync::{Mutex, MutexGuard, OnceLock},
    time::Duration as StdDuration,
};

use axum::{
    Router,
    body::Body,
    http::{HeaderMap, Method, StatusCode, header::COOKIE},
};
use gateway::{
    OrganizationId, UserAccountId,
    domain::{auth::AuthCrypto, identity::MembershipRole, keys::ApiKeyPepper},
    persistence::{AdminStore, AuthStore, IdentityStore, semantic_cache::SemanticCacheStore},
    transport::cache_admin::router,
};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use sqlx::{PgPool, postgres::PgPoolOptions};
use tower::ServiceExt;
use uuid::Uuid;

static DATABASE_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

fn database_guard() -> MutexGuard<'static, ()> {
    DATABASE_LOCK
        .get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

const SESSION_COOKIE: &str = "__Host-gateway_session";
const BROWSER_COOKIE: &str = "__Host-gateway_oidc_browser";
const TEST_PEPPER: &[u8] = b"cache-admin-integration-pepper";
const HMAC_KEY: &[u8] = b"cache-admin-integration-hmac-k0032";

fn test_database_url() -> Option<String> {
    match std::env::var("GATEWAY_TEST_DATABASE_URL") {
        Ok(value) => Some(value),
        Err(_)
            if std::env::var_os("CI").is_some() || std::env::var_os("GITHUB_ACTIONS").is_some() =>
        {
            panic!("GATEWAY_TEST_DATABASE_URL must be set in CI")
        }
        Err(_) => None,
    }
}

struct Harness {
    pool: PgPool,
    identity: IdentityStore,
    crypto: AuthCrypto,
    router: Router,
}

struct Response {
    status: StatusCode,
    headers: HeaderMap,
    body: String,
}

impl Response {
    fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap_or(Value::Null)
    }
}

impl Harness {
    async fn new(database_url: &str) -> Self {
        let pool = PgPoolOptions::new()
            .max_connections(8)
            .acquire_timeout(StdDuration::from_secs(5))
            .connect(database_url)
            .await
            .unwrap_or_else(|error| panic!("GATEWAY_TEST_DATABASE_URL is unreachable: {error}"));
        gateway::persistence::migrations::run(&pool)
            .await
            .unwrap_or_else(|error| panic!("configured test database migration failed: {error}"));
        let identity =
            IdentityStore::new(pool.clone(), ApiKeyPepper::from_bytes(TEST_PEPPER).unwrap());
        let crypto = AuthCrypto::new(HMAC_KEY, &[41_u8; 32]).unwrap();
        let router = router(
            AuthStore::new(pool.clone()),
            AdminStore::new(pool.clone()),
            Some(crypto.clone()),
            SemanticCacheStore::new(pool.clone()),
        );
        Self {
            pool,
            identity,
            crypto,
            router,
        }
    }

    async fn org(&self, slug: &str) -> OrganizationId {
        let suffix = Uuid::new_v4().simple().to_string();
        self.identity
            .create_organization(&format!("{slug}-{suffix}"), slug)
            .await
            .unwrap()
            .id
    }

    /// A user with one admin role binding: org-wide, or `team_admin` of a
    /// new team when `role` is `team_admin`.
    async fn user(&self, org: OrganizationId, role: &str) -> UserAccountId {
        let user = self
            .identity
            .create_user(org, None, None, None, Some(role))
            .await
            .unwrap()
            .id;
        self.identity
            .add_organization_membership(org, user, MembershipRole::Member)
            .await
            .unwrap();
        let team = if role == "team_admin" {
            let team = self.identity.create_team(org, "team").await.unwrap().id;
            self.identity
                .add_team_membership(org, team, user, MembershipRole::Admin)
                .await
                .unwrap();
            Some(team.0)
        } else {
            None
        };
        sqlx::query(
            "INSERT INTO gateway.admin_role_binding (id, organization_id, user_id, team_id, role, enabled)
             VALUES ($1, $2, $3, $4, $5, true)",
        )
        .bind(Uuid::new_v4())
        .bind(org.0)
        .bind(user.0)
        .bind(team)
        .bind(role)
        .execute(&self.pool)
        .await
        .unwrap();
        user
    }

    async fn session(&self, user: UserAccountId) -> String {
        let browser = self.crypto.opaque_token().as_str().to_owned();
        let session = self
            .crypto
            .new_session(user, &browser, StdDuration::from_secs(3600));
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
        .execute(&self.pool)
        .await
        .unwrap();
        format!(
            "{SESSION_COOKIE}={}; {BROWSER_COOKIE}={browser}",
            session.token
        )
    }

    async fn as_role(&self, org: OrganizationId, role: &str) -> String {
        let user = self.user(org, role).await;
        self.session(user).await
    }

    async fn send(
        &self,
        method: Method,
        uri: &str,
        cookie: &str,
        headers: &[(&str, &str)],
        body: Option<Value>,
    ) -> Response {
        let mut builder = axum::http::Request::builder()
            .method(method)
            .uri(uri)
            .header(COOKIE, cookie);
        for (name, value) in headers {
            builder = builder.header(*name, *value);
        }
        if body.is_some() {
            builder = builder.header("content-type", "application/json");
        }
        let response = self
            .router
            .clone()
            .oneshot(
                builder
                    .body(body.map_or_else(Body::empty, |body| Body::from(body.to_string())))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let headers = response.headers().clone();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        Response {
            status,
            headers,
            body: String::from_utf8(bytes.to_vec()).unwrap(),
        }
    }

    async fn put_policy(
        &self,
        org: OrganizationId,
        cookie: &str,
        key: &str,
        if_match: &str,
        body: Value,
    ) -> Response {
        self.send(
            Method::PUT,
            &policy_uri(org),
            cookie,
            &[("idempotency-key", key), ("if-match", if_match)],
            Some(body),
        )
        .await
    }

    async fn audit_actions(&self, org: OrganizationId, entity_type: &str) -> Vec<(String, String)> {
        sqlx::query_as(
            "SELECT action, outcome FROM gateway.audit_event
             WHERE organization_id = $1 AND entity_type = $2 ORDER BY occurred_at, id",
        )
        .bind(org.0)
        .bind(entity_type)
        .fetch_all(&self.pool)
        .await
        .unwrap()
    }
}

fn policy_uri(org: OrganizationId) -> String {
    format!("/api/admin/v1/organizations/{}/cache-policy", org.0)
}

fn entries_uri(org: OrganizationId, query: &str) -> String {
    format!("/api/admin/v1/organizations/{}/cache-entries{query}", org.0)
}

/// A live entry of `alias`, as a data plane writes one.
async fn entry(pool: &PgPool, org: OrganizationId, alias: &str) -> Uuid {
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO gateway.semantic_cache_entry
             (id, organization_id, alias, release_id, partition, exact_key, prefix_key,
              sealed_content, key_id, sealed_key, content_bytes, source_request_id, expires_at)
         VALUES ($1, $2, $3, $4, 'org', $5, $5, '\\x00'::bytea, 'k1', '\\x00'::bytea, 1, $6,
                 now() + interval '1 hour')",
    )
    .bind(id)
    .bind(org.0)
    .bind(alias)
    .bind(Uuid::new_v4())
    .bind(Uuid::new_v4().as_bytes().repeat(2))
    .bind(Uuid::new_v4())
    .execute(pool)
    .await
    .unwrap();
    id
}

/// The entry's end, and whether its content was cleared.
async fn ended(pool: &PgPool, id: Uuid) -> (Option<String>, bool) {
    sqlx::query_as(
        "SELECT deleted_reason, sealed_content IS NULL AND sealed_key IS NULL
         FROM gateway.semantic_cache_entry WHERE id = $1",
    )
    .bind(id)
    .fetch_one(pool)
    .await
    .unwrap()
}

fn two_aliases() -> Value {
    json!({
        "enabled": true,
        "embedding_alias": "embed",
        "aliases": [
            {"alias": "chat", "mode": "semantic", "similarity_threshold": 0.9},
            {"alias": "support", "scope": "service_account", "ttl_seconds": 600}
        ]
    })
}

#[tokio::test]
async fn admins_set_the_cache_policy() {
    let _guard = database_guard();
    let Some(url) = test_database_url() else {
        return;
    };
    let harness = Harness::new(&url).await;
    let org = harness.org("cache-policy").await;
    let admin = harness.as_role(org, "organization_admin").await;
    let reader = harness.as_role(org, "read_only_member").await;

    // Unset: off, nothing cached, no ETag.
    let response = harness
        .send(Method::GET, &policy_uri(org), &reader, &[], None)
        .await;
    assert_eq!(response.status, StatusCode::OK, "{}", response.body);
    let policy = response.json();
    assert_eq!(policy["enabled"], false);
    assert_eq!(policy["aliases"], json!([]));
    assert_eq!(policy["version"], 0);
    assert!(response.headers.get("etag").is_none());
    assert_eq!(response.headers["cache-control"], "no-store");

    let response = harness
        .put_policy(org, &reader, "reader", "*", two_aliases())
        .await;
    assert_eq!(response.status, StatusCode::FORBIDDEN);
    let response = harness
        .send(
            Method::PUT,
            &policy_uri(org),
            &admin,
            &[("idempotency-key", "no-if-match")],
            Some(two_aliases()),
        )
        .await;
    assert_eq!(response.status, StatusCode::PRECONDITION_REQUIRED);

    let created = harness
        .put_policy(org, &admin, "set-1", "*", two_aliases())
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    assert_eq!(created.headers["etag"], "\"v1\"");
    let policy = created.json();
    assert_eq!(policy["enabled"], true);
    // Sorted, with defaults filled in.
    assert_eq!(policy["aliases"][0]["alias"], "chat");
    assert_eq!(policy["aliases"][0]["ttl_seconds"], 86400);
    assert_eq!(policy["aliases"][0]["scope"], "organization");
    assert_eq!(policy["aliases"][1]["mode"], "exact");
    let replayed = harness
        .put_policy(org, &admin, "set-1", "*", two_aliases())
        .await;
    assert_eq!(replayed.status, StatusCode::OK);
    assert_eq!(replayed.json(), created.json());

    for (body, code) in [
        (
            json!({"enabled": true, "aliases": [{"alias": "chat", "mode": "semantic"}]}),
            "invalid_cache_policy",
        ),
        (
            json!({"enabled": true, "embedding_alias": "embed",
                   "aliases": [{"alias": "chat", "mode": "semantic", "similarity_threshold": 0.5}]}),
            "invalid_cache_policy",
        ),
        (
            json!({"enabled": true, "aliases": [{"alias": "chat", "ttl_seconds": 10}]}),
            "invalid_cache_policy",
        ),
        (
            json!({"enabled": true, "aliases": [{"alias": "chat"}, {"alias": "chat"}]}),
            "invalid_cache_policy",
        ),
        (
            json!({"enabled": true, "aliases": [{"alias": "chat", "scope": "everyone"}]}),
            "request_body_unprocessable",
        ),
        (
            json!({"enabled": true, "share": true}),
            "request_body_unprocessable",
        ),
    ] {
        let response = harness.put_policy(org, &admin, "bad", "*", body).await;
        assert_eq!(
            response.status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{}",
            response.body
        );
        assert_eq!(response.json()["code"], code, "{}", response.body);
    }
    let stale = harness
        .put_policy(org, &admin, "set-2", "\"v7\"", json!({"enabled": false}))
        .await;
    assert_eq!(stale.status, StatusCode::CONFLICT, "{}", stale.body);
    assert_eq!(stale.json()["code"], "version_conflict");

    // A team binding cannot read an organization-wide policy.
    let team_admin = harness.as_role(org, "team_admin").await;
    let response = harness
        .send(Method::GET, &policy_uri(org), &team_admin, &[], None)
        .await;
    assert_eq!(response.status, StatusCode::FORBIDDEN);

    assert_eq!(
        harness.audit_actions(org, "cache_policy").await,
        [
            ("cache_policy.set".to_owned(), "denied".to_owned()),
            ("cache_policy.set".to_owned(), "succeeded".to_owned()),
        ]
    );
}

#[tokio::test]
async fn entries_end_and_are_never_deleted() {
    let _guard = database_guard();
    let Some(url) = test_database_url() else {
        return;
    };
    let harness = Harness::new(&url).await;
    let org = harness.org("cache-entries").await;
    let other = harness.org("cache-entries-other").await;
    let admin = harness.as_role(org, "organization_admin").await;
    let reader = harness.as_role(org, "read_only_member").await;
    let stranger = harness.as_role(other, "organization_admin").await;
    let created = harness
        .put_policy(org, &admin, "set", "*", two_aliases())
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);

    let wrong = entry(&harness.pool, org, "chat").await;
    let chat = entry(&harness.pool, org, "chat").await;
    let support = entry(&harness.pool, org, "support").await;
    let foreign = entry(&harness.pool, other, "chat").await;

    // Listed newest first, without content, with each alias's totals.
    let response = harness
        .send(
            Method::GET,
            &entries_uri(org, "?page_size=2"),
            &reader,
            &[],
            None,
        )
        .await;
    assert_eq!(response.status, StatusCode::OK, "{}", response.body);
    let page = response.json();
    assert_eq!(page["items"].as_array().unwrap().len(), 2);
    assert_eq!(page["items"][0]["id"], json!(support));
    assert!(page["items"][0].get("sealed_content").is_none());
    assert_eq!(page["aliases"].as_array().unwrap().len(), 2);
    let next = page["next_before"].as_str().unwrap().to_owned();
    let response = harness
        .send(
            Method::GET,
            &entries_uri(org, &format!("?page_size=2&before={next}")),
            &reader,
            &[],
            None,
        )
        .await;
    let page = response.json();
    assert_eq!(page["items"].as_array().unwrap().len(), 1);
    assert_eq!(page["items"][0]["id"], json!(wrong));
    assert_eq!(page["next_before"], Value::Null);
    let response = harness
        .send(
            Method::GET,
            &entries_uri(org, "?page_size=0"),
            &reader,
            &[],
            None,
        )
        .await;
    assert_eq!(response.status, StatusCode::BAD_REQUEST);

    // Marking wrong needs tracing_write and an idempotency key, and ends the
    // entry: its row stays, its content goes.
    let entry_uri = |id: Uuid| format!("/api/admin/v1/organizations/{}/cache-entries/{id}", org.0);
    let response = harness
        .send(
            Method::DELETE,
            &entry_uri(wrong),
            &reader,
            &[("idempotency-key", "r")],
            None,
        )
        .await;
    assert_eq!(response.status, StatusCode::FORBIDDEN);
    let response = harness
        .send(Method::DELETE, &entry_uri(wrong), &admin, &[], None)
        .await;
    assert_eq!(
        response.status,
        StatusCode::BAD_REQUEST,
        "{}",
        response.body
    );
    let response = harness
        .send(
            Method::DELETE,
            &entry_uri(wrong),
            &admin,
            &[("idempotency-key", "w1")],
            None,
        )
        .await;
    assert_eq!(response.status, StatusCode::OK, "{}", response.body);
    assert_eq!(response.json()["invalidated"], 1);
    assert_eq!(
        ended(&harness.pool, wrong).await,
        (Some("marked_wrong".to_owned()), true)
    );
    let again = harness
        .send(
            Method::DELETE,
            &entry_uri(wrong),
            &admin,
            &[("idempotency-key", "w2")],
            None,
        )
        .await;
    assert_eq!(again.json()["invalidated"], 0);
    // Another organization's entry is not found, and stays live.
    let response = harness
        .send(
            Method::DELETE,
            &entry_uri(foreign),
            &admin,
            &[("idempotency-key", "f")],
            None,
        )
        .await;
    assert_eq!(response.status, StatusCode::NOT_FOUND);
    let response = harness
        .send(Method::GET, &entries_uri(other, ""), &admin, &[], None)
        .await;
    assert_eq!(response.status, StatusCode::FORBIDDEN);
    let response = harness
        .send(Method::GET, &entries_uri(other, ""), &stranger, &[], None)
        .await;
    assert_eq!(response.json()["items"][0]["id"], json!(foreign));
    assert_eq!(ended(&harness.pool, foreign).await, (None, false));

    // Removing an alias from the policy ends its entries in the same commit.
    let response = harness
        .put_policy(
            org,
            &admin,
            "drop-support",
            "\"v1\"",
            json!({"enabled": true, "embedding_alias": "embed",
                   "aliases": [{"alias": "chat", "mode": "semantic"}]}),
        )
        .await;
    assert_eq!(response.status, StatusCode::OK, "{}", response.body);
    assert_eq!(
        ended(&harness.pool, support).await,
        (Some("policy".to_owned()), true)
    );
    assert_eq!(ended(&harness.pool, chat).await, (None, false));

    // Invalidating ends what is left.
    let invalidations = format!("/api/admin/v1/organizations/{}/cache-invalidations", org.0);
    let response = harness
        .send(
            Method::POST,
            &invalidations,
            &admin,
            &[("idempotency-key", "all")],
            Some(json!({})),
        )
        .await;
    assert_eq!(response.status, StatusCode::OK, "{}", response.body);
    assert_eq!(response.json()["invalidated"], 1);
    assert_eq!(
        ended(&harness.pool, chat).await,
        (Some("invalidated".to_owned()), true)
    );
    let replay = harness
        .send(
            Method::POST,
            &invalidations,
            &admin,
            &[("idempotency-key", "all")],
            Some(json!({})),
        )
        .await;
    assert_eq!(replay.json(), response.json());

    // Ended entries are listed only when asked for; none was deleted.
    let response = harness
        .send(Method::GET, &entries_uri(org, ""), &reader, &[], None)
        .await;
    assert_eq!(response.json()["items"], json!([]));
    let response = harness
        .send(
            Method::GET,
            &entries_uri(org, "?include_deleted=true"),
            &reader,
            &[],
            None,
        )
        .await;
    assert_eq!(response.json()["items"].as_array().unwrap().len(), 3);
    assert_eq!(
        harness.audit_actions(org, "cache_entries").await,
        [
            ("cache_entry.delete".to_owned(), "denied".to_owned()),
            // Marked wrong, then again (already ended); the other
            // organization's entry was not found, which is not audited.
            ("cache_entry.delete".to_owned(), "succeeded".to_owned()),
            ("cache_entry.delete".to_owned(), "succeeded".to_owned()),
            ("cache.invalidate".to_owned(), "succeeded".to_owned()),
        ]
    );
}
