//! The Gemini API's shape (Phase 18), against fake OpenAI and Gemini
//! providers: `generateContent`, `streamGenerateContent`, `embedContent` and
//! `batchEmbedContents` with the gateway's key in `x-goog-api-key` and no
//! idempotency key, as Google's SDKs send them; a function call and its
//! thought signature round-trip; each request settles; and refusals are
//! Google's error shape, before anything reaches a provider.
//!
//! Needs `GATEWAY_TEST_DATABASE_URL` and `GATEWAY_TEST_DATA_PLANE_DATABASE_URL`
//! (as `data_plane_integration` does).

use std::sync::{Arc, Mutex};

use axum::{
    Json, Router,
    body::Body,
    extract::{Path, State},
    response::Response,
    routing::post,
};
use gateway::{
    ApiKeyPepper, AppConfig, CatalogManifest, CatalogStore, GatewayCommand, IdentityStore,
    OrganizationId,
    domain::identity::{ApiKeyScope, MembershipRole},
};
use serde_json::{Value, json};
use sqlx::{PgPool, postgres::PgPoolOptions};
use uuid::Uuid;

const PEPPER: &str = "gemini-api-test-pepper-0000000000000000";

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

/// The bodies (and, for Gemini, paths) each fake provider received.
#[derive(Clone, Default)]
struct Seen(Arc<Mutex<Vec<(String, Value)>>>);

impl Seen {
    fn bodies(&self) -> Vec<(String, Value)> {
        self.0.lock().unwrap().clone()
    }
}

fn respond(content_type: &str, body: String) -> Response {
    Response::builder()
        .header("content-type", content_type)
        .body(Body::from(body))
        .unwrap()
}

/// OpenAI: chat answers with text (streamed when asked), embeddings with a
/// two-number vector per input.
async fn openai_chat(State(seen): State<Seen>, Json(body): Json<Value>) -> Response {
    seen.0
        .lock()
        .unwrap()
        .push(("chat".to_owned(), body.clone()));
    if body["stream"] == true {
        let chunk = |delta: Value, finish: Value| {
            format!(
                "data: {}\n\n",
                json!({"id": "c", "object": "chat.completion.chunk", "model": body["model"],
                       "choices": [{"index": 0, "delta": delta, "finish_reason": finish}]})
            )
        };
        let mut events = String::new();
        events += &chunk(
            json!({"role": "assistant", "content": "Two plus two "}),
            Value::Null,
        );
        events += &chunk(json!({"content": "is four."}), Value::Null);
        events += &chunk(json!({}), json!("stop"));
        events += &format!(
            "data: {}\n\n",
            json!({"id": "c", "object": "chat.completion.chunk", "model": body["model"],
                   "choices": [], "usage": {"prompt_tokens": 12, "completion_tokens": 5}})
        );
        events += "data: [DONE]\n\n";
        return respond("text/event-stream", events);
    }
    respond(
        "application/json",
        json!({
            "id": "c", "object": "chat.completion", "model": body["model"],
            "choices": [{"index": 0, "message": {"role": "assistant", "content": "Four."},
                         "finish_reason": "stop"}],
            "usage": {"prompt_tokens": 12, "completion_tokens": 2},
        })
        .to_string(),
    )
}

async fn openai_embeddings(State(seen): State<Seen>, Json(body): Json<Value>) -> Response {
    seen.0
        .lock()
        .unwrap()
        .push(("embeddings".to_owned(), body.clone()));
    let inputs = body["input"].as_array().map_or(1, Vec::len);
    respond(
        "application/json",
        json!({
            "object": "list", "model": body["model"],
            "data": (0..inputs).map(|index| json!({"object": "embedding", "index": index,
                                                   "embedding": [0.25, index as f64]}))
                                .collect::<Vec<_>>(),
            "usage": {"prompt_tokens": 4, "total_tokens": 4},
        })
        .to_string(),
    )
}

