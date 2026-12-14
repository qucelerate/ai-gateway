//! OpenAI's streaming format on `/api/inference/v1/chat/completions`
//! (`stream: true`, D-049, Phase 20), against a fake OpenAI-compatible
//! server streaming as llama.cpp does: text, reasoning (`reasoning_content`),
//! a tool call in fragments and its round trip, the usage chunk, `[DONE]`,
//! an error after the headers, and a budget refusal before the stream. Also
//! the fields OpenAI clients send, a 422 that names the field, and the
//! refusal that says where tools are turned on.
//!
//! Needs `GATEWAY_TEST_DATABASE_URL` and `GATEWAY_TEST_DATA_PLANE_DATABASE_URL`
//! (as `data_plane_integration` does).

use std::sync::{Arc, Mutex};

use axum::{Json, Router, body::Body, extract::State, response::Response, routing::post};
use gateway::{
    ApiKeyPepper, AppConfig, CatalogManifest, CatalogStore, GatewayCommand, IdentityStore,
    OrganizationId,
    domain::identity::{ApiKeyScope, MembershipRole},
};
use serde_json::{Value, json};
use sqlx::{PgPool, postgres::PgPoolOptions};
use uuid::Uuid;

const PEPPER: &str = "openai-stream-test-pepper-000000000000";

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

/// The bodies the fake server received.
#[derive(Clone, Default)]
struct Seen(Arc<Mutex<Vec<Value>>>);

impl Seen {
    fn bodies(&self) -> Vec<Value> {
        self.0.lock().unwrap().clone()
    }
}

/// An OpenAI-compatible server streaming as llama.cpp does. The last
/// message picks the answer: a tool result is answered with text; "think"
/// streams reasoning, then text; "weather" a tool call in fragments; "fail"
/// stops after one fragment without finishing; anything else, text.
async fn llama(State(seen): State<Seen>, Json(body): Json<Value>) -> Response {
    seen.0.lock().unwrap().push(body.clone());
    let last = body["messages"]
        .as_array()
        .and_then(|messages| messages.last())
        .cloned()
        .unwrap_or_default();
    let ask = last["content"].as_str().unwrap_or_default().to_owned();
    let answered = last["role"] == "tool";
    let chunk = |delta: Value, finish: Value| {
        format!(
            "data: {}\n\n",
            json!({"id": "chatcmpl-up", "object": "chat.completion.chunk", "created": 1,
                   "model": body["model"],
                   "choices": [{"index": 0, "delta": delta, "finish_reason": finish}]})
        )
    };
    let usage = format!(
        "data: {}\n\n",
        json!({"id": "chatcmpl-up", "object": "chat.completion.chunk", "created": 1,
               "model": body["model"], "choices": [],
               "usage": {"prompt_tokens": 20, "completion_tokens": 7, "total_tokens": 27}})
    );
    if body["stream"] != true {
        let message = if answered {
            json!({"role": "assistant", "content": "It is 18C in Paris."})
        } else {
            json!({"role": "assistant", "content": "ok"})
        };
        return Response::builder()
            .header("content-type", "application/json")
            .body(Body::from(
                json!({"id": "chatcmpl-up", "object": "chat.completion", "created": 1,
                       "model": body["model"],
                       "choices": [{"index": 0, "message": message, "finish_reason": "stop"}],
                       "usage": {"prompt_tokens": 20, "completion_tokens": 7, "total_tokens": 27}})
                .to_string(),
            ))
            .unwrap();
    }
    let mut events = chunk(json!({"role": "assistant", "content": null}), Value::Null);
    if answered {
        events += &chunk(json!({"content": "It is 18C "}), Value::Null);
        events += &chunk(json!({"content": "in Paris."}), Value::Null);
        events += &chunk(json!({}), json!("stop"));
    } else if ask.contains("weather") {
        events += &chunk(
            json!({"tool_calls": [{"index": 0, "id": "call_w1", "type": "function",
                                   "function": {"name": "get_weather", "arguments": ""}}]}),
            Value::Null,
        );
        events += &chunk(
            json!({"tool_calls": [{"index": 0, "function": {"arguments": "{\"city\":"}}]}),
            Value::Null,
        );
        events += &chunk(
            json!({"tool_calls": [{"index": 0, "function": {"arguments": "\"Paris\"}"}}]}),
            Value::Null,
        );
        events += &chunk(json!({}), json!("tool_calls"));
    } else if ask.contains("fail") {
        events += &chunk(json!({"content": "par"}), Value::Null);
        return Response::builder()
            .header("content-type", "text/event-stream")
            .body(Body::from(events))
            .unwrap();
    } else if ask.contains("think") {
        events += &chunk(json!({"reasoning_content": "The user wants "}), Value::Null);
        events += &chunk(json!({"reasoning_content": "a greeting."}), Value::Null);
        events += &chunk(json!({"content": "Hello"}), Value::Null);
        events += &chunk(json!({}), json!("stop"));
    } else {
        events += &chunk(json!({"content": "Hel"}), Value::Null);
        events += &chunk(json!({"content": "lo"}), Value::Null);
        events += &chunk(json!({}), json!("stop"));
    }
    events += &usage;
    events += "data: [DONE]\n\n";
    Response::builder()
        .header("content-type", "text/event-stream")
        .body(Body::from(events))
        .unwrap()
}

