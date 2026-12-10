//! Response caching end to end (D-045, Phase 16): a data plane serving chat
//! against a fake OpenAI, with the organization's cache policy set. An exact
//! or semantic hit calls no provider, is admitted against budgets and rate
//! limits as the request would be, and settles at zero with its hit
//! recorded; scopes never cross organizations or service accounts; turning
//! the cache off ends its entries at once; streams replay. No real model is
//! called: the provider and its embeddings are fakes.
//!
//! Needs `GATEWAY_TEST_DATABASE_URL` and `GATEWAY_TEST_DATA_PLANE_DATABASE_URL`
//! (as `data_plane_integration` does): the data plane role's grants are part
//! of what is tested.

use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use axum::{Json, Router, body::Body, extract::State, response::Response, routing::post};
use gateway::{
    ApiKeyPepper, AppConfig, CatalogManifest, CatalogStore, GatewayCommand, IdentityStore,
    OrganizationId, UserAccountId,
    domain::{
        identity::{ApiKeyScope, MembershipRole, ServiceAccountId},
        semantic_cache::CachePolicyInput,
    },
    persistence::semantic_cache::{DeletedReason, SemanticCacheStore},
};
use serde_json::{Value, json};
use sqlx::{PgPool, postgres::PgPoolOptions};
use uuid::Uuid;

const PEPPER: &str = "semantic-cache-test-pepper-000000000";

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

/// What the fake provider was asked.
#[derive(Clone, Default)]
struct Calls {
    chat: Arc<AtomicUsize>,
    embeddings: Arc<AtomicUsize>,
}

impl Calls {
    fn chat(&self) -> usize {
        self.chat.load(Ordering::SeqCst)
    }
    fn embeddings(&self) -> usize {
        self.embeddings.load(Ordering::SeqCst)
    }
}

/// OpenAI chat, plain or streamed: each answer names its call, so a replay
/// is told apart from a fresh answer.
async fn chat(State(calls): State<Calls>, Json(body): Json<Value>) -> Response {
    let call = calls.chat.fetch_add(1, Ordering::SeqCst) + 1;
    let text = format!("answer {call}");
    let usage = json!({"prompt_tokens": 11, "completion_tokens": 13});
    if body["stream"] == true {
        let chunk = |value: Value| format!("data: {value}\n\n");
        let events = [
            chunk(json!({"id": "c", "model": "m", "choices": [
                {"index": 0, "delta": {"content": text}, "finish_reason": null}]})),
            chunk(json!({"id": "c", "model": "m", "choices": [
                {"index": 0, "delta": {}, "finish_reason": "stop"}]})),
            chunk(json!({"id": "c", "model": "m", "choices": [], "usage": usage})),
            "data: [DONE]\n\n".to_owned(),
        ]
        .concat();
        return Response::builder()
            .header("content-type", "text/event-stream")
            .body(Body::from(events))
            .unwrap();
    }
    Response::builder()
        .header("content-type", "application/json")
        .body(Body::from(
            json!({
                "id": "c", "model": "m",
                "choices": [{"index": 0, "message": {"role": "assistant", "content": text},
                             "finish_reason": "stop"}],
                "usage": usage,
            })
            .to_string(),
        ))
        .unwrap()
}

/// OpenAI embeddings, by meaning as far as these tests need: two phrasings
/// of one question are close (cosine 0.99), anything else is orthogonal.
async fn embeddings(State(calls): State<Calls>, Json(body): Json<Value>) -> Response {
    calls.embeddings.fetch_add(1, Ordering::SeqCst);
    let inputs: Vec<String> = match &body["input"] {
        Value::String(text) => vec![text.clone()],
        Value::Array(items) => items
            .iter()
            .map(|item| item.as_str().unwrap_or_default().to_owned())
            .collect(),
        _ => Vec::new(),
    };
    let vector = |text: &str| {
        let text = text.to_lowercase();
        if text.contains("capital of france") {
            json!([1.0, 0.0, 0.0])
        } else if text.contains("france's capital") {
            json!([0.99, 0.141, 0.0])
        } else {
            json!([0.0, 0.0, 1.0])
        }
    };
    Response::builder()
        .header("content-type", "application/json")
        .body(Body::from(
            json!({
                "object": "list", "model": body["model"],
                "data": inputs.iter().enumerate().map(|(index, text)| json!({
                    "object": "embedding", "index": index, "embedding": vector(text)
                })).collect::<Vec<_>>(),
                "usage": {"prompt_tokens": 4, "total_tokens": 4},
            })
            .to_string(),
        ))
        .unwrap()
}