/// Gemini: a request with tools and no function response is answered with a
/// call carrying a thought signature; any other with text.
async fn gemini(
    State(seen): State<Seen>,
    Path(target): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    seen.0.lock().unwrap().push((target.clone(), body.clone()));
    let answered = body["contents"].as_array().is_some_and(|contents| {
        contents.iter().any(|content| {
            content["parts"].as_array().is_some_and(|parts| {
                parts
                    .iter()
                    .any(|part| part.get("functionResponse").is_some())
            })
        })
    });
    let parts = if body.get("tools").is_some() && !answered {
        json!([{"functionCall": {"name": "get_weather", "args": {"city": "Paris"}},
                "thoughtSignature": "c2lnbmF0dXJl"}])
    } else {
        json!([{"text": "Paris is 18C."}])
    };
    respond(
        "application/json",
        json!({
            "candidates": [{"content": {"role": "model", "parts": parts},
                            "finishReason": "STOP", "index": 0}],
            "usageMetadata": {"promptTokenCount": 30, "candidatesTokenCount": 6,
                              "totalTokenCount": 36},
            "modelVersion": "gemini-2.5-flash",
            "responseId": "r-1",
        })
        .to_string(),
    )
}

async fn serve(app: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{address}")
}

/// `gpt` routes chat to OpenAI (with tools and structured output), `flash`
/// to Gemini (with tools), `embed` embeddings to OpenAI.
fn manifest() -> CatalogManifest {
    let capability = |operation: &str| {
        json!({"operation": operation, "max_input_bytes": 65536, "max_output_tokens": 64,
               "max_tokens_per_byte": 1, "tokenizer": "configured",
               "reservation_ttl_seconds": 60, "chat_input_count_mode": "unsupported",
               "tools": operation != "embeddings"})
    };
    // OpenAI's chat holds answers to a schema; Gemini's, here, does not
    // (D-040).
    let deployment = |name: &str, model: &str, key: &str, operations: &[&str]| {
        let capabilities = operations
            .iter()
            .map(|op| {
                let mut capability = capability(op);
                if key == "openai-main" && *op != "embeddings" {
                    capability["structured_output"] = true.into();
                }
                capability
            })
            .collect::<Vec<_>>();
        json!({"name": name, "model": model, "location": null, "adapter_instance_key": key,
               "capabilities": capabilities})
    };
    let price = |deployment: &str, operation: &str| {
        json!({"deployment": deployment, "operation": operation, "input_minor_per_token": 1,
               "output_minor_per_token": 2, "cached_input_minor_per_token": 0,
               "reasoning_minor_per_token": 0, "other_minor_per_token": 0, "currency": "USD",
               "source": "gemini-api-test", "source_version": "v1", "confidence": "known"})
    };
    let mut prices = Vec::new();
    let mut routes = Vec::new();
    for (alias, deployment) in [("gpt", "gpt-chat"), ("flash", "gemini-flash")] {
        for operation in ["chat", "chat_stream"] {
            prices.push(price(deployment, operation));
            routes.push(json!({"alias": alias, "operation": operation, "deployment": deployment}));
        }
    }
    prices.push(price("gpt-embed", "embeddings"));
    routes.push(json!({"alias": "embed", "operation": "embeddings", "deployment": "gpt-embed"}));
    serde_json::from_value(json!({
        "release": {"version": "gemini-api-1"},
        "providers": [
            {"adapter_instance_key": "openai-main", "family": "openai"},
            {"adapter_instance_key": "gemini-main", "family": "gemini"}
        ],
        "deployments": [
            deployment("gpt-chat", "gpt-test", "openai-main", &["chat", "chat_stream"]),
            deployment("gemini-flash", "gemini-2.5-flash", "gemini-main", &["chat", "chat_stream"]),
            deployment("gpt-embed", "text-embedding-test", "openai-main", &["embeddings"])
        ],
        "prices": prices,
        "routes": routes
    }))
    .unwrap()
}

