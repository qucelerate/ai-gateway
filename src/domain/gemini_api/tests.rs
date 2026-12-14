use serde_json::json;

use super::*;
use crate::domain::inference::{
    ChatMessage, ChatRequest, ChatRole, ChoiceFinished, ContentPart, Embedding, ResponseCompletion,
    SafeMetadata, StreamChoiceDelta, TokenCounter, ToolCall, ToolCallDelta, ToolChoice,
    UsageSnapshot,
};
use crate::domain::public_request::chat_request;

const PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==";

/// The gateway's request for a Gemini body, through the same bounds as the
/// OpenAI-shaped API.
fn request(body: Value) -> ChatRequest {
    let (alias, request) = chat_request(chat_body("flash", body).unwrap()).unwrap();
    assert_eq!(alias, "flash");
    request
}

fn refused(body: Value) -> String {
    chat_body("flash", body).unwrap_err().0
}

#[test]
fn a_conversation_becomes_the_gateways_chat_request() {
    let request = request(json!({
        "systemInstruction": {"parts": [{"text": "Be brief."}]},
        "contents": [
            {"role": "user", "parts": [{"text": "Hi"}]},
            {"role": "model", "parts": [{"text": "Hello", "thought": true}, {"text": "Hello!"}]},
            {"parts": [{"text": "What is 2+2?"}]},
        ],
        "generationConfig": {"temperature": 0.5, "maxOutputTokens": 64, "candidateCount": 1, "responseMimeType": "text/plain"},
    }));
    let roles: Vec<_> = request.messages.iter().map(|m| m.role).collect();
    assert_eq!(
        roles,
        [
            ChatRole::System,
            ChatRole::User,
            ChatRole::Assistant,
            ChatRole::User
        ]
    );
    assert_eq!(request.messages[0].content, "Be brief.");
    // The model's thought is not replayed as what it said.
    assert_eq!(request.messages[2].content, "Hello!");
    assert_eq!(request.messages[3].content, "What is 2+2?");
    assert_eq!(request.temperature, Some(0.5));
    assert_eq!(request.max_tokens, Some(64));
}

#[test]
fn a_system_instruction_may_be_text_and_contents_one_content() {
    let request = request(json!({
        "systemInstruction": "Be brief.",
        "contents": {"role": "user", "parts": [{"text": "Hi"}]},
    }));
    assert_eq!(request.messages[0].content, "Be brief.");
    assert_eq!(request.messages[1].content, "Hi");
}

#[test]
fn images_and_audio_go_inline() {
    let request = request(json!({"contents": [{"role": "user", "parts": [
        {"text": "What is this?"},
        {"inlineData": {"mimeType": "image/png", "data": PNG}},
    ]}]}));
    let message = &request.messages[0];
    assert!(matches!(
        message.parts.as_slice(),
        [ContentPart::Text(_), ContentPart::Image(_)]
    ));
    assert!(request.uses_images());

    assert!(refused(json!({"contents": [{"parts": [{"fileData": {"mimeType": "image/png", "fileUri": "gs://b/x.png"}}]}]})).contains("inlineData"));
    assert!(refused(json!({"contents": [{"parts": [{"inlineData": {"mimeType": "video/mp4", "data": "AAAA"}}]}]})).contains("video/mp4"));
}