async fn serve(app: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{address}")
}

/// `qwen` routes to a self-hosted deployment set to take tools, `plain` to
/// one that is not, as a newly connected one starts.
fn manifest() -> CatalogManifest {
    let deployment = |name: &str, tools: bool| {
        let capability = |operation: &str| {
            json!({"operation": operation, "max_input_bytes": 65536, "max_output_tokens": 256,
                   "max_tokens_per_byte": 1, "tokenizer": "configured",
                   "reservation_ttl_seconds": 60, "chat_input_count_mode": "unsupported",
                   "tools": tools})
        };
        json!({
            "name": name, "model": "qwen3-coder-30b", "location": null,
            "adapter_instance_key": "openai-compatible-main",
            "capabilities": [capability("chat"), capability("chat_stream")]
        })
    };
    let mut prices = Vec::new();
    let mut routes = Vec::new();
    for (deployment, alias) in [("qwen-tools", "qwen"), ("qwen-plain", "plain")] {
        for operation in ["chat", "chat_stream"] {
            prices.push(json!({
                "deployment": deployment, "operation": operation, "input_minor_per_token": 1,
                "output_minor_per_token": 2, "cached_input_minor_per_token": 0,
                "reasoning_minor_per_token": 0, "other_minor_per_token": 0, "currency": "USD",
                "source": "openai-stream-test", "source_version": "v1", "confidence": "known"
            }));
            routes.push(json!({"alias": alias, "operation": operation, "deployment": deployment}));
        }
    }
    serde_json::from_value(json!({
        "release": {"version": "openai-stream-1"},
        "providers": [
            {"adapter_instance_key": "openai-compatible-main", "family": "openai-compatible"}
        ],
        "deployments": [deployment("qwen-tools", true), deployment("qwen-plain", false)],
        "prices": prices,
        "routes": routes
    }))
    .unwrap()
}

/// An organization with the catalog and limits, and a budget unless
/// `budget` is false; its API key.
async fn seed(pool: &PgPool, budget: bool) -> (OrganizationId, String) {
    let identity = IdentityStore::new(
        pool.clone(),
        ApiKeyPepper::from_bytes(PEPPER.as_bytes()).unwrap(),
    );
    let suffix = Uuid::new_v4().simple().to_string();
    let org = identity
        .create_organization(&format!("oai-stream-{suffix}"), "OpenAI stream test")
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
        .create_service_account(org, user, None, "agents")
        .await
        .unwrap()
        .id;
    let bearer = identity
        .create_api_key(org, account, &[ApiKeyScope::Inference], None, user)
        .await
        .unwrap()
        .bearer;
    if budget {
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
    }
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

fn weather() -> Value {
    json!([{"type": "function", "function": {
        "name": "get_weather", "description": "Current weather in a city",
        "parameters": {"type": "object", "properties": {"city": {"type": "string"}},
                       "required": ["city"]}}}])
}

struct Stack {
    base: String,
    client: reqwest::Client,
}

struct Answer {
    status: u16,
    content_type: String,
    text: String,
}

impl Answer {
    fn json(&self) -> Value {
        serde_json::from_str(&self.text).unwrap_or(Value::Null)
    }

    /// The `data:` records of an OpenAI-format stream: chunks as JSON, and
    /// `[DONE]` as a string.
    fn records(&self) -> Vec<Value> {
        self.text
            .split("\n\n")
            .filter(|record| !record.trim().is_empty())
            .map(|record| {
                let data = record
                    .strip_prefix("data: ")
                    .unwrap_or_else(|| panic!("not a data record: {record:?}"));
                if data == "[DONE]" {
                    Value::String("[DONE]".into())
                } else {
                    serde_json::from_str(data).unwrap()
                }
            })
            .collect()
    }
}

impl Stack {
    async fn post(&self, bearer: &str, path: &str, body: Value) -> Answer {
        let response = self
            .client
            .post(format!("{}/api/inference/v1/{path}", self.base))
            .bearer_auth(bearer)
            .header("idempotency-key", Uuid::new_v4().to_string())
            .json(&body)
            .send()
            .await
            .unwrap();
        Answer {
            status: response.status().as_u16(),
            content_type: response
                .headers()
                .get("content-type")
                .and_then(|value| value.to_str().ok())
                .unwrap_or_default()
                .to_owned(),
            text: response.text().await.unwrap(),
        }
    }
}

async fn reservations(pool: &PgPool, org: OrganizationId) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM gateway.accounting_reservation WHERE organization_id = $1",
    )
    .bind(org.0)
    .fetch_one(pool)
    .await
    .unwrap()
}