async fn seed(pool: &PgPool) -> (OrganizationId, String) {
    let identity = IdentityStore::new(
        pool.clone(),
        ApiKeyPepper::from_bytes(PEPPER.as_bytes()).unwrap(),
    );
    let suffix = Uuid::new_v4().simple().to_string();
    let org = identity
        .create_organization(&format!("gemini-api-{suffix}"), "Gemini API test")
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
        .create_service_account(org, user, None, "gemini-api")
        .await
        .unwrap()
        .id;
    let bearer = identity
        .create_api_key(
            org,
            account,
            &[ApiKeyScope::Inference, ApiKeyScope::Embeddings],
            None,
            user,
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
    (org, bearer)
}

struct Stack {
    base: String,
    key: String,
    client: reqwest::Client,
}

impl Stack {
    /// A call as `@google/genai` makes it: the key in `x-goog-api-key`, no
    /// idempotency key.
    async fn call(&self, method: &str, body: Value) -> (u16, String) {
        let response = self
            .client
            .post(format!(
                "{}/api/inference/gemini/v1beta/{method}",
                self.base
            ))
            .header("x-goog-api-key", &self.key)
            .json(&body)
            .send()
            .await
            .unwrap();
        (response.status().as_u16(), response.text().await.unwrap())
    }

    async fn json(&self, method: &str, body: Value) -> (u16, Value) {
        let (status, text) = self.call(method, body).await;
        (status, serde_json::from_str(&text).unwrap_or(Value::Null))
    }
}

async fn outcomes(pool: &PgPool, org: OrganizationId) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT coalesce(outcome, status) FROM gateway.inference_trace
         WHERE organization_id = $1 ORDER BY recorded_at",
    )
    .bind(org.0)
    .fetch_all(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn gemini_api_requests_are_served_and_settled() {
    let Some((app_url, data_plane_url)) = database_urls() else {
        return;
    };
    let pool = PgPoolOptions::new()
        .max_connections(4)
        .connect(&app_url)
        .await
        .unwrap();
    gateway::persistence::migrations::run(&pool).await.unwrap();
    let (org, key) = seed(&pool).await;

    let openai_seen = Seen::default();
    let gemini_seen = Seen::default();
    let openai_base = serve(
        Router::new()
            .route("/v1/chat/completions", post(openai_chat))
            .route("/v1/embeddings", post(openai_embeddings))
            .with_state(openai_seen.clone()),
    )
    .await;
    let gemini_base = serve(
        Router::new()
            .route("/v1beta/models/{*target}", post(gemini))
            .with_state(gemini_seen.clone()),
    )
    .await;
    let vars = [
        ("DATABASE_URL", data_plane_url.clone()),
        ("GATEWAY_PROFILE", "data-plane".to_owned()),
        ("BIND_ADDR", "127.0.0.1:0".to_owned()),
        ("API_KEY_PEPPER", PEPPER.to_owned()),
        ("OPENAI_API_KEY", "sk-gemini-api".to_owned()),
        ("OPENAI_BASE_URL", format!("{openai_base}/v1")),
        ("GEMINI_API_KEY", "gemini-api-upstream".to_owned()),
        ("GEMINI_BASE_URL", format!("{gemini_base}/v1beta")),
        (
            "GATEWAY_INSTANCE_ID",
            format!("gemini-api-test-{}", Uuid::new_v4().simple()),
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
    let stack = Stack {
        base: serve(gateway::transport::data_plane_router(state)).await,
        key,
        client: reqwest::Client::new(),
    };

    // generateContent on an OpenAI route: Gemini's shape both ways.
    let (status, body) = stack
        .json(
            "models/gpt:generateContent",
            json!({
                "systemInstruction": {"parts": [{"text": "Answer briefly."}]},
                "contents": [{"role": "user", "parts": [{"text": "What is 2+2?"}]}],
                "generationConfig": {"temperature": 0.2, "maxOutputTokens": 32},
            }),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        body["candidates"][0]["content"],
        json!({"role": "model", "parts": [{"text": "Four."}]})
    );
    assert_eq!(body["candidates"][0]["finishReason"], "STOP");
    assert_eq!(
        body["usageMetadata"],
        json!({"promptTokenCount": 12, "candidatesTokenCount": 2, "totalTokenCount": 14})
    );
    assert_eq!(body["modelVersion"], "gpt");
    let (_, sent) = openai_seen.bodies().pop().unwrap();
    assert_eq!(
        sent["messages"],
        json!([{"role": "system", "content": "Answer briefly."},
               {"role": "user", "content": "What is 2+2?"}])
    );
    assert_eq!(sent["max_completion_tokens"], 32);

    // A function call on a Gemini route comes back with its signature, and
    // goes back to Gemini with it when the client replays the turn.
    let tools = json!([{"functionDeclarations": [{
        "name": "get_weather", "description": "Weather for a city",
        "parameters": {"type": "OBJECT", "properties": {"city": {"type": "STRING"}},
                       "required": ["city"]},
    }]}]);
    let ask = json!({"role": "user", "parts": [{"text": "Weather in Paris?"}]});
    let (status, body) = stack
        .json(
            "models/flash:generateContent",
            json!({"contents": [ask], "tools": tools}),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    let turn = body["candidates"][0]["content"].clone();
    assert_eq!(
        turn["parts"],
        json!([{"functionCall": {"id": "call_0", "name": "get_weather", "args": {"city": "Paris"}},
                "thoughtSignature": "c2lnbmF0dXJl"}])
    );
    let (target, sent) = gemini_seen.bodies().pop().unwrap();
    assert_eq!(target, "gemini-2.5-flash:generateContent");
    assert_eq!(
        sent["tools"][0]["functionDeclarations"][0]["parametersJsonSchema"]["properties"]["city"]["type"],
        "string"
    );
    let (status, body) = stack
        .json(
            "models/flash:generateContent",
            json!({
                "contents": [ask, turn, {"role": "user", "parts": [{"functionResponse": {
                    "id": "call_0", "name": "get_weather", "response": {"temperature": 18}}}]}],
                "tools": tools,
            }),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        body["candidates"][0]["content"]["parts"][0]["text"],
        "Paris is 18C."
    );
    let (_, sent) = gemini_seen.bodies().pop().unwrap();
    assert_eq!(
        sent["contents"][1]["parts"][0]["thoughtSignature"],
        "c2lnbmF0dXJl"
    );
    assert_eq!(
        sent["contents"][2]["parts"][0]["functionResponse"]["name"],
        "get_weather"
    );

    // streamGenerateContent: server-sent GenerateContentResponses.
    let (status, events) = stack
        .call(
            "models/gpt:streamGenerateContent?alt=sse",
            json!({"contents": [{"parts": [{"text": "What is 2+2?"}]}]}),
        )
        .await;
    assert_eq!(status, 200, "{events}");
    let chunks: Vec<Value> = events
        .split("\r\n\r\n")
        .filter_map(|event| event.strip_prefix("data: "))
        .map(|data| serde_json::from_str(data).unwrap())
        .collect();
    let text: String = chunks
        .iter()
        .filter_map(|chunk| chunk["candidates"][0]["content"]["parts"][0]["text"].as_str())
        .collect();
    assert_eq!(text, "Two plus two is four.");
    assert!(
        chunks
            .iter()
            .any(|chunk| chunk["candidates"][0]["finishReason"] == "STOP")
    );
    assert_eq!(
        chunks.last().unwrap()["usageMetadata"]["totalTokenCount"],
        17,
        "{events}"
    );

    // embedContent and batchEmbedContents.
    let (status, body) = stack
        .json(
            "models/embed:embedContent",
            json!({"content": {"parts": [{"text": "hello"}]}}),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body, json!({"embedding": {"values": [0.25, 0.0]}}));
    let (status, body) = stack
        .json(
            "models/embed:batchEmbedContents",
            json!({"requests": [
                {"model": "models/embed", "content": {"parts": [{"text": "one"}]}},
                {"model": "models/embed", "content": {"parts": [{"text": "two"}]}},
            ]}),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        body,
        json!({"embeddings": [{"values": [0.25, 0.0]}, {"values": [0.25, 1.0]}]})
    );
    let (_, sent) = openai_seen.bodies().pop().unwrap();
    assert_eq!(sent["input"], json!(["one", "two"]));

    // Every request was held and settled like any other.
    let settled = outcomes(&pool, org).await;
    assert_eq!(settled.len(), 6, "{settled:?}");
    assert!(
        settled.iter().all(|outcome| outcome == "settled"),
        "{settled:?}"
    );

    // A response schema reaches OpenAI as its response_format (D-040).
    let schema_request = json!({
        "contents": [{"parts": [{"text": "Name a colour"}]}],
        "generationConfig": {
            "responseMimeType": "application/json",
            "responseSchema": {"type": "OBJECT",
                               "properties": {"name": {"type": "STRING"}},
                               "required": ["name"]},
        },
    });
    let (status, body) = stack
        .json("models/gpt:generateContent", schema_request.clone())
        .await;
    assert_eq!(status, 200, "{body}");
    let (_, sent) = openai_seen.bodies().pop().unwrap();
    assert_eq!(
        sent["response_format"],
        json!({"type": "json_schema", "json_schema": {"name": "response", "schema": {
            "type": "object", "properties": {"name": {"type": "string"}},
            "required": ["name"]}}})
    );

    // Refusals are Google's errors, and reach no provider.
    let before = openai_seen.bodies().len() + gemini_seen.bodies().len();
    // An alias whose route does not take structured output refuses it.
    let (status, body) = stack
        .json("models/flash:generateContent", schema_request)
        .await;
    // The status is the gateway's own, as on its OpenAI-shaped API.
    assert_eq!(status, 422, "{body}");
    assert_eq!(body["error"]["status"], "INVALID_ARGUMENT");
    assert_eq!(
        body["error"]["details"][0]["reason"],
        "structured_output_unsupported"
    );
    let (status, body) = stack
        .json(
            "models/gpt:generateContent",
            json!({"contents": [{"parts": [{"text": "Hi"}]}],
                   "generationConfig": {"responseMimeType": "application/json"}}),
        )
        .await;
    assert_eq!(status, 400);
    assert_eq!(body["error"]["status"], "INVALID_ARGUMENT");
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("responseSchema")
    );
    assert_eq!(
        body["error"]["details"][0]["reason"],
        "gemini_request_unsupported"
    );

    let (status, body) = stack
        .json(
            "models/nowhere:generateContent",
            json!({"contents": [{"parts": [{"text": "Hi"}]}]}),
        )
        .await;
    assert!(status >= 400, "{body}");
    assert!(
        body["error"]["details"][0]["metadata"]["problem_code"].is_string(),
        "{body}"
    );

    let (status, body) = stack
        .json("models/gpt:countTokens", json!({"contents": []}))
        .await;
    assert_eq!(status, 501);
    assert_eq!(body["error"]["status"], "UNIMPLEMENTED");

    let response = stack
        .client
        .get(format!("{}/api/inference/gemini/v1beta/models", stack.base))
        .header("x-goog-api-key", &stack.key)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status().as_u16(), 404);
    let body: Value = response.json().await.unwrap();
    assert_eq!(body["error"]["status"], "NOT_FOUND");

    let wrong = Stack {
        base: stack.base.clone(),
        key: "AIzaNotTheGatewaysKey".to_owned(),
        client: stack.client.clone(),
    };
    let (status, body) = wrong
        .json(
            "models/gpt:generateContent",
            json!({"contents": [{"parts": [{"text": "Hi"}]}]}),
        )
        .await;
    assert_eq!(status, 401);
    assert_eq!(body["error"]["status"], "UNAUTHENTICATED");
    assert_eq!(body["error"]["details"][0]["reason"], "invalid_api_key");
    assert_eq!(
        openai_seen.bodies().len() + gemini_seen.bodies().len(),
        before
    );
}