#[test]
fn function_calls_and_responses_pair_up_with_their_signatures() {
    let request = request(json!({
        "contents": [
            {"role": "user", "parts": [{"text": "Weather in Paris and Rome?"}]},
            {"role": "model", "parts": [
                {"functionCall": {"name": "weather", "args": {"city": "Paris"}}, "thoughtSignature": "c2ln"},
                {"functionCall": {"name": "weather", "args": {"city": "Rome"}}},
            ]},
            {"role": "user", "parts": [
                {"functionResponse": {"name": "weather", "response": {"temp": 21}}},
                {"functionResponse": {"name": "weather", "response": {"temp": 25}}},
            ]},
        ],
        "tools": [{"functionDeclarations": [{
            "name": "weather",
            "description": "Weather for a city",
            "parameters": {"type": "OBJECT", "properties": {"city": {"type": "STRING", "nullable": true}}, "required": ["city"], "propertyOrdering": ["city"]},
        }]}],
        "toolConfig": {"functionCallingConfig": {"mode": "ANY", "allowedFunctionNames": ["weather"]}},
    }));
    let calls = &request.messages[1].tool_calls;
    assert_eq!(calls[0].id.as_deref(), Some("call_1~sig~c2ln"));
    assert_eq!(calls[0].arguments, r#"{"city":"Paris"}"#);
    assert_eq!(calls[1].id.as_deref(), Some("call_2"));
    // Responses answer the earliest unanswered call of their name.
    assert_eq!(
        request.messages[2].tool_call_id.as_deref(),
        Some("call_1~sig~c2ln")
    );
    assert_eq!(request.messages[2].content, r#"{"temp":21}"#);
    assert_eq!(request.messages[3].tool_call_id.as_deref(), Some("call_2"));
    // Gemini's schema becomes JSON Schema.
    assert_eq!(
        request.tools[0].parameters,
        json!({"type": "object", "properties": {"city": {"type": ["string", "null"]}}, "required": ["city"]})
    );
    assert!(matches!(&request.tool_choice, Some(ToolChoice::Function(name)) if name == "weather"));
}

#[test]
fn calls_with_ids_are_answered_by_id() {
    let request = request(json!({
        "contents": [
            {"role": "user", "parts": [{"text": "Weather?"}]},
            {"role": "model", "parts": [
                {"functionCall": {"id": "a", "name": "weather", "args": {"city": "Paris"}}},
                {"functionCall": {"id": "b", "name": "weather", "args": {"city": "Rome"}}},
            ]},
            {"role": "user", "parts": [
                {"functionResponse": {"id": "b", "name": "weather", "response": {"temp": 25}}},
                {"functionResponse": {"id": "a", "name": "weather", "response": {"temp": 21}}},
            ]},
        ],
        "tools": [{"functionDeclarations": [{"name": "weather", "parametersJsonSchema": {"type": "object"}}]}],
    }));
    assert_eq!(request.messages[2].tool_call_id.as_deref(), Some("b"));
    assert_eq!(request.messages[3].tool_call_id.as_deref(), Some("a"));
    assert!(
        refused(json!({"contents": [
            {"role": "user", "parts": [{"functionResponse": {"name": "weather", "response": {}}}]},
        ]}))
        .contains("answers no unanswered functionCall")
    );
}

#[test]
fn a_repeated_call_is_answered_in_its_own_turn() {
    // The same function in two rounds, with the same id (as the Gemini
    // adapter numbers calls Gemini gives none) and different signatures.
    let round = |signature: &str, temperature: u32| {
        [
            json!({"role": "model", "parts": [{"functionCall": {"id": "call_0", "name": "weather", "args": {}}, "thoughtSignature": signature}]}),
            json!({"role": "user", "parts": [{"functionResponse": {"id": "call_0", "name": "weather", "response": {"temp": temperature}}}]}),
        ]
    };
    for by_id in [true, false] {
        let mut contents = vec![json!({"parts": [{"text": "Weather, twice?"}]})];
        contents.extend(round("czE=", 18));
        contents.extend(round("czI=", 19));
        if !by_id {
            for content in &mut contents {
                if let Some(response) = content["parts"][0].get_mut("functionResponse") {
                    response.as_object_mut().unwrap().remove("id");
                }
            }
        }
        let request = request(json!({
            "contents": contents,
            "tools": [{"functionDeclarations": [{"name": "weather"}]}],
        }));
        assert_eq!(
            request.messages[2].tool_call_id.as_deref(),
            Some("call_0~sig~czE=")
        );
        assert_eq!(
            request.messages[4].tool_call_id.as_deref(),
            Some("call_0~sig~czI=")
        );
    }
    // A response to a call an earlier turn already answered answers nothing.
    let mut contents = vec![json!({"parts": [{"text": "Weather?"}]})];
    contents.extend(round("czE=", 18));
    contents.push(json!({"role": "user", "parts": [{"functionResponse": {"id": "call_0", "name": "weather", "response": {}}}]}));
    assert!(refused(json!({"contents": contents})).contains("answers no unanswered functionCall"));
}

#[test]
fn tool_modes_map_to_the_gateways_choices() {
    let choice = |config: Value| {
        request(json!({
            "contents": [{"parts": [{"text": "Hi"}]}],
            "tools": [{"functionDeclarations": [{"name": "a"}, {"name": "b"}]}],
            "toolConfig": {"functionCallingConfig": config},
        }))
        .tool_choice
    };
    assert!(matches!(
        choice(json!({"mode": "AUTO"})),
        Some(ToolChoice::Auto)
    ));
    assert!(matches!(
        choice(json!({"mode": "NONE"})),
        Some(ToolChoice::None)
    ));
    assert!(matches!(
        choice(json!({"mode": "ANY"})),
        Some(ToolChoice::Required)
    ));
    let config = |config: Value| {
        refused(json!({
            "contents": [{"parts": [{"text": "Hi"}]}],
            "toolConfig": {"functionCallingConfig": config},
        }))
    };
    assert!(
        config(json!({"mode": "ANY", "allowedFunctionNames": ["a", "b"]})).contains("one function")
    );
    assert!(config(json!({"mode": "VALIDATED"})).contains("VALIDATED"));
}

#[test]
fn what_the_gateway_cannot_pass_on_is_refused_by_name() {
    let contents = json!([{"parts": [{"text": "Hi"}]}]);
    let with = |field: &str, value: Value| {
        let mut body = json!({"contents": contents});
        body[field] = value;
        refused(body)
    };
    let config = |config: Value| with("generationConfig", config);
    assert!(config(json!({"responseMimeType": "application/json"})).contains("responseSchema"));
    assert!(config(json!({"responseSchema": {"type": "OBJECT"}})).contains("application/json"));
    assert!(config(json!({"responseMimeType": "text/x.enum"})).contains("responseMimeType"));
    assert!(
        config(json!({"responseMimeType": "application/json",
                      "responseSchema": {"type": "ARRAY", "items": {"type": "STRING"}}}))
        .contains("OBJECT")
    );
    assert!(
        config(json!({"responseMimeType": "application/json",
                      "responseSchema": {"type": "OBJECT"},
                      "responseJsonSchema": {"type": "object"}}))
        .contains("not both")
    );
    let budget = config(json!({"thinkingConfig": {"thinkingBudget": 0}}));
    assert!(budget.contains("thinkingBudget") && budget.contains("use thinkingLevel"));
    assert!(
        config(json!({"thinkingConfig": {"thinkingLevel": "LOW", "thinkingBudget": 1024}}))
            .contains("thinkingBudget")
    );
    assert!(
        config(json!({"thinkingConfig": {"includeThoughts": true}})).contains("includeThoughts")
    );
    assert!(
        config(json!({"thinkingConfig": {"thinkingLevel": "EXTREME"}})).contains("thinkingLevel")
    );
    assert!(config(json!({"thinkingConfig": {"thinkingLevel": "none"}})).contains("thinkingLevel"));
    assert!(config(json!({"thinkingConfig": {"thinkingLevel": 2}})).contains("thinkingLevel"));
    assert!(config(json!({"thinkingConfig": {"mode": "x"}})).contains("thinkingConfig.mode"));
    assert!(config(json!({"thinkingConfig": "HIGH"})).contains("thinkingConfig"));
    assert!(config(json!({"presencePenalty": 0.5})).contains("presencePenalty"));
    assert!(config(json!({"stopSequences": "END"})).contains("stopSequences"));
    assert!(config(json!({"candidateCount": 2})).contains("candidateCount"));
    assert!(config(json!({"responseModalities": ["IMAGE"]})).contains("images"));
    assert!(with("safetySettings", json!([])).contains("safetySettings"));
    assert!(with("cachedContent", json!("cachedContents/x")).contains("cachedContent"));
    assert!(with("tools", json!([{"googleSearch": {}}])).contains("googleSearch"));
    assert!(with("tools", json!([{"codeExecution": {}}])).contains("codeExecution"));
    // A null option is no option.
    request(json!({"contents": contents, "generationConfig": {"topP": null}}));
    assert!(refused(json!({"contents": []})).contains("contents"));
    assert!(refused(json!({"contents": contents, "model": "models/other"})).contains("match"));
    request(json!({"contents": contents, "model": "models/flash"}));
}

fn choice(content: &str, calls: Vec<ToolCall>, reason: &str) -> ChatChoice {
    ChatChoice {
        index: 0,
        message: ChatMessage::text(ChatRole::Assistant, content),
        finish_reason: Some(FinishReason::new(reason)),
        tool_calls: calls,
        refusal: None,
        safety: Vec::new(),
        annotations: Vec::new(),
    }
}

fn usage() -> Usage {
    Usage::complete(
        TokenCounter::exact(10),
        TokenCounter::exact(5),
        Some(TokenCounter::exact(0)),
        Some(TokenCounter::exact(3)),
        None,
    )
    .unwrap()
}

#[test]
fn a_response_is_a_generate_content_response() {
    let response = ChatResponse::new(
        None,
        "gpt-x".to_owned(),
        vec![choice(
            "",
            vec![ToolCall {
                id: Some("call_1~sig~c2ln".to_owned()),
                name: Some("weather".to_owned()),
                arguments: r#"{"city":"Paris"}"#.to_owned(),
            }],
            "tool_calls",
        )],
        Some(UsageSnapshot::final_(usage()).unwrap()),
        SafeMetadata::default(),
    )
    .unwrap();
    assert_eq!(
        generate_response(&response, "flash", "req-1"),
        json!({
            "candidates": [{
                "index": 0,
                "content": {"role": "model", "parts": [{
                    "functionCall": {"id": "call_1", "name": "weather", "args": {"city": "Paris"}},
                    "thoughtSignature": "c2ln",
                }]},
                "finishReason": "STOP",
            }],
            "modelVersion": "flash",
            "responseId": "req-1",
            "usageMetadata": {"promptTokenCount": 10, "candidatesTokenCount": 5, "thoughtsTokenCount": 3, "totalTokenCount": 18},
        })
    );
    // What the response says goes back in the next request as it is.
    let replay = request(json!({
        "contents": [
            {"parts": [{"text": "Weather?"}]},
            generate_response(&response, "flash", "req-1")["candidates"][0]["content"].clone(),
            {"parts": [{"functionResponse": {"id": "call_1", "name": "weather", "response": {"temp": 21}}}]},
        ],
        "tools": [{"functionDeclarations": [{"name": "weather"}]}],
    }));
    assert_eq!(
        replay.messages[1].tool_calls[0].id.as_deref(),
        Some("call_1~sig~c2ln")
    );
    assert_eq!(
        replay.messages[2].tool_call_id.as_deref(),
        Some("call_1~sig~c2ln")
    );
}

#[test]
fn finish_reasons_use_geminis_names() {
    for (gateway, gemini) in [
        ("stop", "STOP"),
        ("length", "MAX_TOKENS"),
        ("content_filter", "SAFETY"),
        ("MAX_TOKENS", "MAX_TOKENS"),
        ("RECITATION", "RECITATION"),
        ("something_new", "OTHER"),
    ] {
        assert_eq!(finish_reason(&FinishReason::new(gateway)), gemini);
    }
}

#[test]
fn a_stream_sends_text_then_whole_calls_then_usage() {
    let mut stream = StreamTranslator::new("flash", "req-1");
    let delta = |text: &str| {
        ChatStreamEvent::ChoiceDelta(StreamChoiceDelta {
            choice_index: 0,
            content_delta: Some(text.to_owned()),
            refusal_delta: None,
            reasoning_delta: None,
            annotations: Vec::new(),
        })
    };
    let call = |id: Option<&str>, name: Option<&str>, args: &str| {
        ChatStreamEvent::ToolCallDelta(ToolCallDelta {
            choice_index: 0,
            tool_call_index: 0,
            id: id.map(str::to_owned),
            name: name.map(str::to_owned),
            arguments_delta: args.to_owned(),
        })
    };
    let mut chunks = Vec::new();
    for event in [
        delta("Let me check"),
        call(Some("c1"), Some("weather"), r#"{"city""#),
        call(None, None, r#":"Paris"}"#),
        ChatStreamEvent::ChoiceFinished(
            ChoiceFinished::new(0, FinishReason::new("tool_calls")).unwrap(),
        ),
        ChatStreamEvent::ResponseCompleted(
            ResponseCompletion::new(
                None,
                "m".to_owned(),
                Some(UsageSnapshot::final_(usage()).unwrap()),
            )
            .unwrap(),
        ),
    ] {
        chunks.extend(stream.event(event));
    }
    assert_eq!(chunks.len(), 3);
    assert_eq!(
        chunks[0]["candidates"][0]["content"]["parts"],
        json!([{"text": "Let me check"}])
    );
    assert_eq!(
        chunks[1]["candidates"][0],
        json!({"index": 0, "content": {"role": "model", "parts": [{"functionCall": {"id": "c1", "name": "weather", "args": {"city": "Paris"}}}]}, "finishReason": "STOP"})
    );
    assert_eq!(chunks[2]["usageMetadata"]["totalTokenCount"], 18);
    assert!(chunks[2].get("candidates").is_none());
    assert_eq!(chunks[2]["modelVersion"], "flash");
}

#[test]
fn embeddings_come_and_go_in_geminis_shapes() {
    let body = embed_body(
        "embed",
        json!({"model": "models/embed", "content": {"parts": [{"text": "a"}, {"text": "b"}]}}),
    )
    .unwrap();
    assert_eq!(body.input, ["a\nb"]);
    let batch = batch_embed_body(
        "embed",
        json!({"requests": [
            {"model": "models/embed", "content": {"parts": [{"text": "one"}]}},
            {"content": {"parts": [{"text": "two"}]}, "taskType": null},
        ]}),
    )
    .unwrap();
    assert_eq!(batch.input, ["one", "two"]);
    assert!(
        embed_body(
            "embed",
            json!({"content": {"parts": [{"text": "a"}]}, "taskType": "RETRIEVAL_QUERY"})
        )
        .unwrap_err()
        .0
        .contains("taskType")
    );
    assert!(
        embed_body(
            "embed",
            json!({"content": {"parts": [{"text": "a"}]}, "outputDimensionality": 256})
        )
        .unwrap_err()
        .0
        .contains("outputDimensionality")
    );
    assert!(
        batch_embed_body(
            "embed",
            json!({"requests": [{"model": "models/other", "content": {"parts": [{"text": "a"}]}}]})
        )
        .unwrap_err()
        .0
        .contains("match")
    );

    let response = EmbeddingResponse::new(
        None,
        "m".to_owned(),
        vec![
            Embedding::new(0, vec![0.5, 1.0]).unwrap(),
            Embedding::new(1, vec![2.0]).unwrap(),
        ],
        None,
    )
    .unwrap();
    assert_eq!(
        embed_response(&response, true),
        json!({"embeddings": [{"values": [0.5, 1.0]}, {"values": [2.0]}]})
    );
    assert_eq!(
        embed_response(&response, false),
        json!({"embedding": {"values": [0.5, 1.0]}})
    );
}

#[test]
fn errors_are_googles() {
    assert_eq!(
        google_error(429, "over budget", Some("quota_exceeded"), "req-1"),
        json!({"error": {
            "code": 429,
            "message": "over budget",
            "status": "RESOURCE_EXHAUSTED",
            "details": [{
                "@type": "type.googleapis.com/google.rpc.ErrorInfo",
                "reason": "quota_exceeded",
                "domain": "ai-gateway",
                "metadata": {"request_id": "req-1", "problem_code": "quota_exceeded"},
            }],
        }})
    );
    assert_eq!(google_status(422), "INVALID_ARGUMENT");
    assert_eq!(google_status(401), "UNAUTHENTICATED");
    assert_eq!(google_status(504), "DEADLINE_EXCEEDED");
}

#[test]
fn a_response_schema_becomes_the_gateways_structured_output() {
    let contents = json!([{"parts": [{"text": "List two colours"}]}]);
    // Google's Schema dialect becomes JSON Schema.
    let format = request(json!({
        "contents": contents,
        "generationConfig": {
            "responseMimeType": "application/json",
            "responseSchema": {
                "type": "OBJECT",
                "properties": {
                    "colours": {"type": "ARRAY", "items": {"type": "STRING"}},
                    "note": {"type": "STRING", "nullable": true},
                },
                "required": ["colours"],
                "propertyOrdering": ["colours", "note"],
            },
        },
    }))
    .response_format
    .unwrap();
    assert_eq!(format.name, "response");
    assert_eq!(format.strict, None);
    assert_eq!(
        format.schema,
        json!({
            "type": "object",
            "properties": {
                "colours": {"type": "array", "items": {"type": "string"}},
                "note": {"type": ["string", "null"]},
            },
            "required": ["colours"],
        })
    );
    // A nullable choice keeps null as one more choice.
    let format = request(json!({
        "contents": contents,
        "generationConfig": {
            "responseMimeType": "application/json",
            "responseSchema": {"type": "OBJECT", "properties": {"value": {
                "anyOf": [{"type": "STRING"}, {"type": "INTEGER"}], "nullable": true}}},
        },
    }))
    .response_format
    .unwrap();
    assert_eq!(
        format.schema["properties"]["value"],
        json!({"anyOf": [{"type": "string"}, {"type": "integer"}, {"type": "null"}]})
    );
    // JSON Schema passes as it is, under either spelling the SDKs use.
    for field in ["responseJsonSchema", "_responseJsonSchema"] {
        let schema = json!({"type": "object", "properties": {"n": {"type": "integer"}},
                            "additionalProperties": false});
        let mut config = json!({"responseMimeType": "application/json"});
        config[field] = schema.clone();
        let format = request(json!({"contents": contents, "generationConfig": config}))
            .response_format
            .unwrap();
        assert_eq!(format.schema, schema);
    }
    // Text asks for nothing.
    let plain = request(json!({"contents": contents,
                               "generationConfig": {"responseMimeType": "text/plain"}}));
    assert!(plain.response_format.is_none());
}

#[test]
fn a_thinking_level_becomes_the_gateways_reasoning_effort() {
    use crate::domain::inference::ReasoningEffort;
    let contents = json!([{"parts": [{"text": "Think it through"}]}]);
    let with = |config: Value| {
        request(json!({"contents": contents, "generationConfig": {"thinkingConfig": config}}))
            .reasoning_effort
    };
    // Upper case as Google's reference writes the enum, lower case as its
    // guides do: the same level.
    for (level, effort) in [
        ("MINIMAL", ReasoningEffort::Minimal),
        ("low", ReasoningEffort::Low),
        ("Medium", ReasoningEffort::Medium),
        ("HIGH", ReasoningEffort::High),
        ("xhigh", ReasoningEffort::Xhigh),
    ] {
        assert_eq!(
            with(json!({"thinkingLevel": level})),
            Some(effort),
            "{level}"
        );
    }
    // Unspecified, null, or thoughts left off ask for nothing more.
    assert_eq!(
        with(json!({"thinkingLevel": "THINKING_LEVEL_UNSPECIFIED"})),
        None
    );
    assert_eq!(with(json!({"thinkingLevel": null})), None);
    assert_eq!(
        with(json!({"thinkingLevel": "LOW", "includeThoughts": false})),
        Some(ReasoningEffort::Low)
    );
    let plain = request(json!({"contents": contents}));
    assert_eq!(plain.reasoning_effort, None);
}

#[test]
fn a_request_for_images_becomes_an_image_generation_body() {
    let body = json!({
        "contents": [{"role": "user", "parts": [{"text": "A lighthouse"}, {"text": "at dusk"}]}],
        "generationConfig": {
            "responseModalities": ["TEXT", "image"],
            "imageConfig": {"aspectRatio": "16:9", "imageSize": "2K"},
            "candidateCount": 2,
        },
    });
    assert!(asks_for_images(&body));
    let image = image_body("images", body).unwrap();
    assert_eq!(image.model, "images");
    assert_eq!(image.prompt, "A lighthouse\nat dusk");
    assert_eq!(image.n, Some(2));
    assert_eq!(image.size.as_deref(), Some("16:9"));
    assert_eq!(image.quality.as_deref(), Some("2K"));
    // A bare prompt, as the SDK sends a string, takes the route's defaults.
    let image = image_body(
        "images",
        json!({"contents": {"parts": [{"text": "A cat"}]},
               "generationConfig": {"responseModalities": ["IMAGE"]}}),
    )
    .unwrap();
    assert_eq!((image.n, image.size, image.quality), (None, None, None));
    assert!(!asks_for_images(
        &json!({"generationConfig": {"responseModalities": ["TEXT"]}})
    ));
}

#[test]
fn an_image_request_refuses_what_a_prompt_cannot_carry() {
    let config = json!({"responseModalities": ["IMAGE"]});
    let refused = |body: Value| image_body("images", body).unwrap_err().0;
    let user = |parts: Value| json!({"role": "user", "parts": parts});
    for (body, says) in [
        (
            json!({"contents": [user(json!([{"text": "a"}])), {"role": "model", "parts": [{"text": "b"}]}],
                   "generationConfig": config}),
            "one user turn",
        ),
        (
            json!({"contents": [{"role": "model", "parts": [{"text": "a"}]}], "generationConfig": config}),
            "must be the user's",
        ),
        (
            json!({"contents": [user(json!([{"text": "edit"}, {"inlineData": {"mimeType": "image/png", "data": PNG}}]))],
                   "generationConfig": config}),
            "does not edit images",
        ),
        (
            json!({"contents": [user(json!([{"text": "a"}]))], "generationConfig": config,
                   "systemInstruction": {"parts": [{"text": "s"}]}}),
            "systemInstruction is not supported",
        ),
        (
            json!({"contents": [user(json!([{"text": "a"}]))],
                   "generationConfig": {"responseModalities": ["IMAGE"], "temperature": 1}}),
            "generationConfig.temperature",
        ),
        (
            json!({"contents": [user(json!([{"text": "a"}]))],
                   "generationConfig": {"responseModalities": ["IMAGE", "AUDIO"]}}),
            "TEXT and IMAGE only",
        ),
        (
            json!({"contents": [user(json!([{"text": "a"}]))],
                   "generationConfig": {"responseModalities": ["IMAGE"], "imageConfig": {"personGeneration": "ALLOW_ALL"}}}),
            "imageConfig.personGeneration",
        ),
        (
            json!({"contents": [user(json!([{"text": "a"}]))],
                   "generationConfig": {"responseModalities": ["IMAGE"], "candidateCount": "2"}}),
            "candidateCount",
        ),
        (
            json!({"model": "models/other", "contents": [user(json!([{"text": "a"}]))], "generationConfig": config}),
            "must match",
        ),
        (
            json!({"contents": [{"role": "user", "parts": [{"text": "a"}], "metadata": {}}],
                   "generationConfig": config}),
            "contents[0].metadata is not supported",
        ),
    ] {
        let message = refused(body);
        assert!(message.contains(says), "{message} lacks {says}");
    }
}

#[test]
fn generated_images_answer_as_inline_data_candidates() {
    use crate::domain::inference::{GeneratedImage, ImageGenerationResponse};
    let image = || GeneratedImage::from_base64(PNG.to_owned(), None).unwrap();
    let response =
        ImageGenerationResponse::new(None, "gemini-image".into(), 0, vec![image(), image()], None)
            .unwrap();
    let body = image_response(&response, "images", "request-id");
    assert_eq!(body["modelVersion"], "images");
    assert_eq!(body["responseId"], "request-id");
    let candidates = body["candidates"].as_array().unwrap();
    assert_eq!(candidates.len(), 2);
    assert_eq!(candidates[1]["index"], 1);
    assert_eq!(candidates[0]["finishReason"], "STOP");
    assert_eq!(
        candidates[0]["content"]["parts"],
        json!([{"inlineData": {"mimeType": "image/png", "data": PNG}}])
    );
    assert!(body.get("usageMetadata").is_none());
}

#[test]
fn sampling_options_become_the_gateways() {
    use crate::domain::inference::Sampling;
    let contents = json!([{"role": "user", "parts": [{"text": "Hi"}]}]);
    let sampled = request(json!({
        "contents": contents,
        "generationConfig": {"topP": 0.5, "topK": 40, "stopSequences": ["END"], "seed": 7},
    }));
    assert_eq!(
        sampled.sampling,
        Sampling {
            top_p: Some(0.5),
            top_k: Some(40),
            stop: vec!["END".to_owned()],
            seed: Some(7),
        }
    );
    // The gateway's bounds apply, naming the field.
    let out_of_bounds = chat_request(
        chat_body(
            "flash",
            json!({"contents": contents, "generationConfig": {"topP": 2}}),
        )
        .unwrap(),
    )
    .unwrap_err();
    assert_eq!(
        out_of_bounds,
        crate::domain::public_request::RequestBoundError::SamplingInvalid(
            "top_p must be a number from 0 to 1"
        )
    );
}
