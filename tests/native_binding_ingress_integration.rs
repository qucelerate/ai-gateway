//! Native-bound HTTP admission against owned PostgreSQL and a local fake OpenAI server.
use axum::{Json, Router, body::Body, response::Response, routing::post};
use gateway::{
    ApiKeyPepper, AppConfig, CatalogManifest, CatalogStore, GatewayCommand, IdentityStore,
    OrganizationId,
    domain::{
        identity::{ApiKeyScope, MembershipRole},
        native_binding::{NativeBindingInput, encode_native_binding_frame},
    },
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{AssertSqlSafe, PgPool, postgres::PgPoolOptions};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use uuid::Uuid;
const PEPPER: &str = "data-plane-test-pepper-000000000000";
const PATH: &str = "/api/inference/v2/bound/chat/completions/stream";
/// OpenAI chat completions, plain or streamed, reporting 5 input and 7
/// output tokens.
async fn provider(Json(body): Json<Value>) -> Response {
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

fn manifest(version: &str, alias: &str) -> CatalogManifest {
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
            "source": "data-plane-test", "source_version": "v1", "confidence": "known"
        })
    };
    serde_json::from_value(json!({
        "release": {"version": version},
        "providers": [{"adapter_instance_key": "openai-main", "family": "openai"}],
        "deployments": [{"name": "chat-a", "model": "gpt-data-plane", "location": null,
                         "adapter_instance_key": "openai-main",
                         "capabilities": [capability("chat"), capability("chat_stream"),
                                          capability("chat_batch")]}],
        "prices": [price("chat"), price("chat_stream"), price("chat_batch")],
        "routes": [
            {"alias": alias, "operation": "chat", "deployment": "chat-a"},
            {"alias": alias, "operation": "chat_stream", "deployment": "chat-a"},
            {"alias": alias, "operation": "chat_batch", "deployment": "chat-a"}
        ]
    }))
    .unwrap()
}

async fn apply(pool: &PgPool, org: OrganizationId, manifest: &CatalogManifest) {
    CatalogStore::new(pool.clone())
        .apply(org, manifest, manifest.digest().unwrap())
        .await
        .unwrap();
}

/// An organization with a budget, a rate limit and an inference key,
/// written through the application role.
async fn seed(pool: &PgPool) -> (OrganizationId, String) {
    let identity = IdentityStore::new(
        pool.clone(),
        ApiKeyPepper::from_bytes(PEPPER.as_bytes()).unwrap(),
    );
    let suffix = Uuid::new_v4().simple().to_string();
    let org = identity
        .create_organization(&format!("data-plane-{suffix}"), "Data plane test")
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
        .create_service_account(org, user, None, "data-plane")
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
         VALUES ($1, $2, 'organization', 1000, 10)",
    )
    .bind(Uuid::new_v4())
    .bind(org.0)
    .execute(pool)
    .await
    .unwrap();
    (org, bearer)
}

