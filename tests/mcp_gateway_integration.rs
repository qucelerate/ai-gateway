//! The MCP gateway (Phase 15 M1, D-043) against fake MCP servers: an
//! administrator registers two servers in a release (a third, at an address
//! the egress guard refuses, is refused), sets their credentials, discovers
//! and approves their tools; an agent with one `mcp` key lists and calls
//! tools on both, one answering JSON and one event streams; unapproved and
//! drifted tools are refused without reaching the server; sessions are the
//! gateway's own, bound to the key, and expire; bounds and the timeout are
//! enforced; and every call is recorded with its outcome. Milestone 2
//! (D-044): a server's policy limits who may use it and which tools, how
//! often and how many at once, and what a call costs; priced calls are
//! reserved and settled against budgets; content is traced as the
//! organization's policy says; and the worker's sweep ends idle sessions.
//!
//! Needs `GATEWAY_TEST_DATABASE_URL`.

use std::{
    collections::HashSet,
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{
    Router,
    body::{Body, Bytes},
    extract::State,
    http::{HeaderMap, Method, StatusCode, header::COOKIE},
    response::{IntoResponse, Response},
};
use gateway::{
    AppConfig, GatewayCommand, OrganizationId, UserAccountId,
    application::mcp::McpAdminService,
    domain::{
        auth::AuthCrypto,
        identity::{ApiKeyScope, MembershipRole},
        keys::ApiKeyPepper,
    },
    persistence::{
        AdminStore, AuthStore, IdentityStore, catalog_admin::CatalogAdminStore,
        provider_credentials::ProviderCredentialStore,
    },
};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use sqlx::{PgPool, postgres::PgPoolOptions};
use tower::ServiceExt;
use uuid::Uuid;

const PEPPER: &str = "mcp-gateway-test-pepper-000000000000000";
const SESSION_COOKIE: &str = "__Host-gateway_session";
const BROWSER_COOKIE: &str = "__Host-gateway_oidc_browser";
const ALPHA_SECRET: &str = "alpha-upstream-s3cret";
const BETA_SECRET: &str = "beta-upstream-s3cret";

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

async fn serve(app: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{address}")
}

/// A fake MCP server: its own credential, sessions, paginated
/// `tools/list`, and JSON or event-stream answers.
#[derive(Clone)]
struct Fake {
    name: &'static str,
    credential_header: &'static str,
    credential: String,
    sse: bool,
    tools: Arc<Mutex<Vec<Value>>>,
    /// Every tool `tools/call` reached the server with.
    calls: Arc<Mutex<Vec<String>>>,
    sessions: Arc<Mutex<HashSet<String>>>,
    /// Messages without a method (the client's answers) it received.
    answers: Arc<Mutex<Vec<Value>>>,
    /// Requests refused for a wrong credential, and every credential header
    /// value it saw.
    credentials_seen: Arc<Mutex<Vec<String>>>,
}

fn tool(name: &str, schema: Value) -> Value {
    json!({"name": name, "description": format!("the {name} tool"), "inputSchema": schema})
}

fn object_schema(property: &str) -> Value {
    json!({"type": "object", "properties": {property: {"type": "string"}}})
}

impl Fake {
    fn new(
        name: &'static str,
        credential_header: &'static str,
        credential: &str,
        sse: bool,
    ) -> Self {
        Self {
            name,
            credential_header,
            credential: credential.to_owned(),
            sse,
            tools: Arc::new(Mutex::new(vec![
                tool("echo", object_schema("text")),
                tool("slow", object_schema("x")),
                tool("big", object_schema("x")),
                tool("broken", object_schema("x")),
                tool("ask", object_schema("x")),
            ])),
            calls: Arc::default(),
            sessions: Arc::default(),
            answers: Arc::default(),
            credentials_seen: Arc::default(),
        }
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }

    fn reply(&self, events: Vec<Value>, session: Option<String>) -> Response {
        let mut response = if self.sse {
            let body: String = events
                .iter()
                .map(|event| format!("event: message\ndata: {event}\n\n"))
                .collect();
            ([("content-type", "text/event-stream")], body).into_response()
        } else {
            (
                [("content-type", "application/json")],
                events.last().unwrap().to_string(),
            )
                .into_response()
        };
        if let Some(session) = session {
            response
                .headers_mut()
                .insert("mcp-session-id", session.parse().unwrap());
        }
        response
    }
}

async fn fake_handler(
    State(fake): State<Fake>,
    method: Method,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let credential = headers
        .get(fake.credential_header)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    fake.credentials_seen
        .lock()
        .unwrap()
        .push(credential.clone());
    let expected = if fake.credential_header == "authorization" {
        format!("Bearer {}", fake.credential)
    } else {
        fake.credential.clone()
    };
    if credential != expected {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let session = headers
        .get("mcp-session-id")
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    if method == Method::DELETE {
        if let Some(session) = session {
            fake.sessions.lock().unwrap().remove(&session);
        }
        return StatusCode::OK.into_response();
    }
    if method != Method::POST {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    let message: Value = serde_json::from_slice(&body).unwrap();
    let id = message["id"].clone();
    let method = message["method"].as_str().unwrap_or_default().to_owned();
    if method == "initialize" {
        let session = format!("{}-{}", fake.name, Uuid::new_v4().simple());
        fake.sessions.lock().unwrap().insert(session.clone());
        return fake.reply(
            vec![json!({"jsonrpc": "2.0", "id": id, "result": {
                "protocolVersion": "2025-06-18",
                "capabilities": {"tools": {"listChanged": true}, "resources": {}, "prompts": {}},
                "serverInfo": {"name": fake.name, "version": "1.0.0"},
            }})],
            Some(session),
        );
    }
    if !session.is_some_and(|session| fake.sessions.lock().unwrap().contains(&session)) {
        return StatusCode::NOT_FOUND.into_response();
    }
    if method.is_empty() {
        fake.answers.lock().unwrap().push(message);
        return StatusCode::ACCEPTED.into_response();
    }
    if id.is_null() {
        return StatusCode::ACCEPTED.into_response();
    }
    let result = match method.as_str() {
        "tools/list" => {
            // Two pages: the first tool, then the rest.
            let tools = fake.tools.lock().unwrap().clone();
            match message["params"]["cursor"].as_str() {
                None => json!({"tools": tools[..1], "nextCursor": "page-2"}),
                Some(_) => json!({"tools": tools[1..]}),
            }
        }
        "tools/call" => {
            let name = message["params"]["name"].as_str().unwrap().to_owned();
            fake.calls.lock().unwrap().push(name.clone());
            match name.as_str() {
                "slow" => {
                    tokio::time::sleep(Duration::from_secs(4)).await;
                    json!({"content": [{"type": "text", "text": "late"}]})
                }
                "big" => json!({"content": [{"type": "text", "text": "x".repeat(40_000)}]}),
                "broken" => {
                    json!({"isError": true, "content": [{"type": "text", "text": "it broke"}]})
                }
                "ask" => {
                    // A server request on the response stream, before the
                    // response: the client answers it with a POST.
                    return fake.reply(
                        vec![
                            json!({"jsonrpc": "2.0", "id": "srv-1", "method": "ping"}),
                            json!({"jsonrpc": "2.0", "id": id,
                                   "result": {"content": [{"type": "text", "text": "asked"}]}}),
                        ],
                        None,
                    );
                }
                _ => json!({"content": [{"type": "text", "text": format!("called {name}")}]}),
            }
        }
        "ping" => json!({}),
        _ => {
            return fake.reply(
                vec![json!({"jsonrpc": "2.0", "id": id,
                            "error": {"code": -32601, "message": "method not found"}})],
                None,
            );
        }
    };
    fake.reply(
        vec![json!({"jsonrpc": "2.0", "id": id, "result": result})],
        None,
    )
}

async fn fake_server(fake: Fake) -> String {
    serve(
        Router::new()
            .route("/mcp", axum::routing::any(fake_handler))
            .with_state(fake),
    )
    .await
}

fn capability(operation: &str) -> Value {
    json!({
        "operation": operation, "max_input_bytes": 4096, "max_output_tokens": 32,
        "max_tokens_per_byte": 1, "tokenizer": "configured", "reservation_ttl_seconds": 17,
        "chat_input_count_mode": "unsupported"
    })
}

fn manifest(version: &str, servers: Value) -> Value {
    json!({
        "release": {"version": version},
        "providers": [{"adapter_instance_key": "openai-main", "family": "openai"}],
        "deployments": [
            {"name": "gpt-a", "model": "gpt", "location": null, "adapter_instance_key": "openai-main",
             "capabilities": [capability("chat")]}
        ],
        "prices": [{
            "deployment": "gpt-a", "operation": "chat",
            "input_minor_per_token": 1, "output_minor_per_token": 2,
            "cached_input_minor_per_token": 0, "reasoning_minor_per_token": 0,
            "other_minor_per_token": 0, "currency": "USD", "source": "test",
            "source_version": version, "confidence": "known"
        }],
        "routes": [{"alias": "fast", "operation": "chat", "deployment": "gpt-a"}],
        "mcp_servers": servers,
    })
}

/// The admin API: the catalog lane (with the egress check) and the MCP
/// lane, driven in process with a session.
struct Admin {
    router: Router,
    session: (String, String),
    org: OrganizationId,
}

impl Admin {
    async fn send(
        &self,
        method: Method,
        path: &str,
        key: Option<&str>,
        if_match: Option<&str>,
        body: Option<&Value>,
    ) -> (StatusCode, Value) {
        let mut builder = axum::http::Request::builder()
            .method(method)
            .uri(format!(
                "/api/admin/v1/organizations/{}/catalog/{path}",
                self.org.0
            ))
            .header(
                COOKIE,
                format!(
                    "{SESSION_COOKIE}={}; {BROWSER_COOKIE}={}",
                    self.session.0, self.session.1
                ),
            );
        if let Some(key) = key {
            builder = builder.header("idempotency-key", key);
        }
        if let Some(if_match) = if_match {
            builder = builder.header("if-match", if_match);
        }
        let body = match body {
            Some(body) => {
                builder = builder.header("content-type", "application/json");
                Body::from(serde_json::to_vec(body).unwrap())
            }
            None => Body::empty(),
        };
        let response = self
            .router
            .clone()
            .oneshot(builder.body(body).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }
}

/// An agent talking to `/api/mcp/v1/{server}`.
struct Agent {
    client: reqwest::Client,
    base: String,
    key: String,
}

struct Answer {
    status: reqwest::StatusCode,
    content_type: String,
    session: Option<String>,
    /// The JSON body, or each event's data.
    messages: Vec<Value>,
    raw: String,
}

impl Agent {
    async fn post(&self, server: &str, session: Option<&str>, body: &Value) -> Answer {
        self.post_raw(server, session, body.to_string()).await
    }

    async fn post_raw(&self, server: &str, session: Option<&str>, body: String) -> Answer {
        let mut request = self
            .client
            .post(format!("{}/api/mcp/v1/{server}", self.base))
            .bearer_auth(&self.key)
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream")
            .header("mcp-protocol-version", "2025-06-18")
            .body(body);
        if let Some(session) = session {
            request = request.header("mcp-session-id", session);
        }
        answer(request.send().await.unwrap()).await
    }

    async fn initialize(&self, server: &str) -> String {
        let answer = self
            .post(
                server,
                None,
                &json!({"jsonrpc": "2.0", "id": 0, "method": "initialize", "params": {
                    "protocolVersion": "2025-06-18", "capabilities": {},
                    "clientInfo": {"name": "test-agent", "version": "1"}}}),
            )
            .await;
        assert_eq!(answer.status, 200, "{}", answer.raw);
        assert_eq!(answer.messages[0]["result"]["serverInfo"]["name"], server);
        // Only what the gateway passes on is offered.
        assert_eq!(
            answer.messages[0]["result"]["capabilities"],
            json!({"tools": {"listChanged": true}}),
            "{}",
            answer.raw
        );
        let session = answer.session.expect("the gateway mints a session");
        assert!(session.starts_with("gms_"), "{session}");
        let initialized = self
            .post(
                server,
                Some(&session),
                &json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
            )
            .await;
        assert_eq!(initialized.status, 202, "{}", initialized.raw);
        session
    }

    /// Every page of `tools/list`, by name.
    async fn list(&self, server: &str, session: &str) -> Vec<String> {
        let mut names = Vec::new();
        let mut cursor: Option<String> = None;
        loop {
            let mut request = json!({"jsonrpc": "2.0", "id": "list", "method": "tools/list"});
            if let Some(cursor) = &cursor {
                request["params"] = json!({"cursor": cursor});
            }
            let answer = self.post(server, Some(session), &request).await;
            assert_eq!(answer.status, 200, "{}", answer.raw);
            let response = answer
                .messages
                .iter()
                .find(|message| message["id"] == "list")
                .unwrap_or_else(|| panic!("no listing in {}", answer.raw));
            names.extend(
                response["result"]["tools"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|tool| tool["name"].as_str().unwrap().to_owned()),
            );
            cursor = response["result"]["nextCursor"].as_str().map(str::to_owned);
            if cursor.is_none() {
                break;
            }
        }
        names.sort();
        names
    }

    /// The response to a `tools/call`, and every message the answer held.
    async fn call(&self, server: &str, session: &str, tool: &str) -> (Value, Vec<Value>) {
        let answer = self
            .post(
                server,
                Some(session),
                &json!({"jsonrpc": "2.0", "id": 7, "method": "tools/call",
                        "params": {"name": tool, "arguments": {}}}),
            )
            .await;
        assert_eq!(answer.status, 200, "{}", answer.raw);
        let response = answer
            .messages
            .iter()
            .find(|message| message["id"] == 7)
            .cloned()
            .unwrap_or_else(|| panic!("no response in {}", answer.raw));
        (response, answer.messages)
    }
}

async fn answer(response: reqwest::Response) -> Answer {
    let status = response.status();
    let content_type = response
        .headers()
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    let session = response
        .headers()
        .get("mcp-session-id")
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let raw = response.text().await.unwrap();
    let messages = if content_type.starts_with("text/event-stream") {
        raw.split("\n\n")
            .filter_map(|event| {
                let data: Vec<&str> = event
                    .lines()
                    .filter_map(|line| line.strip_prefix("data:"))
                    .map(str::trim_start)
                    .collect();
                (!data.is_empty()).then(|| serde_json::from_str(&data.join("\n")).unwrap())
            })
            .collect()
    } else {
        serde_json::from_str::<Value>(&raw).into_iter().collect()
    };
    Answer {
        status,
        content_type,
        session,
        messages,
        raw,
    }
}

fn reason(response: &Value) -> &str {
    response["error"]["data"]["reason"].as_str().unwrap_or("")
}

async fn seed_admin(pool: &PgPool, identity: &IdentityStore, org: OrganizationId) -> UserAccountId {
    let user = identity
        .create_user(org, None, None, None, Some("organization_owner"))
        .await
        .unwrap()
        .id;
    identity
        .add_organization_membership(org, user, MembershipRole::Owner)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO gateway.admin_role_binding (id, organization_id, user_id, team_id, role, enabled)
         VALUES ($1, $2, $3, NULL, 'organization_owner', true)",
    )
    .bind(Uuid::new_v4())
    .bind(org.0)
    .bind(user.0)
    .execute(pool)
    .await
    .unwrap();
    user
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

/// Waits until the organization's call records stop arriving, none is in
/// flight, and every reserved one has its charge: a call's settlement and
/// charge follow its answer in a task of its own.
async fn settled(pool: &PgPool, org: OrganizationId) {
    let mut last = -1_i64;
    for _ in 0..100 {
        let (count, open): (i64, i64) = sqlx::query_as(
            "SELECT count(*), count(*) FILTER (WHERE outcome IS NULL
                                                  OR (trace_id IS NOT NULL AND amount_minor IS NULL))
             FROM gateway.mcp_tool_call WHERE organization_id = $1",
        )
        .bind(org.0)
        .fetch_one(pool)
        .await
        .unwrap();
        if count == last && open == 0 {
            return;
        }
        last = count;
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
}

async fn calls(
    pool: &PgPool,
    org: OrganizationId,
) -> Vec<(String, String, String, Option<String>)> {
    settled(pool, org).await;
    sqlx::query_as(
        "SELECT server, tool, outcome, error_code FROM gateway.mcp_tool_call
         WHERE organization_id = $1 ORDER BY started_at, id",
    )
    .bind(org.0)
    .fetch_all(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn agents_reach_approved_tools_through_the_mcp_gateway() {
    let Some(app_url) = database_url() else {
        return;
    };
    let pool = PgPoolOptions::new()
        .max_connections(4)
        .connect(&app_url)
        .await
        .unwrap();
    gateway::persistence::migrations::run(&pool).await.unwrap();

    let alpha = Fake::new("alpha", "authorization", ALPHA_SECRET, false);
    let beta = Fake::new("beta", "x-api-key", BETA_SECRET, true);
    let gamma = Fake::new("gamma", "authorization", "unused", false);
    let alpha_base = fake_server(alpha.clone()).await;
    let beta_base = fake_server(beta.clone()).await;
    // Not on the operator's list: the egress guard refuses plain HTTP to a
    // loopback address.
    let gamma_base = fake_server(gamma.clone()).await;

    let vars = [
        ("DATABASE_URL", app_url.clone()),
        ("GATEWAY_PROFILE", "api".to_owned()),
        ("BIND_ADDR", "127.0.0.1:0".to_owned()),
        ("API_KEY_PEPPER", PEPPER.to_owned()),
        ("GATEWAY_CREDENTIAL_ENCRYPTION_KEY", "A".repeat(43)),
        (
            "GATEWAY_INSTANCE_ID",
            format!("mcp-test-{}", Uuid::new_v4().simple()),
        ),
        ("GATEWAY_CONFIG_POLL_SECONDS", "1".to_owned()),
        (
            "GATEWAY_MCP_PRIVATE_ENDPOINTS",
            format!("{alpha_base},{beta_base}"),
        ),
        ("GATEWAY_MCP_MAX_REQUEST_BYTES", "4096".to_owned()),
        ("GATEWAY_MCP_MAX_MESSAGE_BYTES", "16384".to_owned()),
        ("GATEWAY_MCP_MAX_RESPONSE_BYTES", "65536".to_owned()),
        ("GATEWAY_MCP_CALL_TIMEOUT_SECONDS", "2".to_owned()),
    ];
    let config = AppConfig::from_lookup(GatewayCommand::Run, &|name: &str| {
        vars.iter()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| value.clone())
    })
    .unwrap();
    let state = gateway::application::connect(&config).await.unwrap();
    let base = serve(gateway::transport::router(state.clone())).await;

    // An organization, its administrator, and three keys of one service
    // account: two with `mcp`, one with only `inference`.
    let identity = IdentityStore::new(
        pool.clone(),
        ApiKeyPepper::from_bytes(PEPPER.as_bytes()).unwrap(),
    );
    let org = identity
        .create_organization(
            &format!("mcp-{}", Uuid::new_v4().simple()),
            "MCP gateway test",
        )
        .await
        .unwrap()
        .id;
    let owner = seed_admin(&pool, &identity, org).await;
    let account = identity
        .create_service_account(org, owner, None, "agents")
        .await
        .unwrap()
        .id;
    let key = |scopes: &'static [ApiKeyScope]| {
        let identity = identity.clone();
        async move {
            identity
                .create_api_key(org, account, scopes, None, owner)
                .await
                .unwrap()
                .bearer
        }
    };
    let mcp_key = key(&[ApiKeyScope::Mcp]).await;
    let other_mcp_key = key(&[ApiKeyScope::Mcp]).await;
    let inference_key = key(&[ApiKeyScope::Inference]).await;

    let crypto = AuthCrypto::new(b"mcp-gateway-test-session-hmac-key-32", &[5_u8; 32]).unwrap();
    let router = gateway::transport::catalog_admin::router_with_mcp(
        AuthStore::new(pool.clone()),
        AdminStore::new(pool.clone()),
        Some(crypto.clone()),
        CatalogAdminStore::new(pool.clone()),
        ProviderCredentialStore::new(pool.clone()),
        state.credential_cipher().cloned(),
        Some(state.mcp()),
    )
    .merge(gateway::transport::mcp_admin::router(
        AuthStore::new(pool.clone()),
        Some(crypto.clone()),
        McpAdminService::new(AdminStore::new(pool.clone()), state.mcp()),
    ));
    let admin = Admin {
        router,
        session: session(&pool, &crypto, owner).await,
        org,
    };
    let alpha_server = json!({"name": "alpha", "url": format!("{alpha_base}/mcp"),
                              "auth": "bearer", "credential": "mcp-alpha"});
    let beta_server = json!({"name": "beta", "url": format!("{beta_base}/mcp"),
                             "auth": "header", "header_name": "x-api-key",
                             "credential": "mcp-beta"});

    // The egress guard refuses a release naming a server it may not reach.
    let gamma_server = json!({"name": "gamma", "url": format!("{gamma_base}/mcp"),
                              "auth": "none"});
    let (status, body) = admin
        .send(
            Method::POST,
            "releases",
            Some("create-gamma"),
            None,
            Some(&manifest("mcp-0", json!([alpha_server, gamma_server]))),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], "invalid_manifest");
    assert!(
        body["detail"].as_str().unwrap().contains("`gamma`")
            && body["detail"].as_str().unwrap().contains("egress guard"),
        "{body}"
    );

    // A release with two servers, their credentials, activated.
    let (status, release) = admin
        .send(
            Method::POST,
            "releases",
            Some("create-1"),
            None,
            Some(&manifest("mcp-1", json!([alpha_server, beta_server]))),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{release}");
    let release_id = release["id"].as_str().unwrap().to_owned();
    // The stored release gives its servers back, as releases built from it
    // (automatic offers, price adoption) need.
    let (status, stored) = admin
        .send(
            Method::GET,
            &format!("releases/{release_id}/manifest"),
            None,
            None,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{stored}");
    assert_eq!(stored["mcp_servers"], json!([alpha_server, beta_server]));
    for (credential, secret) in [("mcp-alpha", ALPHA_SECRET), ("mcp-beta", BETA_SECRET)] {
        // An MCP server's credential is one api_key, nothing else.
        let (status, body) = admin
            .send(
                Method::PUT,
                &format!("credentials/{credential}"),
                Some(&format!("bad-{credential}")),
                Some("*"),
                Some(&json!({"api_key": secret, "region": "us-east-1"})),
            )
            .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
        let (status, body) = admin
            .send(
                Method::PUT,
                &format!("credentials/{credential}"),
                Some(&format!("set-{credential}")),
                Some("*"),
                Some(&json!({"api_key": secret})),
            )
            .await;
        assert!(status.is_success(), "{status} {body}");
        assert_eq!(body["family"], "mcp", "{body}");
        assert!(!body.to_string().contains(secret));
    }
    let (status, body) = admin
        .send(
            Method::POST,
            &format!("releases/{release_id}/activate"),
            Some("activate-1"),
            Some("\"v0\""),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let agent = Agent {
        client: gateway::tls::http_client(),
        base: base.clone(),
        key: mcp_key.clone(),
    };

    // Before any approval the agent connects but sees and calls nothing.
    let session_a = agent.initialize("alpha").await;
    // Resources and prompts have no approval of their own: not passed on.
    for method in ["resources/list", "prompts/get"] {
        let refused = agent
            .post(
                "alpha",
                Some(&session_a),
                &json!({"jsonrpc": "2.0", "id": 7, "method": method, "params": {}}),
            )
            .await;
        assert_eq!(refused.status, 200, "{}", refused.raw);
        assert_eq!(
            refused.messages[0]["error"]["code"], -32601,
            "{}",
            refused.raw
        );
        assert_eq!(reason(&refused.messages[0]), "method_not_served");
    }
    assert!(agent.list("alpha", &session_a).await.is_empty());
    let (response, _) = agent.call("alpha", &session_a, "echo").await;
    assert_eq!(response["error"]["code"], -32602, "{response}");
    assert_eq!(reason(&response), "tool_not_approved");
    assert!(alpha.calls().is_empty());

    // Discovery: both pages of tools/list, stored as a snapshot.
    let (status, servers) = admin
        .send(Method::GET, "mcp-servers", None, None, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{servers}");
    assert_eq!(servers["data"].as_array().unwrap().len(), 2, "{servers}");
    assert!(servers["data"][0]["approved_at"].is_null());
    let (status, view) = admin
        .send(Method::GET, "mcp-servers/alpha/tools", None, None, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert!(
        view["latest"].is_null() && view["drift"].is_null(),
        "{view}"
    );
    let (status, discovery) = admin
        .send(
            Method::POST,
            "mcp-servers/alpha/discover",
            Some("discover-alpha-1"),
            None,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{discovery}");
    assert_eq!(discovery["tool_count"], 5, "{discovery}");
    assert_eq!(discovery["protocol_version"], "2025-06-18");
    assert_eq!(discovery["server_info"]["name"], "alpha");
    assert!(
        discovery["tools"][0]["input_schema_digest"]
            .as_str()
            .unwrap()
            .len()
            == 64
    );
    let alpha_snapshot = discovery["id"].as_str().unwrap().to_owned();
    // The same key replays the snapshot rather than discovering again.
    let (status, replay) = admin
        .send(
            Method::POST,
            "mcp-servers/alpha/discover",
            Some("discover-alpha-1"),
            None,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{replay}");
    assert_eq!(replay["id"], discovery["id"]);
    let (status, view) = admin
        .send(Method::GET, "mcp-servers/alpha/tools", None, None, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert!(view["approved"].is_null());
    assert_eq!(
        view["drift"]["added"].as_array().unwrap().len(),
        5,
        "{view}"
    );
    // Unknown servers and snapshots.
    let (status, _) = admin
        .send(
            Method::POST,
            "mcp-servers/nope/discover",
            Some("discover-nope"),
            None,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = admin
        .send(
            Method::POST,
            "mcp-servers/alpha/approve",
            Some("approve-unknown"),
            None,
            Some(&json!({"snapshot_id": Uuid::new_v4()})),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    for (server, snapshot) in [("alpha", Some(alpha_snapshot.clone())), ("beta", None)] {
        let snapshot = match snapshot {
            Some(snapshot) => snapshot,
            None => {
                let (status, discovery) = admin
                    .send(
                        Method::POST,
                        &format!("mcp-servers/{server}/discover"),
                        Some(&format!("discover-{server}-1")),
                        None,
                        None,
                    )
                    .await;
                assert_eq!(status, StatusCode::CREATED, "{discovery}");
                discovery["id"].as_str().unwrap().to_owned()
            }
        };
        let (status, approval) = admin
            .send(
                Method::POST,
                &format!("mcp-servers/{server}/approve"),
                Some(&format!("approve-{server}-1")),
                None,
                Some(&json!({"snapshot_id": snapshot})),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{approval}");
        assert_eq!(approval["snapshot_id"], json!(snapshot));
    }
    let (status, view) = admin
        .send(Method::GET, "mcp-servers/alpha/tools", None, None, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(view["approved"]["id"], json!(alpha_snapshot));
    assert_eq!(
        view["drift"],
        json!({"added": [], "removed": [], "changed": []})
    );
    let audited: Vec<String> = sqlx::query_scalar(
        "SELECT action FROM gateway.audit_event
         WHERE organization_id = $1 AND entity_type = 'mcp_server' ORDER BY occurred_at",
    )
    .bind(org.0)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        audited,
        [
            "mcp_server.discovered",
            "mcp_server.approved",
            "mcp_server.discovered",
            "mcp_server.approved"
        ]
    );

    // Approved: listed and called through one key, on both servers.
    let all = ["ask", "big", "broken", "echo", "slow"];
    assert_eq!(agent.list("alpha", &session_a).await, all);
    let (response, _) = agent.call("alpha", &session_a, "echo").await;
    assert_eq!(
        response["result"]["content"][0]["text"], "called echo",
        "{response}"
    );
    let (response, _) = agent.call("alpha", &session_a, "broken").await;
    assert_eq!(response["result"]["isError"], true, "{response}");
    // Bounds: a response larger than one message, and the call timeout.
    let (response, _) = agent.call("alpha", &session_a, "big").await;
    assert_eq!(response["error"]["code"], -32052, "{response}");
    assert_eq!(reason(&response), "response_too_large");
    let (response, _) = agent.call("alpha", &session_a, "slow").await;
    assert_eq!(response["error"]["code"], -32051, "{response}");
    assert_eq!(reason(&response), "timeout");
    assert_eq!(alpha.calls(), ["echo", "broken", "big", "slow"]);
    // A tools/call sent as a notification (no id) would skip every check:
    // refused, never sent.
    let notified = agent
        .post(
            "alpha",
            Some(&session_a),
            &json!({"jsonrpc": "2.0", "method": "tools/call",
                    "params": {"name": "echo", "arguments": {}}}),
        )
        .await;
    assert_eq!(notified.status, 400, "{}", notified.raw);
    assert_eq!(reason(&notified.messages[0]), "method_not_served");
    assert_eq!(alpha.calls().len(), 4);

    let session_b = agent.initialize("beta").await;
    let listing = agent
        .post(
            "beta",
            Some(&session_b),
            &json!({"jsonrpc": "2.0", "id": "list", "method": "tools/list"}),
        )
        .await;
    assert!(listing.content_type.starts_with("text/event-stream"));
    assert_eq!(agent.list("beta", &session_b).await, all);
    // A server request on the response stream passes to the client, and its
    // answer to the server.
    let (response, messages) = agent.call("beta", &session_b, "ask").await;
    assert_eq!(response["result"]["content"][0]["text"], "asked");
    assert_eq!(messages[0]["method"], "ping", "{messages:?}");
    let answered = agent
        .post(
            "beta",
            Some(&session_b),
            &json!({"jsonrpc": "2.0", "id": "srv-1", "result": {}}),
        )
        .await;
    assert_eq!(answered.status, 202, "{}", answered.raw);
    assert_eq!(beta.answers.lock().unwrap().len(), 1);
    // An event the gateway cannot read (nesting deeper than its parser
    // takes) is never passed on unfiltered.
    let mut deep = json!({"type": "string"});
    for _ in 0..200 {
        deep = json!({"type": "object", "properties": {"x": deep}});
    }
    beta.tools.lock().unwrap().insert(0, tool("deep", deep));
    let unreadable = agent
        .post(
            "beta",
            Some(&session_b),
            &json!({"jsonrpc": "2.0", "id": "unreadable", "method": "tools/list"}),
        )
        .await;
    assert!(!unreadable.raw.contains("\"deep\""), "{}", unreadable.raw);
    let last = unreadable.messages.last().expect("an error event");
    assert_eq!(last["error"]["code"], -32050, "{}", unreadable.raw);
    assert_eq!(reason(last), "unreadable_event");
    beta.tools.lock().unwrap().remove(0);
    // The upstream saw its own credential, never the agent's key.
    for fake in [&alpha, &beta] {
        let seen = fake.credentials_seen.lock().unwrap().clone();
        assert!(!seen.is_empty());
        assert!(seen.iter().all(|value| !value.contains("gw_")), "{seen:?}");
    }

    // Drift: the server changes echo's schema and adds a tool. The session's
    // listing drops both, and neither is called.
    {
        let mut tools = alpha.tools.lock().unwrap();
        tools[0] = tool("echo", object_schema("changed"));
        tools.push(tool("late", object_schema("x")));
    }
    assert_eq!(
        agent.list("alpha", &session_a).await,
        ["ask", "big", "broken", "slow"]
    );
    let before = alpha.calls().len();
    let (response, _) = agent.call("alpha", &session_a, "echo").await;
    assert_eq!(reason(&response), "tool_schema_changed", "{response}");
    let (response, _) = agent.call("alpha", &session_a, "late").await;
    assert_eq!(reason(&response), "tool_not_approved", "{response}");
    assert_eq!(
        alpha.calls().len(),
        before,
        "refused calls never reach the server"
    );
    // Rediscovery shows the drift; until it is approved a new session
    // refuses the changed tool too.
    let (status, rediscovery) = admin
        .send(
            Method::POST,
            "mcp-servers/alpha/discover",
            Some("discover-alpha-2"),
            None,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{rediscovery}");
    let (_, view) = admin
        .send(Method::GET, "mcp-servers/alpha/tools", None, None, None)
        .await;
    assert_eq!(
        view["drift"],
        json!({"added": ["late"], "removed": [], "changed": ["echo"]}),
        "{view}"
    );
    let fresh = agent.initialize("alpha").await;
    let (response, _) = agent.call("alpha", &fresh, "echo").await;
    assert_eq!(reason(&response), "tool_schema_changed", "{response}");
    assert_eq!(alpha.calls().len(), before);
    let (status, _) = admin
        .send(
            Method::POST,
            "mcp-servers/alpha/approve",
            Some("approve-alpha-2"),
            None,
            Some(&json!({"snapshot_id": rediscovery["id"]})),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (response, _) = agent.call("alpha", &fresh, "echo").await;
    assert_eq!(
        response["result"]["content"][0]["text"], "called echo",
        "{response}"
    );
    let (response, _) = agent.call("alpha", &fresh, "late").await;
    assert_eq!(
        response["result"]["content"][0]["text"], "called late",
        "{response}"
    );
    // The session that saw echo drift before the approval is restored by
    // it too: its drift record was against the old approval.
    assert!(
        agent
            .list("alpha", &session_a)
            .await
            .contains(&"echo".to_owned())
    );
    let (response, _) = agent.call("alpha", &session_a, "echo").await;
    assert_eq!(
        response["result"]["content"][0]["text"], "called echo",
        "{response}"
    );

    // Keys: one without `mcp` is refused; an `mcp` key reaches nothing else.
    let refused = Agent {
        client: gateway::tls::http_client(),
        base: base.clone(),
        key: inference_key.clone(),
    }
    .post(
        "alpha",
        None,
        &json!({"jsonrpc": "2.0", "id": 0, "method": "initialize", "params": {}}),
    )
    .await;
    assert_eq!(refused.status, 403, "{}", refused.raw);
    assert!(refused.content_type.starts_with("application/problem+json"));
    assert_eq!(refused.messages[0]["code"], "insufficient_scope");
    // A service account that requires its end users named requires them
    // on MCP requests too.
    let named_account = identity
        .create_service_account(org, owner, None, "named-agents")
        .await
        .unwrap()
        .id;
    sqlx::query(
        "INSERT INTO gateway.end_user_setting
             (service_account_id, organization_id, id, currency, requirement)
         VALUES ($1, $2, $3, 'USD', 'required')",
    )
    .bind(named_account.0)
    .bind(org.0)
    .bind(Uuid::new_v4())
    .execute(&pool)
    .await
    .unwrap();
    let named_key = identity
        .create_api_key(org, named_account, &[ApiKeyScope::Mcp], None, owner)
        .await
        .unwrap()
        .bearer;
    let initialize = json!({"jsonrpc": "2.0", "id": 0, "method": "initialize", "params": {
        "protocolVersion": "2025-06-18", "capabilities": {},
        "clientInfo": {"name": "test", "version": "1"}}});
    let unnamed = gateway::tls::http_client()
        .post(format!("{base}/api/mcp/v1/alpha"))
        .bearer_auth(&named_key)
        .header("accept", "application/json, text/event-stream")
        .json(&initialize)
        .send()
        .await
        .unwrap();
    assert_eq!(unnamed.status(), 400);
    let body: Value = unnamed.json().await.unwrap();
    assert_eq!(body["code"], "end_user_required");
    let named = gateway::tls::http_client()
        .post(format!("{base}/api/mcp/v1/alpha"))
        .bearer_auth(&named_key)
        .header("accept", "application/json, text/event-stream")
        .header("gateway-end-user", "user-1")
        .json(&initialize)
        .send()
        .await
        .unwrap();
    assert_eq!(named.status(), 200);
    let models = gateway::tls::http_client()
        .get(format!("{base}/api/inference/v1/models"))
        .bearer_auth(&mcp_key)
        .send()
        .await
        .unwrap();
    assert_eq!(models.status(), 403);

    // Sessions are the key's own.
    let other = Agent {
        client: gateway::tls::http_client(),
        base: base.clone(),
        key: other_mcp_key.clone(),
    };
    let stolen = other
        .post(
            "alpha",
            Some(&fresh),
            &json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}),
        )
        .await;
    assert_eq!(stolen.status, 404, "{}", stolen.raw);
    assert_eq!(stolen.messages[0]["code"], "mcp_session_not_found");
    // A session opened at one URL is not used once the server is elsewhere
    // (as a new release that moves it leaves it).
    let moved = agent.initialize("alpha").await;
    sqlx::query(
        "UPDATE gateway.mcp_session SET url = url || '/moved'
         WHERE id = (SELECT id FROM gateway.mcp_session
                     WHERE organization_id = $1 AND server = 'alpha'
                     ORDER BY created_at DESC LIMIT 1)",
    )
    .bind(org.0)
    .execute(&pool)
    .await
    .unwrap();
    let relocated = agent
        .post(
            "alpha",
            Some(&moved),
            &json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}),
        )
        .await;
    assert_eq!(relocated.status, 404, "{}", relocated.raw);
    assert_eq!(relocated.messages[0]["code"], "mcp_session_not_found");
    // A session from one server is not another's.
    let crossed = agent
        .post(
            "beta",
            Some(&fresh),
            &json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}),
        )
        .await;
    assert_eq!(crossed.status, 404, "{}", crossed.raw);
    let missing = agent
        .post(
            "alpha",
            None,
            &json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}),
        )
        .await;
    assert_eq!(missing.status, 400);
    assert_eq!(missing.messages[0]["code"], "mcp_session_required");
    let unknown = agent
        .post(
            "nope",
            None,
            &json!({"jsonrpc": "2.0", "id": 0, "method": "initialize", "params": {}}),
        )
        .await;
    assert_eq!(unknown.status, 404);
    assert_eq!(unknown.messages[0]["code"], "mcp_server_not_found");

    // One message per POST, within the request bound; no GET stream.
    let batch = agent
        .post(
            "alpha",
            Some(&fresh),
            &json!([{"jsonrpc": "2.0", "id": 1, "method": "tools/list"}]),
        )
        .await;
    assert_eq!(batch.status, 400, "{}", batch.raw);
    assert_eq!(batch.messages[0]["error"]["code"], -32600);
    assert_eq!(reason(&batch.messages[0]), "batch_refused");
    let garbled = agent.post_raw("alpha", Some(&fresh), "{nope".into()).await;
    assert_eq!(garbled.status, 400);
    assert_eq!(garbled.messages[0]["error"]["code"], -32700);
    let large = agent
        .post(
            "alpha",
            Some(&fresh),
            &json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                    "params": {"name": "echo", "arguments": {"text": "y".repeat(5000)}}}),
        )
        .await;
    assert_eq!(large.status, 413, "{}", large.raw);
    assert_eq!(large.messages[0]["code"], "request_too_large");
    let get = gateway::tls::http_client()
        .get(format!("{base}/api/mcp/v1/alpha"))
        .bearer_auth(&mcp_key)
        .header("mcp-session-id", &fresh)
        .send()
        .await
        .unwrap();
    assert_eq!(get.status(), 405);
    assert_eq!(get.headers()["allow"], "POST, DELETE");

    // DELETE ends the session here and upstream.
    let upstream_sessions = alpha.sessions.lock().unwrap().len();
    let deleted = gateway::tls::http_client()
        .delete(format!("{base}/api/mcp/v1/alpha"))
        .bearer_auth(&mcp_key)
        .header("mcp-session-id", &fresh)
        .send()
        .await
        .unwrap();
    assert_eq!(deleted.status(), 204);
    assert_eq!(alpha.sessions.lock().unwrap().len(), upstream_sessions - 1);
    let after = agent
        .post(
            "alpha",
            Some(&fresh),
            &json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}),
        )
        .await;
    assert_eq!(after.status, 404);

    // An idle session expires.
    sqlx::query(
        "UPDATE gateway.mcp_session SET last_used_at = now() - interval '2 hours'
         WHERE organization_id = $1 AND ended_at IS NULL AND server = 'beta'",
    )
    .bind(org.0)
    .execute(&pool)
    .await
    .unwrap();
    let expired = agent
        .post(
            "beta",
            Some(&session_b),
            &json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}),
        )
        .await;
    assert_eq!(expired.status, 404, "{}", expired.raw);
    let ends: Vec<Option<String>> = sqlx::query_scalar(
        "SELECT end_reason FROM gateway.mcp_session WHERE organization_id = $1 ORDER BY created_at",
    )
    .bind(org.0)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert!(ends.contains(&Some("expired".into())), "{ends:?}");
    assert!(ends.contains(&Some("deleted".into())), "{ends:?}");

    // Every call recorded with its outcome; none with arguments.
    let recorded = calls(&pool, org).await;
    let summary: Vec<(&str, &str, &str, Option<&str>)> = recorded
        .iter()
        .map(|(server, tool, outcome, code)| {
            (
                server.as_str(),
                tool.as_str(),
                outcome.as_str(),
                code.as_deref(),
            )
        })
        .collect();
    assert_eq!(
        summary,
        [
            ("alpha", "echo", "refused", Some("tool_not_approved")),
            ("alpha", "echo", "ok", None),
            ("alpha", "broken", "tool_error", Some("is_error")),
            (
                "alpha",
                "big",
                "upstream_failure",
                Some("response_too_large")
            ),
            ("alpha", "slow", "timeout", Some("timeout")),
            ("beta", "ask", "ok", None),
            ("alpha", "echo", "refused", Some("tool_schema_changed")),
            ("alpha", "late", "refused", Some("tool_not_approved")),
            ("alpha", "echo", "refused", Some("tool_schema_changed")),
            ("alpha", "echo", "ok", None),
            ("alpha", "late", "ok", None),
            ("alpha", "echo", "ok", None),
        ]
    );
    let keyed: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM gateway.mcp_tool_call c
         JOIN gateway.api_key k ON k.id = c.api_key_id
         WHERE c.organization_id = $1 AND c.service_account_id = $2",
    )
    .bind(org.0)
    .bind(account.0)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(keyed, recorded.len() as i64);
    let metrics = gateway::metrics::global().render();
    assert!(
        metrics.contains(
            "gateway_mcp_tool_calls_total{server=\"alpha\",tool=\"other\",outcome=\"refused\"}"
        ),
        "unapproved names share one label"
    );

    // Snapshots and records are never changed.
    let changed = sqlx::query(
        "UPDATE gateway.mcp_tool_snapshot SET tool_count = 0 WHERE organization_id = $1",
    )
    .bind(org.0)
    .execute(&pool)
    .await;
    assert!(changed.is_err());
    pool.close().await;
}

/// The data-plane profile serves the MCP gateway with its own database
/// role: it reads servers, approvals and credentials, and writes sessions
/// and call records, and nothing more.
#[tokio::test]
async fn the_data_plane_serves_the_mcp_gateway_with_its_role() {
    let Some(app_url) = database_url() else {
        return;
    };
    let Ok(data_plane_url) = std::env::var("GATEWAY_TEST_DATA_PLANE_DATABASE_URL") else {
        if std::env::var_os("CI").is_some() || std::env::var_os("GITHUB_ACTIONS").is_some() {
            panic!("GATEWAY_TEST_DATA_PLANE_DATABASE_URL must be set in CI");
        }
        return;
    };
    let pool = PgPoolOptions::new()
        .max_connections(4)
        .connect(&app_url)
        .await
        .unwrap();
    gateway::persistence::migrations::run(&pool).await.unwrap();
    let alpha = Fake::new("alpha", "authorization", ALPHA_SECRET, false);
    let alpha_base = fake_server(alpha.clone()).await;
    let config = |url: &str, profile: &str| {
        let vars = [
            ("DATABASE_URL", url.to_owned()),
            ("GATEWAY_PROFILE", profile.to_owned()),
            ("BIND_ADDR", "127.0.0.1:0".to_owned()),
            ("API_KEY_PEPPER", PEPPER.to_owned()),
            ("GATEWAY_CREDENTIAL_ENCRYPTION_KEY", "A".repeat(43)),
            (
                "GATEWAY_INSTANCE_ID",
                format!("mcp-test-{}", Uuid::new_v4().simple()),
            ),
            ("GATEWAY_CONFIG_POLL_SECONDS", "1".to_owned()),
            ("GATEWAY_MCP_PRIVATE_ENDPOINTS", alpha_base.clone()),
            // The read timeout runs out long before the call's deadline.
            ("GATEWAY_MCP_READ_TIMEOUT_SECONDS", "1".to_owned()),
        ];
        AppConfig::from_lookup(GatewayCommand::Run, &|name: &str| {
            vars.iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| value.clone())
        })
        .unwrap()
    };
    let control = gateway::application::connect(&config(&app_url, "api"))
        .await
        .unwrap();

    let identity = IdentityStore::new(
        pool.clone(),
        ApiKeyPepper::from_bytes(PEPPER.as_bytes()).unwrap(),
    );
    let org = identity
        .create_organization(
            &format!("mcp-dp-{}", Uuid::new_v4().simple()),
            "MCP data plane test",
        )
        .await
        .unwrap()
        .id;
    let owner = seed_admin(&pool, &identity, org).await;
    let account = identity
        .create_service_account(org, owner, None, "agents")
        .await
        .unwrap()
        .id;
    let mcp_key = identity
        .create_api_key(org, account, &[ApiKeyScope::Mcp], None, owner)
        .await
        .unwrap()
        .bearer;
    let crypto = AuthCrypto::new(b"mcp-gateway-test-session-hmac-key-32", &[6_u8; 32]).unwrap();
    let admin = Admin {
        router: gateway::transport::catalog_admin::router_with_mcp(
            AuthStore::new(pool.clone()),
            AdminStore::new(pool.clone()),
            Some(crypto.clone()),
            CatalogAdminStore::new(pool.clone()),
            ProviderCredentialStore::new(pool.clone()),
            control.credential_cipher().cloned(),
            Some(control.mcp()),
        )
        .merge(gateway::transport::mcp_admin::router(
            AuthStore::new(pool.clone()),
            Some(crypto.clone()),
            McpAdminService::new(AdminStore::new(pool.clone()), control.mcp()),
        )),
        session: session(&pool, &crypto, owner).await,
        org,
    };
    let server = json!({"name": "alpha", "url": format!("{alpha_base}/mcp"),
                        "auth": "bearer", "credential": "mcp-alpha"});
    let (status, release) = admin
        .send(
            Method::POST,
            "releases",
            Some("dp-create"),
            None,
            Some(&manifest("mcp-dp", json!([server]))),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{release}");
    let (status, body) = admin
        .send(
            Method::PUT,
            "credentials/mcp-alpha",
            Some("dp-credential"),
            Some("*"),
            Some(&json!({"api_key": ALPHA_SECRET})),
        )
        .await;
    assert!(status.is_success(), "{status} {body}");
    let (status, body) = admin
        .send(
            Method::POST,
            &format!("releases/{}/activate", release["id"].as_str().unwrap()),
            Some("dp-activate"),
            Some("\"v0\""),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, discovery) = admin
        .send(
            Method::POST,
            "mcp-servers/alpha/discover",
            Some("dp-discover"),
            None,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{discovery}");
    let (status, _) = admin
        .send(
            Method::POST,
            "mcp-servers/alpha/approve",
            Some("dp-approve"),
            None,
            Some(&json!({"snapshot_id": discovery["id"]})),
        )
        .await;
    assert_eq!(status, StatusCode::OK);

    let data_plane = gateway::application::connect(&config(&data_plane_url, "data-plane"))
        .await
        .unwrap();
    let agent = Agent {
        client: gateway::tls::http_client(),
        base: serve(gateway::transport::data_plane_router(data_plane)).await,
        key: mcp_key,
    };
    let session_id = agent.initialize("alpha").await;
    assert_eq!(
        agent.list("alpha", &session_id).await,
        ["ask", "big", "broken", "echo", "slow"]
    );
    alpha.tools.lock().unwrap()[0] = tool("echo", object_schema("changed"));
    // The drift this listing shows is written to the session.
    assert_eq!(
        agent.list("alpha", &session_id).await,
        ["ask", "big", "broken", "slow"]
    );
    let (response, _) = agent.call("alpha", &session_id, "echo").await;
    assert_eq!(reason(&response), "tool_schema_changed", "{response}");
    let (response, _) = agent.call("alpha", &session_id, "broken").await;
    assert_eq!(response["result"]["isError"], true, "{response}");
    // A read timeout is a timeout, not a server failure.
    let (response, _) = agent.call("alpha", &session_id, "slow").await;
    assert_eq!(response["error"]["code"], -32051, "{response}");
    assert_eq!(reason(&response), "timeout");
    assert_eq!(alpha.calls(), ["broken", "slow"]);
    let deleted = gateway::tls::http_client()
        .delete(format!("{}/api/mcp/v1/alpha", agent.base))
        .bearer_auth(&agent.key)
        .header("mcp-session-id", &session_id)
        .send()
        .await
        .unwrap();
    assert_eq!(deleted.status(), 204);

    settled(&pool, org).await;
    let recorded: Vec<(String, String, Option<String>)> = sqlx::query_as(
        "SELECT tool, outcome, error_code FROM gateway.mcp_tool_call
         WHERE organization_id = $1 ORDER BY started_at, id",
    )
    .bind(org.0)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        recorded,
        [
            (
                "echo".to_owned(),
                "refused".to_owned(),
                Some("tool_schema_changed".to_owned())
            ),
            (
                "broken".to_owned(),
                "tool_error".to_owned(),
                Some("is_error".to_owned())
            ),
            (
                "slow".to_owned(),
                "timeout".to_owned(),
                Some("timeout".to_owned())
            ),
        ]
    );
    let (drifted, end): (Vec<String>, Option<String>) = sqlx::query_as(
        "SELECT drifted_tools, end_reason FROM gateway.mcp_session WHERE organization_id = $1",
    )
    .bind(org.0)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(drifted.len(), 1, "{drifted:?}");
    assert!(drifted[0].ends_with(":echo"), "{drifted:?}");
    assert_eq!(end.as_deref(), Some("deleted"));
    pool.close().await;
}

/// The server's policy (D-044) against one fake server: access by service
/// account and team, tools filtered and refused, per-tool rate and
/// concurrency limits, priced calls reserved and settled against a budget
/// (and refused over it), traces with content only where the organization's
/// policy keeps it, the calls list, and the sweep.
#[tokio::test]
async fn server_policies_govern_access_limits_prices_and_traces() {
    let Some(app_url) = database_url() else {
        return;
    };
    let pool = PgPoolOptions::new()
        .max_connections(4)
        .connect(&app_url)
        .await
        .unwrap();
    gateway::persistence::migrations::run(&pool).await.unwrap();
    let alpha = Fake::new("alpha", "authorization", ALPHA_SECRET, false);
    let alpha_base = fake_server(alpha.clone()).await;
    let vars = [
        ("DATABASE_URL", app_url.clone()),
        ("GATEWAY_PROFILE", "api".to_owned()),
        ("BIND_ADDR", "127.0.0.1:0".to_owned()),
        ("API_KEY_PEPPER", PEPPER.to_owned()),
        ("GATEWAY_CREDENTIAL_ENCRYPTION_KEY", "A".repeat(43)),
        (
            "GATEWAY_INSTANCE_ID",
            format!("mcp-test-{}", Uuid::new_v4().simple()),
        ),
        ("GATEWAY_CONFIG_POLL_SECONDS", "1".to_owned()),
        ("GATEWAY_MCP_PRIVATE_ENDPOINTS", alpha_base.clone()),
        ("GATEWAY_MCP_CALL_TIMEOUT_SECONDS", "10".to_owned()),
    ];
    let config = AppConfig::from_lookup(GatewayCommand::Run, &|name: &str| {
        vars.iter()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| value.clone())
    })
    .unwrap();
    let state = gateway::application::connect(&config).await.unwrap();
    let base = serve(gateway::transport::router(state.clone())).await;

    // Three service accounts: one named by the policy, one in a team it
    // names, one it names neither way.
    let identity = IdentityStore::new(
        pool.clone(),
        ApiKeyPepper::from_bytes(PEPPER.as_bytes()).unwrap(),
    );
    let org = identity
        .create_organization(
            &format!("mcp-policy-{}", Uuid::new_v4().simple()),
            "MCP policy test",
        )
        .await
        .unwrap()
        .id;
    let owner = seed_admin(&pool, &identity, org).await;
    let team = identity.create_team(org, "tooling").await.unwrap().id;
    identity
        .add_team_membership(org, team, owner, MembershipRole::Owner)
        .await
        .unwrap();
    let named = identity
        .create_service_account(org, owner, None, "named")
        .await
        .unwrap()
        .id;
    let teamed = identity
        .create_service_account(org, owner, Some(team), "teamed")
        .await
        .unwrap()
        .id;
    let outsider = identity
        .create_service_account(org, owner, None, "outsider")
        .await
        .unwrap()
        .id;
    // An account whose end users have a plan in another currency than an
    // unpriced call's.
    let euro = identity
        .create_service_account(org, owner, None, "euro")
        .await
        .unwrap()
        .id;
    let agent_of = |account| {
        let identity = identity.clone();
        let base = base.clone();
        async move {
            Agent {
                client: gateway::tls::http_client(),
                base,
                key: identity
                    .create_api_key(org, account, &[ApiKeyScope::Mcp], None, owner)
                    .await
                    .unwrap()
                    .bearer,
            }
        }
    };
    let agent = agent_of(named).await;
    let team_agent = agent_of(teamed).await;
    let outsider_agent = agent_of(outsider).await;

    let crypto = AuthCrypto::new(b"mcp-gateway-test-session-hmac-key-32", &[7_u8; 32]).unwrap();
    let admin = Admin {
        router: gateway::transport::catalog_admin::router_with_mcp(
            AuthStore::new(pool.clone()),
            AdminStore::new(pool.clone()),
            Some(crypto.clone()),
            CatalogAdminStore::new(pool.clone()),
            ProviderCredentialStore::new(pool.clone()),
            state.credential_cipher().cloned(),
            Some(state.mcp()),
        )
        .merge(gateway::transport::mcp_admin::router(
            AuthStore::new(pool.clone()),
            Some(crypto.clone()),
            McpAdminService::new(AdminStore::new(pool.clone()), state.mcp()),
        )),
        session: session(&pool, &crypto, owner).await,
        org,
    };
    let server = json!({"name": "alpha", "url": format!("{alpha_base}/mcp"),
                        "auth": "bearer", "credential": "mcp-alpha"});
    let (status, release) = admin
        .send(
            Method::POST,
            "releases",
            Some("policy-create"),
            None,
            Some(&manifest("mcp-policy", json!([server]))),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{release}");
    let (status, body) = admin
        .send(
            Method::PUT,
            "credentials/mcp-alpha",
            Some("policy-credential"),
            Some("*"),
            Some(&json!({"api_key": ALPHA_SECRET})),
        )
        .await;
    assert!(status.is_success(), "{status} {body}");
    let (status, body) = admin
        .send(
            Method::POST,
            &format!("releases/{}/activate", release["id"].as_str().unwrap()),
            Some("policy-activate"),
            Some("\"v0\""),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, discovery) = admin
        .send(
            Method::POST,
            "mcp-servers/alpha/discover",
            Some("policy-discover"),
            None,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{discovery}");
    let (status, _) = admin
        .send(
            Method::POST,
            "mcp-servers/alpha/approve",
            Some("policy-approve"),
            None,
            Some(&json!({"snapshot_id": discovery["id"]})),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    // The organization traces the named account's requests with content,
    // and nobody else's.
    sqlx::query(
        "INSERT INTO gateway.organization_trace_policy
             (organization_id, id, mode, service_account_ids, content)
         VALUES ($1, gen_random_uuid(), 'selected', ARRAY[$2]::UUID[], true)",
    )
    .bind(org.0)
    .bind(named.0)
    .execute(&pool)
    .await
    .unwrap();

    // No policy: open to every mcp key, as in M1; shown at version 0.
    let (status, unset) = admin
        .send(Method::GET, "mcp-servers/alpha/policy", None, None, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{unset}");
    assert_eq!(unset["version"], 0);
    assert!(unset["access"].is_null() && unset["prices"].is_null());
    let outsider_session = outsider_agent.initialize("alpha").await;
    assert_eq!(
        outsider_agent.list("alpha", &outsider_session).await,
        ["ask", "big", "broken", "echo", "slow"]
    );

    // A policy naming an account the organization does not have is refused.
    let (status, body) = admin
        .send(
            Method::PUT,
            "mcp-servers/alpha/policy",
            Some("policy-bad"),
            Some("*"),
            Some(&json!({"access": {"service_account_ids": [Uuid::new_v4()]}})),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], "invalid_mcp_policy");
    let policy = json!({
        "access": {"service_account_ids": [named.0], "team_ids": [team.0],
                   "tools": ["echo", "broken", "slow"]},
        "limits": {"default": {"calls_per_minute": 100},
                   "tools": {"echo": {"calls_per_minute": 2}, "slow": {"max_concurrent": 1}}},
        "prices": {"currency": "USD", "tools": {"broken": 25}},
    });
    let (status, set) = admin
        .send(
            Method::PUT,
            "mcp-servers/alpha/policy",
            Some("policy-set"),
            Some("*"),
            Some(&policy),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{set}");
    assert_eq!(set["version"], 1);
    assert_eq!(set["access"]["tools"], json!(["broken", "echo", "slow"]));
    // A stale version is refused.
    let (status, _) = admin
        .send(
            Method::PUT,
            "mcp-servers/alpha/policy",
            Some("policy-stale"),
            Some("\"v0\""),
            Some(&policy),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);

    // Access: the outsider is refused from initialize on, and its open
    // session too; the named and teamed accounts are let in.
    let refused = outsider_agent
        .post(
            "alpha",
            None,
            &json!({"jsonrpc": "2.0", "id": 0, "method": "initialize", "params": {}}),
        )
        .await;
    assert_eq!(refused.status, 403, "{}", refused.raw);
    assert_eq!(refused.messages[0]["code"], "mcp_server_not_permitted");
    let in_session = outsider_agent
        .post(
            "alpha",
            Some(&outsider_session),
            &json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}),
        )
        .await;
    assert_eq!(in_session.status, 403, "{}", in_session.raw);
    let session_a = agent.initialize("alpha").await;
    let session_t = team_agent.initialize("alpha").await;
    // Listings keep only the tools the policy permits; others are refused
    // without reaching the server.
    assert_eq!(
        agent.list("alpha", &session_a).await,
        ["broken", "echo", "slow"]
    );
    let (response, _) = agent.call("alpha", &session_a, "ask").await;
    assert_eq!(response["error"]["code"], -32602, "{response}");
    assert_eq!(reason(&response), "tool_not_permitted");
    assert!(alpha.calls().is_empty());

    // Rate: two echo calls a minute per account; the third is refused with
    // a retry hint, never sent. Another account has its own allowance.
    for _ in 0..2 {
        let (response, _) = agent.call("alpha", &session_a, "echo").await;
        assert_eq!(response["result"]["content"][0]["text"], "called echo");
    }
    let (response, _) = agent.call("alpha", &session_a, "echo").await;
    assert_eq!(response["error"]["code"], -32053, "{response}");
    assert_eq!(reason(&response), "rate_limited");
    let retry = response["error"]["data"]["retry_after_seconds"]
        .as_u64()
        .unwrap();
    assert!((1..=60).contains(&retry), "{response}");
    assert_eq!(alpha.calls(), ["echo", "echo"]);
    let (response, _) = team_agent.call("alpha", &session_t, "echo").await;
    assert_eq!(response["result"]["content"][0]["text"], "called echo");

    // Concurrency: one slow call at a time per account.
    let first = {
        let client = agent.client.clone();
        let url = format!("{}/api/mcp/v1/alpha", agent.base);
        let key = agent.key.clone();
        let session = session_a.clone();
        tokio::spawn(async move {
            client
                .post(url)
                .bearer_auth(key)
                .header("content-type", "application/json")
                .header("accept", "application/json, text/event-stream")
                .header("mcp-session-id", session)
                .body(
                    json!({"jsonrpc": "2.0", "id": 7, "method": "tools/call",
                           "params": {"name": "slow", "arguments": {}}})
                    .to_string(),
                )
                .send()
                .await
                .unwrap()
                .json::<Value>()
                .await
                .unwrap()
        })
    };
    tokio::time::sleep(Duration::from_millis(500)).await;
    let (response, _) = agent.call("alpha", &session_a, "slow").await;
    assert_eq!(response["error"]["code"], -32053, "{response}");
    assert_eq!(reason(&response), "concurrency_limited");
    assert_eq!(response["error"]["data"]["retry_after_seconds"], 1);
    let first = first.await.unwrap();
    assert_eq!(first["result"]["content"][0]["text"], "late", "{first}");
    // A call's place is free once its answer is back: the next one, sent at
    // once, is admitted.
    let (response, _) = agent.call("alpha", &session_a, "slow").await;
    assert_eq!(
        response["result"]["content"][0]["text"], "late",
        "{response}"
    );
    assert_eq!(alpha.calls(), ["echo", "echo", "echo", "slow", "slow"]);

    // Prices: no budget covers broken's price, so it is refused before it
    // is sent; with a budget it is reserved and settled at the price; once
    // the budget cannot pay it again it is refused. Unpriced calls cost
    // nothing and need no budget.
    let (response, _) = agent.call("alpha", &session_a, "broken").await;
    assert_eq!(response["error"]["code"], -32054, "{response}");
    assert_eq!(reason(&response), "budget_exceeded");
    assert_eq!(alpha.calls().len(), 5);
    let bucket = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO gateway.quota_bucket
             (id, organization_id, scope_kind, period_start, period_end, currency, limit_minor)
         VALUES ($1, $2, 'organization', now() - interval '1 day', now() + interval '1 day',
                 'USD', 40)",
    )
    .bind(bucket)
    .bind(org.0)
    .execute(&pool)
    .await
    .unwrap();
    let (response, _) = agent.call("alpha", &session_a, "broken").await;
    assert_eq!(response["result"]["isError"], true, "{response}");
    let (response, _) = agent.call("alpha", &session_a, "broken").await;
    assert_eq!(reason(&response), "budget_exceeded", "{response}");
    assert_eq!(alpha.calls().len(), 6);
    settled(&pool, org).await;
    let (reserved, consumed): (i64, i64) = sqlx::query_as(
        "SELECT reserved_minor, consumed_minor FROM gateway.quota_bucket WHERE id = $1",
    )
    .bind(bucket)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!((reserved, consumed), (0, 25));
    let charged: Vec<(String, String, Option<i64>, Option<i64>)> = sqlx::query_as(
        "SELECT r.deployment, r.model, u.amount_minor, u.calls
         FROM gateway.accounting_reservation r
         JOIN gateway.accounting_usage u ON u.reservation_id = r.id
         WHERE r.organization_id = $1 ORDER BY u.recorded_at",
    )
    .bind(org.0)
    .fetch_all(&pool)
    .await
    .unwrap();
    // Every call sent is settled, at its price: the echo calls, the slow
    // ones and broken at 25.
    assert_eq!(charged.len(), 6, "{charged:?}");
    assert!(
        charged
            .iter()
            .all(|(deployment, _, _, calls)| deployment == "mcp:alpha" && *calls == Some(1)),
        "{charged:?}"
    );
    let broken: Vec<_> = charged
        .iter()
        .filter(|(_, model, _, _)| model == "broken")
        .collect();
    assert_eq!(broken.len(), 1);
    assert_eq!(broken[0].2, Some(25));
    assert!(
        charged
            .iter()
            .filter(|(_, model, _, _)| model != "broken")
            .all(|(_, _, amount, _)| *amount == Some(0)),
        "{charged:?}"
    );
    // Refused calls were never reserved and cost nothing; a settled call's
    // record names its trace and charge.
    let records: Vec<(String, String, Option<String>, Option<Uuid>, Option<i64>)> = sqlx::query_as(
        "SELECT tool, outcome, error_code, trace_id, amount_minor
             FROM gateway.mcp_tool_call WHERE organization_id = $1 AND service_account_id = $2
             ORDER BY started_at, id",
    )
    .bind(org.0)
    .bind(named.0)
    .fetch_all(&pool)
    .await
    .unwrap();
    let summary: Vec<(&str, &str, Option<&str>, bool, Option<i64>)> = records
        .iter()
        .map(|(tool, outcome, code, trace, amount)| {
            (
                tool.as_str(),
                outcome.as_str(),
                code.as_deref(),
                trace.is_some(),
                *amount,
            )
        })
        .collect();
    assert_eq!(
        summary,
        [
            ("ask", "refused", Some("tool_not_permitted"), false, None),
            ("echo", "ok", None, true, Some(0)),
            ("echo", "ok", None, true, Some(0)),
            ("echo", "refused", Some("rate_limited"), false, None),
            ("slow", "ok", None, true, Some(0)),
            ("slow", "refused", Some("concurrency_limited"), false, None),
            ("slow", "ok", None, true, Some(0)),
            ("broken", "refused", Some("budget_exceeded"), false, None),
            ("broken", "tool_error", Some("is_error"), true, Some(25)),
            ("broken", "refused", Some("budget_exceeded"), false, None),
        ]
    );

    // Traces: every settled call has one, under the tool's name; content
    // is captured for the named account (the policy keeps it) and nothing
    // is kept for the team's account, which the policy does not trace.
    let traced: Vec<(Uuid, String, Option<String>, Option<i64>, Option<i64>)> = sqlx::query_as(
        "SELECT t.service_account_id, t.model, c.state, c.request_bytes, c.response_bytes
         FROM gateway.inference_trace t
         LEFT JOIN gateway.inference_trace_content c ON c.trace_id = t.id
         WHERE t.organization_id = $1 ORDER BY t.recorded_at",
    )
    .bind(org.0)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(traced.len(), 6, "{traced:?}");
    for (account, model, state, request, response) in &traced {
        if *account == named.0 {
            // No trace store in this test: the content was captured and
            // measured, and is marked unavailable rather than stored.
            assert_eq!(state.as_deref(), Some("unavailable"), "{model}");
            assert!(
                request.unwrap_or(0) > 0 && response.unwrap_or(0) > 0,
                "{model}"
            );
        } else {
            assert_eq!(*account, teamed.0);
            assert_eq!(state, &None, "{model}");
        }
    }

    // The calls list, filtered and paged.
    let (status, refused) = admin
        .send(
            Method::GET,
            &format!(
                "mcp-calls?server=alpha&outcome=refused&service_account_id={}&page_size=2",
                named.0
            ),
            None,
            None,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{refused}");
    assert_eq!(refused["data"].as_array().unwrap().len(), 2, "{refused}");
    assert_eq!(refused["data"][0]["tool"], "broken");
    let token = refused["next_page_token"].as_str().unwrap().to_owned();
    let (status, rest) = admin
        .send(
            Method::GET,
            &format!(
                "mcp-calls?server=alpha&outcome=refused&service_account_id={}&page_size=2&page_token={token}",
                named.0
            ),
            None,
            None,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{rest}");
    assert_eq!(rest["data"].as_array().unwrap().len(), 2, "{rest}");
    // A token is bound to its filters.
    let (status, _) = admin
        .send(
            Method::GET,
            &format!("mcp-calls?tool=echo&page_token={token}"),
            None,
            None,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, priced) = admin
        .send(
            Method::GET,
            "mcp-calls?tool=broken&outcome=tool_error",
            None,
            None,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{priced}");
    assert_eq!(priced["data"][0]["amount_minor"], 25, "{priced}");
    assert_eq!(priced["data"][0]["currency"], "USD", "{priced}");
    let (status, _) = admin
        .send(Method::GET, "mcp-calls?outcome=nope", None, None, None)
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // Limits that no longer read (a hand edit) refuse every call rather than
    // admit it unlimited.
    sqlx::query(
        "UPDATE gateway.mcp_server_policy SET limits = '{\"default\": \"many\"}'
         WHERE organization_id = $1",
    )
    .bind(org.0)
    .execute(&pool)
    .await
    .unwrap();
    let (response, _) = team_agent.call("alpha", &session_t, "slow").await;
    assert_eq!(response["error"]["code"], -32054, "{response}");
    assert_eq!(reason(&response), "policy_unreadable");
    assert_eq!(alpha.calls().len(), 6);

    // Removing the policy marks it deleted and opens the server again.
    let (status, _) = admin
        .send(
            Method::DELETE,
            "mcp-servers/alpha/policy",
            Some("policy-delete"),
            Some("\"v1\""),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let deleted: Option<chrono::DateTime<chrono::Utc>> = sqlx::query_scalar(
        "SELECT deleted_at FROM gateway.mcp_server_policy WHERE organization_id = $1",
    )
    .bind(org.0)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(deleted.is_some());
    // A removed policy shows the version its removal left, which the next
    // write names; "v0" no longer matches it.
    let (status, removed) = admin
        .send(Method::GET, "mcp-servers/alpha/policy", None, None, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{removed}");
    assert_eq!(removed["version"], 2, "{removed}");
    assert!(removed["access"].is_null() && removed["updated_at"].is_null());
    let (status, _) = admin
        .send(
            Method::PUT,
            "mcp-servers/alpha/policy",
            Some("policy-after-removal"),
            Some("\"v0\""),
            Some(&json!({})),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    outsider_agent.initialize("alpha").await;
    let audited: Vec<String> = sqlx::query_scalar(
        "SELECT action FROM gateway.audit_event
         WHERE organization_id = $1 AND action LIKE 'mcp_server.policy%' ORDER BY occurred_at",
    )
    .bind(org.0)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        audited,
        ["mcp_server.policy_set", "mcp_server.policy_deleted"]
    );

    // Setting a removed policy again creates it (201); replacing the policy
    // in force is not a creation (200). An open policy, as before.
    let (status, recreated) = admin
        .send(
            Method::PUT,
            "mcp-servers/alpha/policy",
            Some("policy-recreate"),
            Some("\"v2\""),
            Some(&json!({})),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{recreated}");
    assert_eq!(recreated["version"], 3, "{recreated}");
    let (status, replaced) = admin
        .send(
            Method::PUT,
            "mcp-servers/alpha/policy",
            Some("policy-replace"),
            Some("\"v3\""),
            Some(&json!({})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{replaced}");
    assert_eq!(replaced["version"], 4, "{replaced}");

    // The sweep: a session idle past its limit is marked expired, and a
    // call a process never finished is finished as abandoned. Nothing is
    // deleted.
    sqlx::query(
        "UPDATE gateway.mcp_session SET last_used_at = now() - interval '2 hours'
         WHERE organization_id = $1 AND ended_at IS NULL AND service_account_id = $2",
    )
    .bind(org.0)
    .bind(teamed.0)
    .execute(&pool)
    .await
    .unwrap();
    let abandoned = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO gateway.mcp_tool_call
             (id, organization_id, service_account_id, server, tool, request_id, started_at)
         VALUES ($1, $2, $3, 'alpha', 'echo', 'abandoned', now() - interval '1 hour')",
    )
    .bind(abandoned)
    .bind(org.0)
    .bind(named.0)
    .execute(&pool)
    .await
    .unwrap();
    let sessions_before: i64 =
        sqlx::query_scalar("SELECT count(*) FROM gateway.mcp_session WHERE organization_id = $1")
            .bind(org.0)
            .fetch_one(&pool)
            .await
            .unwrap();
    // A call that ended unsent while its reservation was still being made
    // (the client left): the gateway had no reservation to release, so the
    // worker releases it, at nothing, and records the charge as 0.
    let unsent = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO gateway.mcp_tool_call
             (id, organization_id, service_account_id, server, tool, request_id, started_at,
              outcome, latency_ms, error_code)
         VALUES ($1, $2, $3, 'alpha', 'broken', 'unsent', now(),
                 'upstream_failure', 5, 'client_disconnected')",
    )
    .bind(unsent)
    .bind(org.0)
    .bind(named.0)
    .execute(&pool)
    .await
    .unwrap();
    let held = state
        .accounting()
        .hold_mcp_call(
            &gateway::domain::identity::VerifiedIdentity {
                admission_constraints: None,
                model_access: Default::default(),
                organization_id: org,
                service_account_id: named,
                team_id: None,
                api_key_id: None,
                scopes: vec![ApiKeyScope::Mcp],
                end_user: None,
                idempotency: Default::default(),
            },
            unsent,
            "alpha",
            "broken",
            &gateway::domain::mcp_policy::CallPrice {
                currency: "USD".into(),
                minor: 10,
            },
            "test",
            Duration::from_secs(300),
        )
        .await
        .unwrap();
    let reserved: i64 =
        sqlx::query_scalar("SELECT reserved_minor FROM gateway.quota_bucket WHERE id = $1")
            .bind(bucket)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(reserved, 10);
    let sweep = gateway::jobs::McpSweep {
        store: gateway::persistence::mcp::McpStore::new(pool.clone()),
        accounting: gateway::persistence::AccountingStore::new(pool.clone()),
        session_idle: Duration::from_secs(30 * 60),
        call_stale: Duration::from_secs(70),
    };
    let swept = gateway::jobs::sweep_mcp_once(&sweep).await.unwrap();
    assert!(
        swept.sessions >= 1 && swept.calls >= 1 && swept.released >= 1,
        "{swept:?}"
    );
    let state_of: (String, i64, i64, Option<i64>) = sqlx::query_as(
        "SELECT r.state, b.reserved_minor, b.consumed_minor, c.amount_minor
         FROM gateway.accounting_reservation r, gateway.quota_bucket b, gateway.mcp_tool_call c
         WHERE r.id = $1 AND b.id = $2 AND c.id = $3",
    )
    .bind(held.id.0)
    .bind(bucket)
    .bind(unsent)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(state_of, ("released".to_owned(), 0, 25, Some(0)));

    // A call marked sent whose connection then never opened: its record is
    // finished unsent (clearing `sent_at`) before the release, and when the
    // process stops before releasing, the worker does.
    let identity = gateway::domain::identity::VerifiedIdentity {
        admission_constraints: None,
        model_access: Default::default(),
        organization_id: org,
        service_account_id: named,
        team_id: None,
        api_key_id: None,
        scopes: vec![ApiKeyScope::Mcp],
        end_user: None,
        idempotency: Default::default(),
    };
    let price = gateway::domain::mcp_policy::CallPrice {
        currency: "USD".into(),
        minor: 5,
    };

    // A free call costs nothing, so the end user's plan currency does not
    // matter: it is admitted once the user is registered. A priced call in
    // another currency than the plan's is still refused.
    let plan_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO gateway.end_user_setting
             (service_account_id, organization_id, id, currency, requirement)
         VALUES ($1, $2, $3, 'EUR', 'required')",
    )
    .bind(euro.0)
    .bind(org.0)
    .bind(Uuid::new_v4())
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO gateway.end_user_plan (id, organization_id, service_account_id, name, allowance_minor)
         VALUES ($1, $2, $3, 'basic', 100)",
    )
    .bind(plan_id)
    .bind(org.0)
    .bind(euro.0)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE gateway.end_user_setting SET default_plan_id = $1 WHERE service_account_id = $2",
    )
    .bind(plan_id)
    .bind(euro.0)
    .execute(&pool)
    .await
    .unwrap();
    let euro_user = gateway::domain::identity::VerifiedIdentity {
        admission_constraints: None,
        model_access: Default::default(),
        organization_id: org,
        service_account_id: euro,
        team_id: None,
        api_key_id: None,
        scopes: vec![ApiKeyScope::Mcp],
        end_user: Some("eu-user".into()),
        idempotency: Default::default(),
    };
    let unpriced = gateway::domain::mcp_policy::CallPrice {
        currency: gateway::domain::mcp_policy::UNPRICED_CURRENCY.into(),
        minor: 0,
    };
    let free_hold = state
        .accounting()
        .hold_mcp_call(
            &euro_user,
            Uuid::new_v4(),
            "alpha",
            "echo",
            &unpriced,
            "test",
            Duration::from_secs(30),
        )
        .await;
    assert!(free_hold.is_ok(), "{free_hold:?}");
    let priced_hold = state
        .accounting()
        .hold_mcp_call(
            &euro_user,
            Uuid::new_v4(),
            "alpha",
            "broken",
            &price,
            "test",
            Duration::from_secs(30),
        )
        .await;
    assert!(
        matches!(
            priced_hold,
            Err(
                gateway::application::accounting::AccountingServiceError::Store(
                    gateway::persistence::AccountingStoreError::EndUserQuotaExceeded(_)
                )
            )
        ),
        "{priced_hold:?}"
    );
    // It holds nothing on any budget.
    assert_eq!(free_hold.unwrap().price.minor_per_call, 0);
    let in_flight = |id: Uuid, outcome: Option<&'static str>| {
        let pool = pool.clone();
        async move {
            sqlx::query(
                "INSERT INTO gateway.mcp_tool_call
                     (id, organization_id, service_account_id, server, tool, request_id,
                      started_at, outcome, latency_ms, error_code)
                 VALUES ($1, $2, $3, 'alpha', 'broken', 'unsent', now(), $4,
                         CASE WHEN $4 IS NULL THEN NULL ELSE 5 END,
                         CASE WHEN $4 IS NULL THEN NULL ELSE 'client_disconnected' END)",
            )
            .bind(id)
            .bind(org.0)
            .bind(named.0)
            .bind(outcome)
            .execute(&pool)
            .await
            .unwrap();
        }
    };
    let store = gateway::persistence::mcp::McpStore::new(pool.clone());
    let refused_late = Uuid::new_v4();
    in_flight(refused_late, None).await;
    let held_late = state
        .accounting()
        .hold_mcp_call(
            &identity,
            refused_late,
            "alpha",
            "broken",
            &price,
            "test",
            Duration::from_secs(300),
        )
        .await
        .unwrap();
    assert!(store.mark_sent(refused_late).await.unwrap());
    let unsent_finish = gateway::persistence::mcp_policy::CallFinish {
        outcome: gateway::persistence::mcp::CallOutcome::UpstreamFailure,
        latency_ms: 5,
        error_code: Some("upstream_unreachable".into()),
        trace_id: Some(held_late.trace_id.0),
        charge: None,
        sent: false,
    };
    assert!(
        store
            .finish_call(refused_late, &unsent_finish)
            .await
            .unwrap()
    );
    let sent_at: Option<chrono::DateTime<chrono::Utc>> =
        sqlx::query_scalar("SELECT sent_at FROM gateway.mcp_tool_call WHERE id = $1")
            .bind(refused_late)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(sent_at.is_none());
    // A call ruled unsent whose reservation expired first: recovery made
    // it unknown, with a reconciliation item, and its budget still held.
    let expired_call = Uuid::new_v4();
    in_flight(expired_call, Some("upstream_failure")).await;
    let held_expired = state
        .accounting()
        .hold_mcp_call(
            &identity,
            expired_call,
            "alpha",
            "broken",
            &price,
            "test",
            Duration::from_secs(1),
        )
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(1_500)).await;
    let accounting_store = gateway::persistence::AccountingStore::new(pool.clone());
    accounting_store
        .recover_expired(chrono::Utc::now(), 1_000)
        .await
        .unwrap();
    let (expired_state, item): (String, String) = sqlx::query_as(
        "SELECT r.state, i.status FROM gateway.accounting_reservation r
         JOIN gateway.accounting_reconciliation i ON i.reservation_id = r.id
         WHERE r.id = $1",
    )
    .bind(held_expired.id.0)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!((expired_state.as_str(), item.as_str()), ("unknown", "open"));
    let reserved: i64 =
        sqlx::query_scalar("SELECT reserved_minor FROM gateway.quota_bucket WHERE id = $1")
            .bind(bucket)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(reserved, 10);
    let swept = gateway::jobs::sweep_mcp_once(&sweep).await.unwrap();
    assert_eq!(swept.released, 2, "{swept:?}");
    let ended: Vec<(String, Option<String>, Option<i64>)> = sqlx::query_as(
        "SELECT r.state, i.status || ':' || i.resolution, c.amount_minor
         FROM gateway.accounting_reservation r
         JOIN gateway.mcp_tool_call c ON 'mcp-call:' || c.id::text = r.idempotency_key
         LEFT JOIN gateway.accounting_reconciliation i ON i.reservation_id = r.id
         WHERE r.id = ANY($1) ORDER BY r.created_at",
    )
    .bind(vec![held_late.id.0, held_expired.id.0])
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        ended,
        [
            ("released".to_owned(), None, Some(0)),
            (
                "released".to_owned(),
                Some("resolved:settlement".to_owned()),
                Some(0)
            ),
        ]
    );
    let (reserved, consumed): (i64, i64) = sqlx::query_as(
        "SELECT reserved_minor, consumed_minor FROM gateway.quota_bucket WHERE id = $1",
    )
    .bind(bucket)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!((reserved, consumed), (0, 25));
    // Nothing is left to release.
    assert_eq!(
        gateway::jobs::sweep_mcp_once(&sweep)
            .await
            .unwrap()
            .released,
        0
    );
    let ended: (Option<String>, i64) = sqlx::query_as(
        "SELECT end_reason, (SELECT count(*) FROM gateway.mcp_session WHERE organization_id = $1)
         FROM gateway.mcp_session WHERE organization_id = $1 AND service_account_id = $2",
    )
    .bind(org.0)
    .bind(teamed.0)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(ended, (Some("expired".to_owned()), sessions_before));
    let finished: (Option<String>, Option<String>) =
        sqlx::query_as("SELECT outcome, error_code FROM gateway.mcp_tool_call WHERE id = $1")
            .bind(abandoned)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        finished,
        (
            Some("upstream_failure".to_owned()),
            Some("abandoned".to_owned())
        )
    );
    // A call the worker took as abandoned while it still ran reads as it
    // really ended once it does, and is then finished for good.
    let store = gateway::persistence::mcp::McpStore::new(pool.clone());
    let finish = gateway::persistence::mcp_policy::CallFinish {
        outcome: gateway::persistence::mcp::CallOutcome::Ok,
        latency_ms: 3_600_000,
        error_code: None,
        trace_id: None,
        charge: Some((0, "USD".into())),
        sent: true,
    };
    assert!(store.finish_call(abandoned, &finish).await.unwrap());
    assert!(!store.finish_call(abandoned, &finish).await.unwrap());
    // Who made a call never changes.
    let changed = sqlx::query("UPDATE gateway.mcp_tool_call SET tool = 'x' WHERE id = $1")
        .bind(abandoned)
        .execute(&pool)
        .await;
    assert!(changed.is_err());

    // Retention: usage older than the period takes MCP records with it,
    // refused calls (which have no reservation) included, in full batches
    // until none is left, each audited.
    sqlx::query(
        "INSERT INTO gateway.mcp_tool_call
             (id, organization_id, service_account_id, server, tool, request_id, started_at,
              outcome, latency_ms, error_code)
         SELECT gen_random_uuid(), $1, $2, 'alpha', 'echo', 'old', now() - interval '40 days',
                'refused', 0, 'rate_limited'
         FROM generate_series(1, 1500)",
    )
    .bind(org.0)
    .bind(named.0)
    .execute(&pool)
    .await
    .unwrap();
    // An old call ruled unsent whose hold outlived a worker outage: its
    // reservation expired to unknown, and the purge keeps its record until
    // the worker has released it.
    let old_unsent = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO gateway.mcp_tool_call
             (id, organization_id, service_account_id, server, tool, request_id, started_at,
              outcome, latency_ms, error_code)
         VALUES ($1, $2, $3, 'alpha', 'broken', 'old-unsent', now() - interval '40 days',
                 'upstream_failure', 5, 'client_disconnected')",
    )
    .bind(old_unsent)
    .bind(org.0)
    .bind(named.0)
    .execute(&pool)
    .await
    .unwrap();
    let held_old = state
        .accounting()
        .hold_mcp_call(
            &identity,
            old_unsent,
            "alpha",
            "broken",
            &price,
            "test",
            Duration::from_secs(1),
        )
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(1_500)).await;
    gateway::persistence::AccountingStore::new(pool.clone())
        .recover_expired(chrono::Utc::now(), 1_000)
        .await
        .unwrap();
    let old_state: String =
        sqlx::query_scalar("SELECT state FROM gateway.accounting_reservation WHERE id = $1")
            .bind(held_old.id.0)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(old_state, "unknown");
    sqlx::query(
        "INSERT INTO gateway.organization_retention_policy
             (organization_id, id, trace_days, usage_days)
         VALUES ($1, gen_random_uuid(), 30, 30)",
    )
    .bind(org.0)
    .execute(&pool)
    .await
    .unwrap();
    let retention = gateway::persistence::retention::RetentionStore::new(pool.clone());
    let report = gateway::jobs::retention::purge_expired(&retention, chrono::Utc::now())
        .await
        .unwrap();
    assert!(report.purged.mcp_tool_calls >= 1500, "{report:?}");
    let (old, purged, audits): (i64, i64, i64) = sqlx::query_as(
        "SELECT
             (SELECT count(*) FROM gateway.mcp_tool_call
              WHERE organization_id = $1 AND started_at < now() - interval '30 days'),
             (SELECT purged_mcp_tool_calls FROM gateway.organization_retention_policy
              WHERE organization_id = $1),
             (SELECT count(*) FROM gateway.audit_event
              WHERE organization_id = $1 AND action = 'retention.usage_purged')",
    )
    .bind(org.0)
    .fetch_one(&pool)
    .await
    .unwrap();
    // Only the call whose hold is still unreleased is left.
    assert_eq!(old, 1);
    assert_eq!(purged, 1500);
    assert_eq!(audits, 2);
    let kept: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM gateway.mcp_tool_call WHERE id = $1)")
            .bind(old_unsent)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(kept);
    // The worker then finds it by its record and releases the hold, after
    // which the next purge takes the record.
    let swept = gateway::jobs::sweep_mcp_once(&sweep).await.unwrap();
    assert_eq!(swept.released, 1, "{swept:?}");
    let released: String =
        sqlx::query_scalar("SELECT state FROM gateway.accounting_reservation WHERE id = $1")
            .bind(held_old.id.0)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(released, "released");
    gateway::jobs::retention::purge_expired(&retention, chrono::Utc::now())
        .await
        .unwrap();
    let gone: bool =
        sqlx::query_scalar("SELECT NOT EXISTS (SELECT 1 FROM gateway.mcp_tool_call WHERE id = $1)")
            .bind(old_unsent)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(gone);
    pool.close().await;
}
