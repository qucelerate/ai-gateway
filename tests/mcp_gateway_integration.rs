//! The MCP gateway (Phase 15 M1, D-043) against fake MCP servers: an
//! administrator registers two servers in a release (a third, at an address
//! the egress guard refuses, is refused), sets their credentials, discovers
//! and approves their tools; an agent with one `mcp` key lists and calls
//! tools on both, one answering JSON and one event streams; unapproved and
//! drifted tools are refused without reaching the server; sessions are the
//! gateway's own, bound to the key, and expire; bounds and the timeout are
//! enforced; and every call is recorded with its outcome.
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

/// Waits until the organization's call records stop arriving: each is
/// written by a task of its own once the call ends.
async fn settled(pool: &PgPool, org: OrganizationId) {
    let mut last = -1_i64;
    for _ in 0..50 {
        let count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM gateway.mcp_tool_call WHERE organization_id = $1",
        )
        .bind(org.0)
        .fetch_one(pool)
        .await
        .unwrap();
        if count == last {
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
        client: reqwest::Client::new(),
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
        client: reqwest::Client::new(),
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
    let unnamed = reqwest::Client::new()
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
    let named = reqwest::Client::new()
        .post(format!("{base}/api/mcp/v1/alpha"))
        .bearer_auth(&named_key)
        .header("accept", "application/json, text/event-stream")
        .header("gateway-end-user", "user-1")
        .json(&initialize)
        .send()
        .await
        .unwrap();
    assert_eq!(named.status(), 200);
    let models = reqwest::Client::new()
        .get(format!("{base}/api/inference/v1/models"))
        .bearer_auth(&mcp_key)
        .send()
        .await
        .unwrap();
    assert_eq!(models.status(), 403);

    // Sessions are the key's own.
    let other = Agent {
        client: reqwest::Client::new(),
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
    let get = reqwest::Client::new()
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
    let deleted = reqwest::Client::new()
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
        client: reqwest::Client::new(),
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
    let deleted = reqwest::Client::new()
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