fn database_urls() -> Option<(String, String)> {
    let app = std::env::var("GATEWAY_TEST_DATABASE_URL").ok();
    let data = std::env::var("GATEWAY_TEST_DATA_PLANE_DATABASE_URL").ok();
    if std::env::var("GATEWAY_NATIVE_INGRESS_TEST").ok().as_deref() == Some("owned-v1") {
        for (raw, user) in [
            (app.as_deref(), "gateway_admission_app"),
            (data.as_deref(), "gateway_data_plane"),
        ] {
            let url = reqwest::Url::parse(raw.expect("owned URL required")).unwrap();
            assert_eq!(url.host_str(), Some("127.0.0.1"));
            assert_eq!(url.port(), Some(55462));
            assert_eq!(url.path(), "/gateway_admission_receipts_test");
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

async fn endpoint(data_url: &str, provider: &str, enabled: bool, issuer: bool) -> String {
    let config = AppConfig::from_lookup(GatewayCommand::Run, &|name| match name {
        "DATABASE_URL" => Some(data_url.into()),
        "GATEWAY_PROFILE" => Some("data-plane".into()),
        "API_KEY_PEPPER" => Some(PEPPER.into()),
        "GATEWAY_NATIVE_BINDING_INGRESS_ENABLED" => Some(enabled.to_string()),
        "GATEWAY_IDENTITY_ISSUER" if issuer => Some("gateway-native-test".into()),
        "OPENAI_API_KEY" => Some("fake-local-key".into()),
        "OPENAI_BASE_URL" => Some(format!("{provider}/v1")),
        _ => None,
    })
    .unwrap();
    let state = gateway::application::connect(&config).await.unwrap();
    serve(gateway::transport::data_plane_router(state)).await
}

struct BoundRequest {
    raw: Vec<u8>,
    input: NativeBindingInput,
}
impl BoundRequest {
    fn new(org: Uuid, service: Uuid, key: Uuid) -> Self {
        let raw = serde_json::to_vec(&json!({"admission_contract":"native-binding-v1","request":{
            "model":"chat","messages":[{"role":"user","content":"hello"}],"temperature":0,"max_tokens":16
        }})).unwrap();
        let input = NativeBindingInput {
            version: 1,
            method: "POST".into(),
            operation: "chat.stream".into(),
            deployment_issuer: "gateway-native-test".into(),
            organization_id: org.to_string(),
            service_account_id: service.to_string(),
            api_key_id: key.to_string(),
            end_user: "native-user".into(),
            original_idempotency_key: Uuid::new_v4().to_string(),
            expected_end_user_version: "1".into(),
            deadline_ms: (chrono::Utc::now().timestamp_millis() + 8000).to_string(),
            body_sha256: hex(&Sha256::digest(&raw)),
        };
        Self { raw, input }
    }
    fn send(&self, client: &reqwest::Client, base: &str, bearer: &str) -> reqwest::RequestBuilder {
        client
            .post(format!("{base}{PATH}"))
            .bearer_auth(bearer)
            .header("content-type", "application/json")
            .header("idempotency-key", &self.input.original_idempotency_key)
            .header("gateway-end-user", &self.input.end_user)
            .header(
                "gateway-end-user-version",
                &self.input.expected_end_user_version,
            )
            .header("gateway-admission-deadline", &self.input.deadline_ms)
            .header("gateway-native-binding-version", "1")
            .header("gateway-native-body-sha256", &self.input.body_sha256)
            .header(
                "gateway-native-frame-sha256",
                hex(&encode_native_binding_frame(&self.input).unwrap().sha256()),
            )
            .body(self.raw.clone())
    }
}
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[tokio::test]
async fn native_http_admission_is_exact_durable_and_default_off() {
    native_http_admission(false).await;
}

#[tokio::test]
async fn forward_native_v2_http_admission_retains_acceptance_and_refuses_closed_key() {
    native_http_admission(true).await;
}

#[path = "support/forward_native_db.rs"]
mod forward_native_db;

static NATIVE_TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn native_http_admission(enrolled: bool) {
    let _guard = NATIVE_TEST_LOCK.lock().await;
    // Enrollment is permanent: the enrolled variant runs on the disposable
    // database rather than consuming the shared one's scope slots.
    let urls = if enrolled {
        forward_native_db::forward_native_database()
            .await
            .map(|database| (database.app_url, database.data_plane_url))
    } else {
        database_urls()
    };
    let Some((app_url, data_url)) = urls else {
        return;
    };
    let pool = PgPoolOptions::new()
        .max_connections(6)
        .connect(&app_url)
        .await
        .unwrap();
    gateway::persistence::migrations::run(&pool).await.unwrap();
    let (org, bearer) = seed(&pool).await;
    let mut catalog = serde_json::to_value(manifest("native-test-1", "chat")).unwrap();
    for cap in catalog["deployments"][0]["capabilities"]
        .as_array_mut()
        .unwrap()
    {
        cap["max_output_tokens"] = json!(1_000_000);
        cap["max_input_bytes"] = json!(65_536);
    }
    let mut refusing = catalog["deployments"][0].clone();
    refusing["name"] = json!("chat-refuse");
    refusing["model"] = json!("gpt-refuse");
    catalog["deployments"]
        .as_array_mut()
        .unwrap()
        .push(refusing);
    let extra_prices: Vec<Value> = catalog["prices"]
        .as_array()
        .unwrap()
        .iter()
        .cloned()
        .map(|mut p| {
            p["deployment"] = json!("chat-refuse");
            p
        })
        .collect();
    catalog["prices"]
        .as_array_mut()
        .unwrap()
        .extend(extra_prices);
    catalog["routes"].as_array_mut().unwrap().extend([
        json!({"alias":"retry","operation":"chat_stream","deployment":"chat-refuse"}),
        json!({"alias":"retry","operation":"chat_stream","deployment":"chat-a","priority":2}),
    ]);
    apply(&pool, org, &serde_json::from_value(catalog).unwrap()).await;
    let (service, key): (Uuid, Uuid) = sqlx::query_as(
        "SELECT service_account_id,id FROM gateway.api_key WHERE organization_id=$1",
    )
    .bind(org.0)
    .fetch_one(&pool)
    .await
    .unwrap();
    if enrolled {
        sqlx::query("SELECT gateway.enroll_forward_native_scope($1,$2)")
            .bind(org.0)
            .bind(service)
            .execute(&pool)
            .await
            .unwrap();
    }
    let plan = Uuid::new_v4();
    let user = Uuid::new_v4();
    sqlx::query("INSERT INTO gateway.end_user_setting (id,organization_id,service_account_id,requirement,currency,admission_constraints_required) VALUES ($1,$2,$3,'required','USD',true)").bind(Uuid::new_v4()).bind(org.0).bind(service).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO gateway.end_user_plan (id,organization_id,service_account_id,name,allowance_minor) VALUES ($1,$2,$3,'native-test',1000000000000)").bind(plan).bind(org.0).bind(service).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO gateway.end_user (id,organization_id,service_account_id,external_id,plan_id) VALUES ($1,$2,$3,'native-user',$4)").bind(user).bind(org.0).bind(service).bind(plan).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO gateway.admin_resource_version (organization_id,resource_type,resource_id) VALUES ($1,'end_user',$2)").bind(org.0).bind(user).execute(&pool).await.unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = calls.clone();
    let generations = Arc::new(AtomicUsize::new(0));
    let generated = generations.clone();
    let provider_inputs = Arc::new(std::sync::Mutex::new(Vec::<Value>::new()));
    let observed = provider_inputs.clone();
    let provider_base = serve(Router::new().route(
        "/v1/chat/completions",
        post(move |body: Json<Value>| {
            let seen = seen.clone();
            let generated = generated.clone();
            let observed = observed.clone();
            async move {
                seen.fetch_add(1, Ordering::SeqCst);
                if body.0["model"] == "gpt-refuse" {
                    Response::builder()
                        .status(429)
                        .header("content-type", "application/json")
                        .body(Body::from(
                            json!({"error":{"type":"rate_limit_exceeded","message":"synthetic refusal"}})
                                .to_string(),
                        ))
                        .unwrap()
                } else {
                    generated.fetch_add(1, Ordering::SeqCst);
                    observed.lock().unwrap().push(body.0.clone());
                    provider(body).await
                }
            }
        }),
    ))
    .await;
    let base = endpoint(&data_url, &provider_base, true, true).await;
    let disabled = endpoint(&data_url, &provider_base, false, true).await;
    let missing_issuer = endpoint(&data_url, &provider_base, true, false).await;
    let client = gateway::tls::http_client();
    // These operational guards run before body/authentication/facade/provider work.
    for target in [&disabled, &missing_issuer] {
        let r = client
            .post(format!("{target}{PATH}"))
            .body("not json")
            .send()
            .await
            .unwrap();
        assert_eq!(r.status().as_u16(), 503);
    }
    if enrolled {
        let closed = BoundRequest::new(org.0, service, key);
        let observation: Value =
            sqlx::query_scalar("SELECT gateway.close_future_native_admission($1,$2,$3)")
                .bind(org.0)
                .bind(service)
                .bind(&closed.input.original_idempotency_key)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(observation["state"], "FUTURE_CLOSED_LOCAL");
        let response = closed.send(&client, &base, &bearer).send().await.unwrap();
        assert_ne!(response.status().as_u16(), 200);
        let _ = response.text().await.unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert_eq!(generations.load(Ordering::SeqCst), 0);
        let count:i64=sqlx::query_scalar("SELECT count(*) FROM gateway.accounting_reservation WHERE organization_id=$1 AND idempotency_key=$2")
            .bind(org.0).bind(&closed.input.original_idempotency_key).fetch_one(&pool).await.unwrap();
        assert_eq!(count, 0);
    }
    let signed = BoundRequest::new(org.0, service, key);
    let response = signed
        .send(&client, &base, &bearer)
        .header("gateway-native-binding-version", "2")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status().as_u16(), 400);
    let response = signed
        .send(&client, &base, &bearer)
        .body(b"different raw bytes".to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(response.status().as_u16(), 409);
    let mut wrong_actor = BoundRequest::new(org.0, service, Uuid::new_v4());
    let response = wrong_actor
        .send(&client, &base, &bearer)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status().as_u16(), 409);
    wrong_actor.input.api_key_id = key.to_string();
    let response = wrong_actor
        .send(&client, &base, &bearer)
        .header("content-encoding", "gzip")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status().as_u16(), 415);
    for header in [
        "authorization",
        "idempotency-key",
        "gateway-end-user",
        "gateway-end-user-version",
        "gateway-admission-deadline",
        "gateway-native-binding-version",
        "gateway-native-body-sha256",
        "gateway-native-frame-sha256",
    ] {
        let mut missing = signed.send(&client, &base, &bearer).build().unwrap();
        missing.headers_mut().remove(header);
        assert_eq!(
            client.execute(missing).await.unwrap().status().as_u16(),
            400
        );
        let mut duplicate = signed.send(&client, &base, &bearer).build().unwrap();
        let value = duplicate.headers()[header].clone();
        duplicate.headers_mut().append(header, value);
        assert_eq!(
            client.execute(duplicate).await.unwrap().status().as_u16(),
            400
        );
    }
    let mut bad_frame = signed.send(&client, &base, &bearer).build().unwrap();
    bad_frame.headers_mut().insert(
        "gateway-native-frame-sha256",
        "00".repeat(32).parse().unwrap(),
    );
    assert_eq!(
        client.execute(bad_frame).await.unwrap().status().as_u16(),
        409
    );
    for malformed in [vec![0xff], b"{}".to_vec(), br#"{"admission_contract":"native-binding-v1","request":{"model":"chat","messages":[{"role":"user","content":"hello"}],"temperature":0,"max_tokens":16,"user":"extra"}}"#.to_vec()] {
        let mut request=BoundRequest::new(org.0,service,key);
        request.raw=malformed;
        request.input.body_sha256=hex(&Sha256::digest(&request.raw));
        assert_eq!(request.send(&client,&base,&bearer).send().await.unwrap().status().as_u16(),400);
    }
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    let before: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM gateway.accounting_reservation WHERE organization_id=$1",
    )
    .bind(org.0)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(before, 0);
    let signed = BoundRequest::new(org.0, service, key);
    let response = signed.send(&client, &base, &bearer).send().await.unwrap();
    let status = response.status().as_u16();
    let text = response.text().await.unwrap();
    assert_eq!(status, 200, "{text}");
    assert!(
        text.contains("hello") && text.contains("event: response.completed"),
        "{text}"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let (version,operation,issuer,api,body,frame):(i16,String,String,Uuid,Vec<u8>,Vec<u8>)=sqlx::query_as("SELECT native_binding_version,native_operation,native_issuer,native_api_key_id,native_body_sha256,native_frame_sha256 FROM gateway.end_user_admission_receipt WHERE organization_id=$1 AND idempotency_key=$2").bind(org.0).bind(&signed.input.original_idempotency_key).fetch_one(&pool).await.unwrap();
    assert_eq!(
        (version, operation.as_str(), issuer.as_str(), api),
        (1, "chat.stream", "gateway-native-test", key)
    );
    assert_eq!(hex(&body), signed.input.body_sha256);
    if enrolled {
        let observation: Value =
            sqlx::query_scalar("SELECT gateway.close_future_native_admission($1,$2,$3)")
                .bind(org.0)
                .bind(service)
                .bind(&signed.input.original_idempotency_key)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(observation["state"], "RETAINED_NATIVE_V1_ACCEPTANCE");
        assert_eq!(observation["past_acceptance"], "UNKNOWN");
        assert_eq!(observation["proof_eligible"], false);
    }
    assert_eq!(
        frame,
        encode_native_binding_frame(&signed.input).unwrap().sha256()
    );
    for _ in 0..2 {
        let replay = signed.send(&client, &base, &bearer).send().await.unwrap();
        assert_eq!(replay.status().as_u16(), 409);
    }
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    for statement in [
        "UPDATE gateway.end_user_admission_receipt SET native_binding_version=NULL WHERE organization_id=$1",
        "DELETE FROM gateway.end_user_admission_receipt WHERE organization_id=$1",
    ] {
        assert!(
            sqlx::query(statement)
                .bind(org.0)
                .execute(&pool)
                .await
                .is_err()
        );
    }
    let legacy = client
        .post(format!("{base}/api/inference/v1/chat/completions/stream"))
        .bearer_auth(&bearer)
        .header("idempotency-key", &signed.input.original_idempotency_key)
        .header("gateway-end-user", "native-user")
        .header("gateway-end-user-version", "1")
        .header("gateway-admission-deadline", &signed.input.deadline_ms)
        .json(&serde_json::from_slice::<Value>(&signed.raw).unwrap()["request"])
        .send()
        .await
        .unwrap();
    assert_eq!(legacy.status().as_u16(), 409);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    // Failover must preserve the original native frame while internal attempts
    // use different keys, fingerprints, routes and reservation UUIDs.
    let mut retry = BoundRequest::new(org.0, service, key);
    let mut retry_body: Value = serde_json::from_slice(&retry.raw).unwrap();
    retry_body["request"]["model"] = json!("retry");
    retry.raw = serde_json::to_vec(&retry_body).unwrap();
    retry.input.body_sha256 = hex(&Sha256::digest(&retry.raw));
    let response = retry.send(&client, &base, &bearer).send().await.unwrap();
    let status = response.status().as_u16();
    let answer = response.text().await.unwrap();
    assert_eq!(status, 200, "{answer}");
    assert!(answer.contains("event: response.completed"), "{answer}");
    assert!(calls.load(Ordering::SeqCst) >= 3);
    assert_eq!(generations.load(Ordering::SeqCst), 2);
    let attempts: Vec<(Uuid,Option<Uuid>,String,Vec<u8>)> = sqlx::query_as("SELECT id,failover_of,idempotency_key,fingerprint FROM gateway.accounting_reservation WHERE organization_id=$1 AND idempotency_key<>$2 ORDER BY attempt")
        .bind(org.0).bind(&signed.input.original_idempotency_key).fetch_all(&pool).await.unwrap();
    assert_eq!(attempts.len(), 2);
    assert_eq!(attempts[0].2, retry.input.original_idempotency_key);
    assert_eq!(attempts[1].1, Some(attempts[0].0));
    assert_ne!(attempts[0].2, attempts[1].2);
    assert_ne!(attempts[0].3, attempts[1].3);
    let (root,body,frame):(Uuid,Vec<u8>,Vec<u8>)=sqlx::query_as("SELECT reservation_id,native_body_sha256,native_frame_sha256 FROM gateway.end_user_admission_receipt WHERE organization_id=$1 AND idempotency_key=$2")
        .bind(org.0).bind(&retry.input.original_idempotency_key).fetch_one(&pool).await.unwrap();
    assert_eq!(root, attempts[0].0);
    assert_eq!(hex(&body), retry.input.body_sha256);
    assert_eq!(
        frame,
        encode_native_binding_frame(&retry.input).unwrap().sha256()
    );
    assert_eq!(
        retry
            .send(&client, &base, &bearer)
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        409
    );
    assert_eq!(generations.load(Ordering::SeqCst), 2);

    let racing = BoundRequest::new(org.0, service, key);
    let (a, b) = tokio::join!(
        racing.send(&client, &base, &bearer).send(),
        racing.send(&client, &base, &bearer).send()
    );
    let a = a.unwrap();
    let b = b.unwrap();
    let mut statuses = [a.status().as_u16(), b.status().as_u16()];
    statuses.sort();
    assert_eq!(statuses, [200, 409]);
    let _ = tokio::join!(a.text(), b.text());
    assert_eq!(generations.load(Ordering::SeqCst), 3);
    let admitted:i64=sqlx::query_scalar("SELECT count(*) FROM gateway.end_user_admission_receipt WHERE organization_id=$1 AND idempotency_key=$2").bind(org.0).bind(&racing.input.original_idempotency_key).fetch_one(&pool).await.unwrap();
    assert_eq!(admitted, 1);

    // All-or-none metadata is a database invariant, independent of the handler.
    let partial=sqlx::query("INSERT INTO gateway.end_user_admission_receipt (organization_id,service_account_id,idempotency_key,reservation_id,end_user_id,request_fingerprint,expected_version,deadline_ms,native_binding_version) VALUES ($1,$2,$3,$4,$5,$6,1,1900000000000,1)")
        .bind(org.0).bind(service).bind(Uuid::new_v4().to_string()).bind(Uuid::new_v4()).bind(user).bind(vec![0u8;32]).execute(&pool).await.unwrap_err();
    let partial_error = partial.as_database_error().unwrap();
    if enrolled {
        // The scoped guard rejects the invented root before table CHECKs.
        assert_eq!(partial_error.code().as_deref(), Some("P0001"));
        assert_eq!(partial_error.message(), "native_receipt_root_unknown");
        // With a genuine live root the guard admits the row, so the table's
        // all-or-none CHECK is still what refuses the partial metadata.
        let (genuine_root,):(Uuid,)=sqlx::query_as("SELECT reservation_id FROM gateway.end_user_admission_receipt WHERE organization_id=$1 AND idempotency_key=$2")
            .bind(org.0).bind(&signed.input.original_idempotency_key).fetch_one(&pool).await.unwrap();
        let partial=sqlx::query("INSERT INTO gateway.end_user_admission_receipt (organization_id,service_account_id,idempotency_key,reservation_id,end_user_id,request_fingerprint,expected_version,deadline_ms,native_binding_version) VALUES ($1,$2,$3,$4,$5,$6,1,1900000000000,1)")
            .bind(org.0).bind(service).bind(&signed.input.original_idempotency_key).bind(genuine_root).bind(user).bind(vec![0u8;32]).execute(&pool).await.unwrap_err();
        assert_eq!(
            partial.as_database_error().unwrap().code().as_deref(),
            Some("23514")
        );
    } else {
        assert_eq!(partial_error.code().as_deref(), Some("23514"));
    }

    // Fail after receipt insertion so reservation, holds, native evidence and
    // private capacity-counter increments must roll back together.
    let capacity: i64 =
        sqlx::query_scalar("SELECT receipts FROM gateway.admission_receipt_global_capacity")
            .fetch_one(&pool)
            .await
            .unwrap();
    sqlx::query("CREATE FUNCTION gateway.native_ingress_test_rollback() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'synthetic native receipt failure'; END $$").execute(&pool).await.unwrap();
    sqlx::query(AssertSqlSafe(format!("CREATE TRIGGER native_ingress_test_rollback AFTER INSERT ON gateway.end_user_admission_receipt FOR EACH ROW WHEN (NEW.organization_id='{}'::uuid) EXECUTE FUNCTION gateway.native_ingress_test_rollback()",org.0))).execute(&pool).await.unwrap();
    let rollback = BoundRequest::new(org.0, service, key);
    let failed = rollback.send(&client, &base, &bearer).send().await.unwrap();
    let failed_status = failed.status().as_u16();
    let _ = failed.text().await.unwrap();
    sqlx::query("DROP TRIGGER native_ingress_test_rollback ON gateway.end_user_admission_receipt")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("DROP FUNCTION gateway.native_ingress_test_rollback()")
        .execute(&pool)
        .await
        .unwrap();
    assert!(failed_status >= 500);
    let after: i64 =
        sqlx::query_scalar("SELECT receipts FROM gateway.admission_receipt_global_capacity")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(after, capacity);
    let evidence:i64=sqlx::query_scalar("SELECT count(*) FROM gateway.accounting_reservation WHERE organization_id=$1 AND idempotency_key=$2").bind(org.0).bind(&rollback.input.original_idempotency_key).fetch_one(&pool).await.unwrap();
    assert_eq!(evidence, 0);
    assert_eq!(generations.load(Ordering::SeqCst), 3);

    sqlx::query("INSERT INTO gateway.organization_retention_policy (organization_id,id,trace_days,usage_days) VALUES ($1,$2,7,30)").bind(org.0).bind(Uuid::new_v4()).execute(&pool).await.unwrap();
    let purged = gateway::persistence::retention::RetentionStore::new(pool.clone())
        .purge(
            gateway::domain::retention::RetentionKind::Usage,
            org.0,
            chrono::Utc::now() + chrono::Duration::days(31),
            100,
            Uuid::new_v4(),
        )
        .await
        .unwrap();
    assert_eq!(purged.reservations, 4);
    for retained in [&signed, &retry, &racing] {
        assert_eq!(
            retained
                .send(&client, &base, &bearer)
                .send()
                .await
                .unwrap()
                .status()
                .as_u16(),
            409
        );
    }
    assert_eq!(generations.load(Ordering::SeqCst), 3);
    let retained: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM gateway.end_user_admission_receipt WHERE organization_id=$1",
    )
    .bind(org.0)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(retained, 3);
    // An actual legacy accepted receipt cannot be upgraded to native evidence.
    let legacy_binding = BoundRequest::new(org.0, service, key);
    let legacy = client
        .post(format!("{base}/api/inference/v1/chat/completions/stream"))
        .bearer_auth(&bearer)
        .header(
            "idempotency-key",
            &legacy_binding.input.original_idempotency_key,
        )
        .header("gateway-end-user", "native-user")
        .header("gateway-end-user-version", "1")
        .header(
            "gateway-admission-deadline",
            &legacy_binding.input.deadline_ms,
        )
        .json(&serde_json::from_slice::<Value>(&legacy_binding.raw).unwrap()["request"])
        .send()
        .await
        .unwrap();
    let status = legacy.status().as_u16();
    let answer = legacy.text().await.unwrap();
    assert_eq!(status, 200, "{answer}");
    assert_eq!(generations.load(Ordering::SeqCst), 4);
    assert_eq!(
        legacy_binding
            .send(&client, &base, &bearer)
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        409
    );
    assert_eq!(generations.load(Ordering::SeqCst), 4);
    // Native bounds are independent of v1's narrower transport DTO. Preserve
    // all text, including empty/whitespace messages and maximum-size text.
    let mut boundary_bodies = Vec::new();
    for messages in [129, 256] {
        let mut body: Value = serde_json::from_slice(&signed.raw).unwrap();
        body["request"]["messages"] = json!(vec![json!({"role":"user","content":"a"}); messages]);
        boundary_bodies.push(body);
    }
    for max_tokens in [8192, 1_000_000] {
        let mut body: Value = serde_json::from_slice(&signed.raw).unwrap();
        body["request"]["max_tokens"] = json!(max_tokens);
        boundary_bodies.push(body);
    }
    let mut empty: Value = serde_json::from_slice(&signed.raw).unwrap();
    empty["request"]["messages"] = json!([{"role":"system","content":""},{"role":"developer","content":"  "},{"role":"assistant","content":""},{"role":"user","content":""}]);
    boundary_bodies.push(empty);
    let mut long: Value = serde_json::from_slice(&signed.raw).unwrap();
    long["request"]["messages"][0]["content"] = json!("");
    let overhead = serde_json::to_vec(&long).unwrap().len();
    long["request"]["messages"][0]["content"] = json!("x".repeat(65_536 - overhead));
    assert_eq!(serde_json::to_vec(&long).unwrap().len(), 65_536);
    boundary_bodies.push(long);
    for body in boundary_bodies {
        let mut bound = BoundRequest::new(org.0, service, key);
        bound.raw = serde_json::to_vec(&body).unwrap();
        bound.input.body_sha256 = hex(&Sha256::digest(&bound.raw));
        let response = bound.send(&client, &base, &bearer).send().await.unwrap();
        let status = response.status().as_u16();
        let answer = response.text().await.unwrap();
        assert_eq!(status, 200, "{answer}");
        assert!(answer.contains("event: response.completed"), "{answer}");
        let seen = provider_inputs.lock().unwrap().last().unwrap().clone();
        let expected = body["request"]["messages"].as_array().unwrap();
        let actual = seen["messages"].as_array().unwrap();
        assert_eq!(actual.len(), expected.len());
        for (actual, expected) in actual.iter().zip(expected) {
            assert_eq!(actual["role"], expected["role"]);
            assert_eq!(actual["content"], expected["content"]);
        }
        assert_eq!(
            seen.get("max_completion_tokens")
                .or_else(|| seen.get("max_tokens")),
            Some(&body["request"]["max_tokens"])
        );
    }
    assert_eq!(generations.load(Ordering::SeqCst), 10);

    // A rejection before streaming must be counted alongside native successes.
    let registry = gateway::metrics::global();
    let before = registry
        .value(
            &gateway::metrics::INFERENCE_REQUESTS,
            &["chat_stream", "inference_unavailable"],
        )
        .unwrap_or(0);
    let response = client
        .post(format!("{disabled}{PATH}"))
        .body("invalid")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status().as_u16(), 503);
    let _ = response.text().await.unwrap();
    assert_eq!(
        registry.value(
            &gateway::metrics::INFERENCE_REQUESTS,
            &["chat_stream", "inference_unavailable"]
        ),
        Some(before + 1)
    );
    pool.close().await;
}