async fn serve(app: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{address}")
}

/// `chat` and `chat-sa` route chat (plain and streamed) to one OpenAI
/// deployment; `embed` routes embeddings.
fn manifest() -> CatalogManifest {
    let capability = |operation: &str| {
        json!({"operation": operation, "max_input_bytes": 65536, "max_output_tokens": 64,
               "max_tokens_per_byte": 1, "tokenizer": "configured",
               "reservation_ttl_seconds": 60, "chat_input_count_mode": "unsupported"})
    };
    let price = |deployment: &str, operation: &str| {
        json!({"deployment": deployment, "operation": operation, "input_minor_per_token": 3,
               "output_minor_per_token": 5, "cached_input_minor_per_token": 0,
               "reasoning_minor_per_token": 0, "other_minor_per_token": 0, "currency": "USD",
               "source": "semantic-cache-test", "source_version": "v1", "confidence": "known"})
    };
    let mut routes = Vec::new();
    for alias in ["chat", "chat-sa"] {
        for operation in ["chat", "chat_stream"] {
            routes.push(json!({"alias": alias, "operation": operation, "deployment": "gpt-chat"}));
        }
    }
    routes.push(json!({"alias": "embed", "operation": "embeddings", "deployment": "gpt-embed"}));
    serde_json::from_value(json!({
        "release": {"version": "semantic-cache-1"},
        "providers": [{"adapter_instance_key": "openai-main", "family": "openai"}],
        "deployments": [
            {"name": "gpt-chat", "model": "gpt-test", "location": null,
             "adapter_instance_key": "openai-main",
             "capabilities": [capability("chat"), capability("chat_stream")]},
            {"name": "gpt-embed", "model": "embed-test", "location": null,
             "adapter_instance_key": "openai-main", "capabilities": [capability("embeddings")]}
        ],
        "prices": [
            price("gpt-chat", "chat"),
            price("gpt-chat", "chat_stream"),
            price("gpt-embed", "embeddings")
        ],
        "routes": routes
    }))
    .unwrap()
}

struct Org {
    id: OrganizationId,
    owner: UserAccountId,
    identity: IdentityStore,
}

impl Org {
    /// A new service account's inference key.
    async fn key(&self) -> (ServiceAccountId, String) {
        let account = self
            .identity
            .create_service_account(self.id, self.owner, None, "cache")
            .await
            .unwrap()
            .id;
        let bearer = self
            .identity
            .create_api_key(
                self.id,
                account,
                &[ApiKeyScope::Inference, ApiKeyScope::Embeddings],
                None,
                self.owner,
            )
            .await
            .unwrap()
            .bearer;
        (account, bearer)
    }
}