/// The settled usage of the organization's requests, newest first.
async fn settled(pool: &PgPool, org: OrganizationId) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT state::text FROM gateway.accounting_reservation
         WHERE organization_id = $1 ORDER BY created_at DESC",
    )
    .bind(org.0)
    .fetch_all(pool)
    .await
    .unwrap()
}

fn content(records: &[Value], field: &str) -> String {
    records
        .iter()
        .filter_map(|record| record["choices"][0]["delta"][field].as_str())
        .collect()
}

#[tokio::test]
async fn openai_clients_stream_tool_calls_through_the_chat_endpoint() {
    let Some((app_url, data_plane_url)) = database_urls() else {
        return;
    };
    let pool = PgPoolOptions::new()
        .max_connections(4)
        .connect(&app_url)
        .await
        .unwrap();
    gateway::persistence::migrations::run(&pool).await.unwrap();
    let (org, bearer) = seed(&pool, true).await;
    let (broke, broke_bearer) = seed(&pool, false).await;

    let seen = Seen::default();
    let upstream = serve(
        Router::new()
            .route("/v1/chat/completions", post(llama))
            .with_state(seen.clone()),
    )
    .await;
    let vars = [
        ("DATABASE_URL", data_plane_url.clone()),
        ("GATEWAY_PROFILE", "data-plane".to_owned()),
        ("BIND_ADDR", "127.0.0.1:0".to_owned()),
        ("API_KEY_PEPPER", PEPPER.to_owned()),
        ("OPENAI_COMPATIBLE_BASE_URL", format!("{upstream}/v1")),
        ("OPENAI_COMPATIBLE_API_KEY", "llama-key".to_owned()),
        (
            "GATEWAY_INSTANCE_ID",
            format!("openai-stream-test-{}", Uuid::new_v4().simple()),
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
        client: gateway::tls::http_client(),
    };
    let user = |text: &str| json!([{"role": "user", "content": text}]);

    // Text: chunks, the usage chunk asked for, and [DONE]. What opencode
    // sends with it is read: max_completion_tokens above the old 4096
    // bound (lowered to the deployment's limit), stream_options.
    let answer = stack
        .post(
            &bearer,
            "chat/completions",
            json!({"model": "qwen", "messages": user("hi"), "stream": true,
                   "stream_options": {"include_usage": true},
                   "max_completion_tokens": 32000}),
        )
        .await;
    assert_eq!(answer.status, 200, "{}", answer.text);
    assert!(answer.content_type.starts_with("text/event-stream"));
    let records = answer.records();
    assert_eq!(records.last().unwrap(), "[DONE]", "{}", answer.text);
    let chunks = &records[..records.len() - 1];
    for chunk in chunks {
        assert_eq!(chunk["object"], "chat.completion.chunk");
        assert_eq!(chunk["model"], "qwen");
        assert!(chunk["id"].as_str().unwrap().starts_with("chatcmpl-"));
    }
    assert_eq!(chunks[0]["choices"][0]["delta"]["role"], "assistant");
    assert_eq!(content(chunks, "content"), "Hello");
    let finish = chunks
        .iter()
        .find_map(|chunk| chunk["choices"][0]["finish_reason"].as_str())
        .unwrap();
    assert_eq!(finish, "stop");
    let last = &chunks[chunks.len() - 1];
    assert_eq!(last["choices"], json!([]));
    assert_eq!(
        last["usage"],
        json!({"prompt_tokens": 20, "completion_tokens": 7, "total_tokens": 27})
    );
    let sent = seen.bodies().pop().unwrap();
    assert_eq!(sent["stream"], true);
    assert!(sent["max_tokens"].as_u64().unwrap() <= 256, "{sent}");

    // Without include_usage there is no usage chunk.
    let answer = stack
        .post(
            &bearer,
            "chat/completions",
            json!({"model": "qwen", "messages": user("hi"), "stream": true}),
        )
        .await;
    assert!(
        answer
            .records()
            .iter()
            .all(|record| record.get("usage").is_none()),
        "{}",
        answer.text
    );

    // Reasoning streams as reasoning_content; the native stream leaves it
    // out, as before.
    let answer = stack
        .post(
            &bearer,
            "chat/completions",
            json!({"model": "qwen", "messages": user("think"), "stream": true}),
        )
        .await;
    let records = answer.records();
    assert_eq!(
        content(&records, "reasoning_content"),
        "The user wants a greeting."
    );
    assert_eq!(content(&records, "content"), "Hello");
    let native = stack
        .post(
            &bearer,
            "chat/completions/stream",
            json!({"model": "qwen", "messages": user("think")}),
        )
        .await;
    assert_eq!(native.status, 200, "{}", native.text);
    assert!(!native.text.contains("greeting"), "{}", native.text);
    assert!(native.text.contains("event: response.completed"));

    // A tool call in fragments, its id and name first; then its result
    // goes back as a tool message and the answer streams.
    let ask = user("What is the weather in Paris?");
    let answer = stack
        .post(
            &bearer,
            "chat/completions",
            json!({"model": "qwen", "messages": ask, "tools": weather(), "stream": true,
                   "stream_options": {"include_usage": true}}),
        )
        .await;
    assert_eq!(answer.status, 200, "{}", answer.text);
    let records = answer.records();
    let calls: Vec<&Value> = records
        .iter()
        .filter_map(|record| record["choices"][0]["delta"]["tool_calls"].get(0))
        .collect();
    assert_eq!(calls[0]["id"], "call_w1");
    assert_eq!(calls[0]["type"], "function");
    assert_eq!(calls[0]["function"]["name"], "get_weather");
    assert!(calls[1].get("id").is_none());
    let arguments: String = calls
        .iter()
        .map(|call| call["function"]["arguments"].as_str().unwrap())
        .collect();
    assert_eq!(arguments, "{\"city\":\"Paris\"}");
    assert!(
        records
            .iter()
            .any(|record| record["choices"][0]["finish_reason"] == "tool_calls"),
        "{}",
        answer.text
    );
    let sent = seen.bodies().pop().unwrap();
    assert_eq!(sent["tools"], weather());

    let mut conversation = ask.as_array().unwrap().clone();
    conversation.push(json!({"role": "assistant", "content": null, "tool_calls": [
        {"id": "call_w1", "type": "function",
         "function": {"name": "get_weather", "arguments": arguments}}]}));
    conversation.push(json!({"role": "tool", "tool_call_id": "call_w1", "content": "18C"}));
    let answer = stack
        .post(
            &bearer,
            "chat/completions",
            json!({"model": "qwen", "messages": conversation, "tools": weather(),
                   "stream": true, "reasoning_effort": null}),
        )
        .await;
    assert_eq!(answer.status, 200, "{}", answer.text);
    assert_eq!(content(&answer.records(), "content"), "It is 18C in Paris.");
    let sent = seen.bodies().pop().unwrap();
    assert_eq!(
        sent["messages"][2],
        json!({"role": "tool", "content": "18C", "tool_call_id": "call_w1"})
    );

    // An error after the headers: an OpenAI error record, no [DONE].
    let answer = stack
        .post(
            &bearer,
            "chat/completions",
            json!({"model": "qwen", "messages": user("fail"), "stream": true}),
        )
        .await;
    assert_eq!(answer.status, 200, "{}", answer.text);
    let records = answer.records();
    let error = records.last().unwrap();
    assert!(error["error"]["code"].is_string(), "{}", answer.text);
    assert!(error["error"]["message"].is_string());
    assert!(!records.contains(&Value::String("[DONE]".into())));
    // Every stream so far settled: none is left held.
    assert!(
        settled(&pool, org)
            .await
            .iter()
            .all(|state| state != "reserved"),
        "{:?}",
        settled(&pool, org).await
    );

    // A refusal before the stream is an ordinary problem: nothing reserved.
    let before = seen.bodies().len();
    let answer = stack
        .post(
            &broke_bearer,
            "chat/completions",
            json!({"model": "qwen", "messages": user("hi"), "stream": true}),
        )
        .await;
    assert_eq!(answer.status, 429, "{}", answer.text);
    assert!(answer.content_type.starts_with("application/problem+json"));
    assert_eq!(answer.json()["code"], "quota_exceeded");
    assert_eq!(reservations(&pool, broke).await, 0);
    assert_eq!(seen.bodies().len(), before);

    // The unary answer carries OpenAI's object and created.
    let answer = stack
        .post(
            &bearer,
            "chat/completions",
            json!({"model": "qwen", "messages": user("hi")}),
        )
        .await;
    assert_eq!(answer.status, 200, "{}", answer.text);
    let body = answer.json();
    assert_eq!(body["object"], "chat.completion");
    assert!(body["created"].as_i64().unwrap() > 1_700_000_000);

    // A field the gateway cannot take is named.
    let answer = stack
        .post(
            &bearer,
            "chat/completions",
            json!({"model": "qwen", "messages": user("hi"), "stream": true, "logit_bias": {}}),
        )
        .await;
    assert_eq!(answer.status, 422, "{}", answer.text);
    assert_eq!(answer.json()["code"], "request_body_unprocessable");
    assert!(
        answer.json()["detail"]
            .as_str()
            .unwrap()
            .contains("`logit_bias`"),
        "{}",
        answer.text
    );
    // Sampling options (D-057) reach an OpenAI-compatible server as sent.
    let before = seen.bodies().len();
    let answer = stack
        .post(
            &bearer,
            "chat/completions",
            json!({"model": "qwen", "messages": user("hi"), "stream": true,
                   "top_p": 0.5, "top_k": 40, "stop": "END", "seed": 7}),
        )
        .await;
    assert_eq!(answer.status, 200, "{}", answer.text);
    let sent = seen.bodies()[before..].to_vec();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0]["top_p"], 0.5);
    assert_eq!(sent[0]["top_k"], 40);
    assert_eq!(sent[0]["stop"], json!(["END"]));
    assert_eq!(sent[0]["seed"], 7);
    // Out of bounds is refused naming the field, before anything is sent.
    let before = seen.bodies().len();
    let answer = stack
        .post(
            &bearer,
            "chat/completions",
            json!({"model": "qwen", "messages": user("hi"), "top_p": 1.5}),
        )
        .await;
    assert_eq!(answer.status, 422, "{}", answer.text);
    assert_eq!(answer.json()["code"], "sampling_invalid");
    assert!(
        answer.json()["detail"].as_str().unwrap().contains("top_p"),
        "{}",
        answer.text
    );
    assert_eq!(seen.bodies().len(), before);
    // Both max_tokens names is refused.
    let answer = stack
        .post(
            &bearer,
            "chat/completions",
            json!({"model": "qwen", "messages": user("hi"), "max_tokens": 10,
                   "max_completion_tokens": 10}),
        )
        .await;
    assert_eq!(
        answer.json()["code"],
        "max_tokens_invalid",
        "{}",
        answer.text
    );

    // A deployment not set to take tools says where to turn them on.
    let before = seen.bodies().len();
    let answer = stack
        .post(
            &bearer,
            "chat/completions",
            json!({"model": "plain", "messages": user("weather"), "tools": weather(),
                   "stream": true}),
        )
        .await;
    assert_eq!(answer.status, 422, "{}", answer.text);
    assert_eq!(answer.json()["code"], "tools_unsupported");
    assert!(
        answer.json()["detail"]
            .as_str()
            .unwrap()
            .contains("Tool calling"),
        "{}",
        answer.text
    );
    assert_eq!(seen.bodies().len(), before);
}