/// An organization with an ample budget, `requests_per_minute`, the catalog
/// and `policy` as its cache policy.
async fn organization(pool: &PgPool, requests_per_minute: i32, policy: Value) -> Org {
    let identity = IdentityStore::new(
        pool.clone(),
        ApiKeyPepper::from_bytes(PEPPER.as_bytes()).unwrap(),
    );
    let suffix = Uuid::new_v4().simple().to_string();
    let id = identity
        .create_organization(&format!("cache-{suffix}"), "Cache test")
        .await
        .unwrap()
        .id;
    let owner = identity
        .create_user(id, None, None, None, Some("organization_owner"))
        .await
        .unwrap()
        .id;
    identity
        .add_organization_membership(id, owner, MembershipRole::Owner)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO gateway.quota_bucket
             (id, organization_id, scope_kind, period_start, period_end, currency, limit_minor)
         VALUES ($1, $2, 'organization', now() - interval '1 day', now() + interval '1 day',
                 'USD', 1000000000000)",
    )
    .bind(Uuid::new_v4())
    .bind(id.0)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO gateway.rate_limit_policy
             (id, organization_id, scope_kind, requests_per_minute, max_concurrent)
         VALUES ($1, $2, 'organization', $3, 50)",
    )
    .bind(Uuid::new_v4())
    .bind(id.0)
    .bind(requests_per_minute)
    .execute(pool)
    .await
    .unwrap();
    let manifest = manifest();
    CatalogStore::new(pool.clone())
        .apply(id, &manifest, manifest.digest().unwrap())
        .await
        .unwrap();
    set_policy(pool, id, owner, policy).await;
    Org {
        id,
        owner,
        identity,
    }
}

/// Sets the policy as the admin API does: in one transaction with ending
/// the entries it no longer covers.
async fn set_policy(pool: &PgPool, org: OrganizationId, actor: UserAccountId, policy: Value) {
    let input: CachePolicyInput = serde_json::from_value(policy).unwrap();
    let input = input.validate().unwrap();
    let mut transaction = pool.begin().await.unwrap();
    let previous = SemanticCacheStore::view(&mut transaction, org)
        .await
        .unwrap();
    SemanticCacheStore::upsert(&mut transaction, org, Uuid::new_v4(), &input, actor)
        .await
        .unwrap();
    if let Some(previous) = previous {
        match previous.invalidated_by(&input) {
            Some(aliases) if aliases.is_empty() => {}
            Some(aliases) => {
                SemanticCacheStore::invalidate(
                    &mut transaction,
                    org,
                    Some(&aliases),
                    DeletedReason::Policy,
                    Some(actor),
                )
                .await
                .unwrap();
            }
            None => {
                SemanticCacheStore::invalidate(
                    &mut transaction,
                    org,
                    None,
                    DeletedReason::Policy,
                    Some(actor),
                )
                .await
                .unwrap();
            }
        }
    }
    transaction.commit().await.unwrap();
}

/// A data plane on `data_plane_url` calling the provider at `provider_base`.
async fn data_plane(data_plane_url: &str, provider_base: &str) -> String {
    let vars = [
        ("DATABASE_URL", data_plane_url.to_owned()),
        ("GATEWAY_PROFILE", "data-plane".to_owned()),
        ("BIND_ADDR", "127.0.0.1:0".to_owned()),
        ("API_KEY_PEPPER", PEPPER.to_owned()),
        ("GATEWAY_CREDENTIAL_ENCRYPTION_KEY", "A".repeat(43)),
        ("OPENAI_API_KEY", "sk-cache".to_owned()),
        ("OPENAI_BASE_URL", format!("{provider_base}/v1")),
        (
            "GATEWAY_INSTANCE_ID",
            format!("cache-test-{}", Uuid::new_v4().simple()),
        ),
        ("GATEWAY_CONFIG_POLL_SECONDS", "1".to_owned()),
    ];
    let config = AppConfig::from_lookup(GatewayCommand::Run, &|name: &str| {
        vars.iter()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| value.clone())
    })
    .unwrap();
    serve(gateway::transport::data_plane_router(
        gateway::application::connect(&config).await.unwrap(),
    ))
    .await
}

struct Stack {
    pool: PgPool,
    calls: Calls,
    base: String,
    client: reqwest::Client,
}

async fn stack() -> Option<Stack> {
    let (app_url, data_plane_url) = database_urls()?;
    let pool = PgPoolOptions::new()
        .max_connections(4)
        .connect(&app_url)
        .await
        .unwrap();
    gateway::persistence::migrations::run(&pool).await.unwrap();
    let calls = Calls::default();
    let provider = serve(
        Router::new()
            .route("/v1/chat/completions", post(chat))
            .route("/v1/embeddings", post(embeddings))
            .with_state(calls.clone()),
    )
    .await;
    let base = data_plane(&data_plane_url, &provider).await;
    Some(Stack {
        pool,
        calls,
        base,
        client: gateway::tls::http_client(),
    })
}

struct Answer {
    status: u16,
    cache_header: Option<String>,
    body: Value,
    text: String,
}

impl Stack {
    async fn send(
        &self,
        path: &str,
        bearer: &str,
        body: Value,
        headers: &[(&str, &str)],
    ) -> Answer {
        let mut request = self
            .client
            .post(format!("{}/api/inference/v1/{path}", self.base))
            .bearer_auth(bearer)
            .header("idempotency-key", Uuid::new_v4().to_string());
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        let response = request.json(&body).send().await.unwrap();
        let status = response.status().as_u16();
        let cache_header = response
            .headers()
            .get("gateway-cache")
            .map(|value| value.to_str().unwrap().to_owned());
        let text = response.text().await.unwrap();
        Answer {
            status,
            cache_header,
            body: serde_json::from_str(&text).unwrap_or(Value::Null),
            text,
        }
    }

    async fn ask(&self, bearer: &str, model: &str, question: &str) -> Answer {
        self.send("chat/completions", bearer, request(model, question), &[])
            .await
    }

    /// Waits for the background write of `count` live entries.
    async fn live_entries(&self, org: OrganizationId, count: i64) {
        for _ in 0..100 {
            if self.live(org).await == count {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!(
            "expected {count} live entries, found {}",
            self.live(org).await
        );
    }

    async fn live(&self, org: OrganizationId) -> i64 {
        sqlx::query_scalar(
            "SELECT count(*) FROM gateway.semantic_cache_entry
             WHERE organization_id = $1 AND deleted_at IS NULL",
        )
        .bind(org.0)
        .fetch_one(&self.pool)
        .await
        .unwrap()
    }
}

fn request(model: &str, question: &str) -> Value {
    json!({
        "model": model,
        "temperature": 0,
        "max_tokens": 16,
        "messages": [
            {"role": "system", "content": "Answer briefly."},
            {"role": "user", "content": question}
        ]
    })
}

fn answer_text(answer: &Answer) -> &str {
    answer.body["choices"][0]["message"]["content"]
        .as_str()
        .unwrap_or_default()
}

fn policy() -> Value {
    json!({
        "enabled": true,
        "embedding_alias": "embed",
        "aliases": [
            {"alias": "chat", "mode": "semantic", "similarity_threshold": 0.95,
             "ttl_seconds": 3600, "scope": "organization"},
            {"alias": "chat-sa", "mode": "exact", "ttl_seconds": 3600,
             "scope": "service_account"}
        ]
    })
}

/// An exact repeat and a rephrasing are answered from the cache with no
/// provider call, settle at zero and record their hit; an unrelated
/// question, a sampled request and `Gateway-Cache: off` go to the provider.
#[tokio::test]
async fn hits_call_no_provider_and_settle_at_zero() {
    let Some(stack) = stack().await else {
        return;
    };
    let org = organization(&stack.pool, 100_000, policy()).await;
    let (_, bearer) = org.key().await;

    let first = stack
        .ask(&bearer, "chat", "What is the capital of France?")
        .await;
    assert_eq!(first.status, 200, "{}", first.text);
    assert_eq!(first.cache_header.as_deref(), Some("miss"));
    assert!(first.body.get("cache").is_none());
    assert_eq!(answer_text(&first), "answer 1");
    assert_eq!(stack.calls.chat(), 1);
    stack.live_entries(org.id, 1).await;

    // The same request: an exact hit, without even an embedding.
    let embedded = stack.calls.embeddings();
    let exact = stack
        .ask(&bearer, "chat", "What is the capital of France?")
        .await;
    assert_eq!(exact.status, 200, "{}", exact.text);
    assert_eq!(exact.cache_header.as_deref(), Some("hit"));
    assert_eq!(answer_text(&exact), "answer 1");
    assert_eq!(exact.body["cache"]["match"], "exact");
    assert_eq!(exact.body["cache"]["similarity"], Value::Null);
    assert_eq!(exact.body["cache"]["original_usage"]["input_tokens"], 11);
    assert_eq!(exact.body["usage"]["input_tokens"], 0);
    assert_eq!(exact.body["usage"]["output_tokens"], 0);
    assert_eq!(stack.calls.chat(), 1);
    assert_eq!(stack.calls.embeddings(), embedded);

    // A rephrasing: a semantic hit at the embeddings' similarity.
    let semantic = stack
        .ask(&bearer, "chat", "Tell me France's capital, please")
        .await;
    assert_eq!(semantic.status, 200, "{}", semantic.text);
    assert_eq!(semantic.cache_header.as_deref(), Some("hit"));
    assert_eq!(answer_text(&semantic), "answer 1");
    assert_eq!(semantic.body["cache"]["match"], "semantic");
    let similarity = semantic.body["cache"]["similarity"].as_f64().unwrap();
    assert!((0.95..=1.0).contains(&similarity), "{similarity}");
    assert_eq!(stack.calls.chat(), 1);

    // Unrelated: a miss, answered by the provider and stored.
    let other = stack.ask(&bearer, "chat", "Tell me a joke").await;
    assert_eq!(other.cache_header.as_deref(), Some("miss"));
    assert_eq!(answer_text(&other), "answer 2");
    stack.live_entries(org.id, 2).await;

    // Opted out, and sampled: neither looked up nor stored.
    let off = stack
        .send(
            "chat/completions",
            &bearer,
            request("chat", "What is the capital of France?"),
            &[("gateway-cache", "off")],
        )
        .await;
    assert_eq!(off.status, 200);
    assert_eq!(off.cache_header, None);
    assert_eq!(answer_text(&off), "answer 3");
    let mut sampled = request("chat", "What is the capital of France?");
    sampled["temperature"] = json!(0.7);
    let sampled = stack.send("chat/completions", &bearer, sampled, &[]).await;
    assert_eq!(sampled.cache_header, None);
    assert_eq!(answer_text(&sampled), "answer 4");
    assert_eq!(stack.calls.chat(), 4);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(stack.live(org.id).await, 2);

    // Each hit was reserved and settled at zero, and recorded with its
    // match; the entry counts them.
    let hits: Vec<(String, Option<f32>, Option<i64>, Option<i64>)> = sqlx::query_as(
        "SELECT h.match, h.similarity, t.amount_minor, h.original_output_tokens
         FROM gateway.semantic_cache_hit h
         JOIN gateway.inference_trace t ON t.id = h.trace_id
         WHERE h.organization_id = $1
         ORDER BY h.recorded_at",
    )
    .bind(org.id.0)
    .fetch_all(&stack.pool)
    .await
    .unwrap();
    assert_eq!(hits.len(), 2);
    assert_eq!(hits[0].0, "exact");
    assert_eq!(hits[1].0, "semantic");
    assert!(hits[1].1.unwrap() >= 0.95);
    for hit in &hits {
        assert_eq!(hit.2, Some(0), "a hit is charged nothing");
        assert_eq!(hit.3, Some(13));
    }
    let counted: i64 = sqlx::query_scalar(
        "SELECT hits FROM gateway.semantic_cache_entry
         WHERE organization_id = $1 AND hits > 0",
    )
    .bind(org.id.0)
    .fetch_one(&stack.pool)
    .await
    .unwrap();
    assert_eq!(counted, 2);
}

/// Answers are never shared outside their organization, nor, on an alias
/// scoped to service accounts, outside the service account.
#[tokio::test]
async fn scopes_never_cross_organizations_or_service_accounts() {
    let Some(stack) = stack().await else {
        return;
    };
    let org = organization(&stack.pool, 100_000, policy()).await;
    // Created first, so the data plane has its catalog by the time it asks.
    let stranger = organization(&stack.pool, 100_000, policy()).await;
    let (_, stranger_key) = stranger.key().await;
    let (_, first_key) = org.key().await;
    let (_, second_key) = org.key().await;
    let question = "Summarize the quarterly report";

    assert_eq!(
        stack
            .ask(&first_key, "chat-sa", question)
            .await
            .cache_header
            .as_deref(),
        Some("miss")
    );
    stack.live_entries(org.id, 1).await;
    // Another service account of the same organization: a miss.
    let other_account = stack.ask(&second_key, "chat-sa", question).await;
    assert_eq!(other_account.cache_header.as_deref(), Some("miss"));
    assert_eq!(stack.calls.chat(), 2);
    // The same service account: a hit.
    let same = stack.ask(&first_key, "chat-sa", question).await;
    assert_eq!(same.cache_header.as_deref(), Some("hit"));
    assert_eq!(stack.calls.chat(), 2);

    // The organization-wide alias is shared by the organization's keys…
    stack.ask(&first_key, "chat", question).await;
    stack.live_entries(org.id, 3).await;
    let shared = stack.ask(&second_key, "chat", question).await;
    assert_eq!(shared.cache_header.as_deref(), Some("hit"));
    let before = stack.calls.chat();

    // …and by no other organization's, even with the same policy.
    let foreign = stack.ask(&stranger_key, "chat", question).await;
    assert_eq!(
        foreign.cache_header.as_deref(),
        Some("miss"),
        "{} {}",
        foreign.status,
        foreign.text
    );
    assert_eq!(stack.calls.chat(), before + 1);
}

/// A hit needs what the request would: room under the rate limit and in the
/// budget. Refused, it calls no provider and records no hit.
#[tokio::test]
async fn hits_respect_rate_limits_and_budgets() {
    let Some(stack) = stack().await else {
        return;
    };
    let org = organization(&stack.pool, 3, policy()).await;
    let budgeted = organization(&stack.pool, 100_000, policy()).await;
    let (_, bearer) = org.key().await;
    let question = "What is the capital of France?";

    let first = stack.ask(&bearer, "chat", question).await;
    assert_eq!(first.status, 200, "{}", first.text);
    stack.live_entries(org.id, 1).await;
    let hit = stack.ask(&bearer, "chat", question).await;
    assert_eq!(hit.cache_header.as_deref(), Some("hit"));
    // The miss made two requests, its embedding and its chat, and the hit a
    // third: a fourth in the minute, a hit or not, is over the limit.
    let limited = stack.ask(&bearer, "chat", question).await;
    assert_eq!(limited.status, 429, "{}", limited.text);
    assert_eq!(stack.calls.chat(), 1);

    // A budget with no room left refuses a hit as it would a miss.
    let (_, bearer) = budgeted.key().await;
    assert_eq!(stack.ask(&bearer, "chat", question).await.status, 200);
    stack.live_entries(budgeted.id, 1).await;
    sqlx::query(
        "UPDATE gateway.quota_bucket SET limit_minor = consumed_minor
         WHERE organization_id = $1",
    )
    .bind(budgeted.id.0)
    .execute(&stack.pool)
    .await
    .unwrap();
    let calls = stack.calls.chat();
    let refused = stack.ask(&bearer, "chat", question).await;
    assert_eq!(refused.status, 429, "{}", refused.text);
    assert_eq!(refused.body["code"], "quota_exceeded");
    assert_eq!(stack.calls.chat(), calls);
    let recorded: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM gateway.semantic_cache_hit WHERE organization_id = $1",
    )
    .bind(budgeted.id.0)
    .fetch_one(&stack.pool)
    .await
    .unwrap();
    assert_eq!(recorded, 0);
}

/// Turning the cache off ends its entries in the same commit: the next
/// request goes to the provider, though the data plane still holds the old
/// policy, and its answer is not stored. Ended entries keep their rows,
/// without their content.
#[tokio::test]
async fn turning_the_cache_off_ends_entries_at_once() {
    let Some(stack) = stack().await else {
        return;
    };
    let org = organization(&stack.pool, 100_000, policy()).await;
    let (_, bearer) = org.key().await;
    let question = "What is the capital of France?";
    stack.ask(&bearer, "chat", question).await;
    stack.live_entries(org.id, 1).await;
    assert_eq!(
        stack
            .ask(&bearer, "chat", question)
            .await
            .cache_header
            .as_deref(),
        Some("hit")
    );

    let mut off = policy();
    off["enabled"] = json!(false);
    set_policy(&stack.pool, org.id, org.owner, off).await;
    let after = stack.ask(&bearer, "chat", question).await;
    assert_eq!(after.status, 200);
    assert_ne!(after.cache_header.as_deref(), Some("hit"));
    assert_eq!(answer_text(&after), "answer 2");
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(stack.live(org.id).await, 0);

    let ended: Vec<(String, bool, bool)> = sqlx::query_as(
        "SELECT deleted_reason, sealed_content IS NULL, sealed_key IS NULL
         FROM gateway.semantic_cache_entry WHERE organization_id = $1",
    )
    .bind(org.id.0)
    .fetch_all(&stack.pool)
    .await
    .unwrap();
    assert_eq!(ended, vec![("policy".to_owned(), true, true)]);
}

/// A streamed miss is stored once it completes; a streamed hit replays it
/// as the usual events, its completion carrying `cache`.
#[tokio::test]
async fn streams_are_stored_and_replayed() {
    let Some(stack) = stack().await else {
        return;
    };
    let org = organization(&stack.pool, 100_000, policy()).await;
    let (_, bearer) = org.key().await;
    let body = request("chat", "Stream me the capital of France");

    let first = stack
        .send("chat/completions/stream", &bearer, body.clone(), &[])
        .await;
    assert_eq!(first.status, 200, "{}", first.text);
    assert_eq!(first.cache_header.as_deref(), Some("miss"));
    assert!(first.text.contains("answer 1"), "{}", first.text);
    stack.live_entries(org.id, 1).await;

    let replay = stack
        .send("chat/completions/stream", &bearer, body, &[])
        .await;
    assert_eq!(replay.status, 200, "{}", replay.text);
    assert_eq!(replay.cache_header.as_deref(), Some("hit"));
    assert!(
        replay.text.contains("event: response.started"),
        "{}",
        replay.text
    );
    assert!(replay.text.contains("answer 1"), "{}", replay.text);
    let completed = replay
        .text
        .split("event: response.completed\ndata: ")
        .nth(1)
        .and_then(|rest| rest.lines().next())
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .expect("a response.completed event");
    assert_eq!(completed["cache"]["match"], "exact");
    assert_eq!(stack.calls.chat(), 1);
}

/// A request its route would refuse is refused before the lookup makes a
/// paid embedding for it: here a system message over the route's input
/// bound, with a short last user message that alone would fit.
#[tokio::test]
async fn a_request_the_route_refuses_makes_no_embedding() {
    let Some(stack) = stack().await else {
        return;
    };
    let org = organization(&stack.pool, 100_000, policy()).await;
    let (_, bearer) = org.key().await;
    let mut body = request("chat", "What is the capital of France?");
    body["messages"][0]["content"] = json!("x".repeat(70 * 1024));

    let refused = stack.send("chat/completions", &bearer, body, &[]).await;
    assert!((400..500).contains(&refused.status), "{}", refused.text);
    assert_eq!(stack.calls.embeddings(), 0);
    assert_eq!(stack.calls.chat(), 0);
    let reserved: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM gateway.accounting_reservation WHERE organization_id = $1",
    )
    .bind(org.id.0)
    .fetch_one(&stack.pool)
    .await
    .unwrap();
    assert_eq!(reserved, 0, "nothing is held for it, an embedding included");
}
