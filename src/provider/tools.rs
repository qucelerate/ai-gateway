//! Tool calling shared by the adapters (D-032): the OpenAI wire shape the
//! OpenAI-compatible families send, and helpers every mapping uses.

use serde::Serialize;
use serde_json::{Value, json};

use crate::domain::inference::{
    ChatMessage, ChatRequest, ContentPart, ProviderError, ProviderErrorCategory, ReasoningEffort,
    ToolChoice,
};

/// A tool call's arguments as the JSON object providers other than OpenAI's
/// take. The public request checked they are one; anything else is refused
/// rather than sent changed.
pub(crate) fn tool_arguments(arguments: &str) -> Result<Value, ProviderError> {
    match serde_json::from_str::<Value>(arguments) {
        Ok(value) if value.is_object() => Ok(value),
        _ => Err(ProviderError::new(ProviderErrorCategory::InvalidRequest)),
    }
}

/// An assistant message's tool calls on the OpenAI wire.
#[derive(Serialize)]
pub(crate) struct WireToolCall {
    id: String,
    #[serde(rename = "type")]
    kind: &'static str,
    function: WireFunctionCall,
}

#[derive(Serialize)]
struct WireFunctionCall {
    name: String,
    arguments: String,
}

/// `message`'s tool calls in OpenAI's shape, or `None` when it makes none.
/// The public request gives every call an id and a name.
pub(crate) fn wire_tool_calls(message: &ChatMessage) -> Option<Vec<WireToolCall>> {
    (!message.tool_calls.is_empty()).then(|| {
        message
            .tool_calls
            .iter()
            .map(|call| WireToolCall {
                id: call.id.clone().unwrap_or_default(),
                kind: "function",
                function: WireFunctionCall {
                    name: call.name.clone().unwrap_or_default(),
                    arguments: call.arguments.clone(),
                },
            })
            .collect()
    })
}

/// A message's content on the OpenAI wire: its text, or its parts where it
/// carries images (D-036), or null when an assistant message only calls
/// tools, as OpenAI documents.
pub(crate) fn wire_content(message: &ChatMessage) -> Option<Value> {
    if !message.parts.is_empty() {
        return Some(Value::Array(
            message
                .parts
                .iter()
                .map(|part| match part {
                    ContentPart::Text(text) => json!({"type": "text", "text": text}),
                    ContentPart::Image(image) => {
                        let mut url = json!({"url": image.data_url()});
                        if let Some(detail) = image.detail() {
                            url["detail"] = json!(detail.as_str());
                        }
                        json!({"type": "image_url", "image_url": url})
                    }
                    // Audio (D-038), as OpenAI's audio models take it.
                    ContentPart::Audio(audio) => json!({
                    "type": "input_audio",
                    "input_audio": {"data": audio.base64(), "format": audio.format().as_str()},
                    }),
                })
                .collect(),
        ));
    }
    (!(message.content.is_empty() && !message.tool_calls.is_empty()))
        .then(|| Value::String(message.content.clone()))
}

/// The request's tools, tool choice and parallel calls as OpenAI's Chat
/// Completions fields, or nothing when it defines no tools; and its
/// structured output as `response_format` (D-040).
#[derive(Serialize)]
pub(crate) struct WireTools {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) tools: Option<Vec<Value>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) tool_choice: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) parallel_tool_calls: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) response_format: Option<Value>,
    /// OpenAI's `reasoning_effort` (D-041), the level as it is named.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) reasoning_effort: Option<&'static str>,
}

/// The request's structured output as OpenAI's `response_format` (D-040).
pub(crate) fn wire_response_format(request: &ChatRequest) -> Option<Value> {
    request.response_format.as_ref().map(|format| {
        let mut spec = json!({"name": format.name, "schema": format.schema});
        if let Some(description) = &format.description {
            spec["description"] = json!(description);
        }
        if let Some(strict) = format.strict {
            spec["strict"] = json!(strict);
        }
        json!({"type": "json_schema", "json_schema": spec})
    })
}

/// `schema` with every object schema in it closed (`additionalProperties:
/// false`) where it does not say: Anthropic's structured outputs, and
/// Bedrock's, take only closed objects (D-040), as their SDKs send them.
/// An object that sets `additionalProperties` keeps it, so a provider
/// refuses what it cannot hold rather than the gateway changing it.
pub(crate) fn closed_objects(schema: &Value) -> Value {
    match schema {
        Value::Object(map) => {
            let mut out = serde_json::Map::with_capacity(map.len() + 1);
            for (key, value) in map {
                let value = match key.as_str() {
                    // Maps of names to schemas.
                    "properties" | "$defs" | "definitions" | "patternProperties" => match value {
                        Value::Object(entries) => Value::Object(
                            entries
                                .iter()
                                .map(|(name, entry)| (name.clone(), closed_objects(entry)))
                                .collect(),
                        ),
                        other => other.clone(),
                    },
                    // Schemas, or lists of them.
                    "items" | "prefixItems" | "anyOf" | "allOf" | "oneOf" | "not"
                    | "additionalItems" | "contains" => match value {
                        Value::Array(entries) => {
                            Value::Array(entries.iter().map(closed_objects).collect())
                        }
                        other => closed_objects(other),
                    },
                    _ => value.clone(),
                };
                out.insert(key.clone(), value);
            }
            let is_object = match map.get("type") {
                Some(Value::String(kind)) => kind == "object",
                Some(Value::Array(kinds)) => kinds.iter().any(|kind| kind == "object"),
                _ => false,
            };
            if is_object && !out.contains_key("additionalProperties") {
                out.insert("additionalProperties".to_owned(), Value::Bool(false));
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}

/// The request's reasoning effort as Claude's `output_config.effort`
/// (D-041), on Anthropic's API, Azure AI Foundry, Agent Platform and
/// Bedrock alike. Claude has no `none` or `minimal` level: those are
/// refused before anything is sent. Which of the others a model takes is
/// the catalog's to say, so they pass as they are.
pub(crate) fn claude_effort(request: &ChatRequest) -> Result<Option<&'static str>, ProviderError> {
    match request.reasoning_effort {
        None => Ok(None),
        Some(ReasoningEffort::None | ReasoningEffort::Minimal) => Err(ProviderError::not_sent(
            ProviderErrorCategory::UnsupportedFeature,
        )),
        Some(effort) => Ok(Some(effort.as_str())),
    }
}

pub(crate) fn wire_tools(request: &ChatRequest) -> WireTools {
    let response_format = wire_response_format(request);
    let reasoning_effort = request.reasoning_effort.map(ReasoningEffort::as_str);
    if request.tools.is_empty() {
        return WireTools {
            tools: None,
            tool_choice: None,
            parallel_tool_calls: None,
            response_format,
            reasoning_effort,
        };
    }
    WireTools {
        tools: Some(
            request
                .tools
                .iter()
                .map(|tool| {
                    let mut function = json!({
                        "name": tool.name,
                        "parameters": tool.parameters,
                    });
                    if let Some(description) = &tool.description {
                        function["description"] = json!(description);
                    }
                    json!({"type": "function", "function": function})
                })
                .collect(),
        ),
        tool_choice: request.tool_choice.as_ref().map(|choice| match choice {
            ToolChoice::Auto => json!("auto"),
            ToolChoice::None => json!("none"),
            ToolChoice::Required => json!("required"),
            ToolChoice::Function(name) => {
                json!({"type": "function", "function": {"name": name}})
            }
        }),
        parallel_tool_calls: request.parallel_tool_calls,
        response_format,
        reasoning_effort,
    }
}

/// A conversation with two parallel calls answered, in the contract's
/// terms, for the adapters' mapping tests.
#[cfg(test)]
pub(crate) fn tool_conversation() -> ChatRequest {
    use crate::domain::inference::{ChatRole, ToolCall, ToolDefinition};
    ChatRequest {
        messages: vec![
            ChatMessage::text(ChatRole::System, "be brief"),
            ChatMessage::text(ChatRole::User, "weather in Paris and Rome?"),
            ChatMessage {
                tool_calls: vec![
                    ToolCall {
                        id: Some("toolu_01".into()),
                        name: Some("get_weather".into()),
                        arguments: r#"{"city":"Paris"}"#.into(),
                    },
                    ToolCall {
                        id: Some("toolu_02".into()),
                        name: Some("get_weather".into()),
                        arguments: r#"{"city":"Rome"}"#.into(),
                    },
                ],
                ..ChatMessage::text(ChatRole::Assistant, "Checking.")
            },
            ChatMessage {
                tool_call_id: Some("toolu_01".into()),
                ..ChatMessage::text(ChatRole::Tool, "18C")
            },
            ChatMessage {
                tool_call_id: Some("toolu_02".into()),
                ..ChatMessage::text(ChatRole::Tool, "24C")
            },
        ],
        tools: vec![ToolDefinition {
            name: "get_weather".into(),
            description: Some("Current weather".into()),
            parameters: json!({"type": "object", "properties": {"city": {"type": "string"}}}),
        }],
        max_tokens: Some(64),
        ..Default::default()
    }
}

/// A user message of text, an empty text part and an image, then more text
/// (D-036): what every adapter's image mapping is tested with.
#[cfg(test)]
pub(crate) fn image_request() -> ChatRequest {
    use crate::domain::inference::ChatRole;
    use crate::domain::media::{ImageDetail, ImageInput, tests::png_data_url};
    let image = ImageInput::from_data_url(&png_data_url(64, 32), Some(ImageDetail::Low)).unwrap();
    ChatRequest {
        messages: vec![ChatMessage {
            parts: vec![
                ContentPart::Text("What is this?".into()),
                ContentPart::Text(String::new()),
                ContentPart::Image(image),
                ContentPart::Text("Be brief.".into()),
            ],
            ..ChatMessage::text(ChatRole::User, "What is this?\n\nBe brief.")
        }],
        ..Default::default()
    }
}

/// A request for an answer held to a schema (D-040): what every adapter's
/// structured output mapping is tested with.
#[cfg(test)]
pub(crate) fn structured_request() -> ChatRequest {
    use crate::domain::inference::{ChatRole, JsonSchemaFormat};
    ChatRequest {
        messages: vec![ChatMessage::text(ChatRole::User, "Name a colour")],
        response_format: Some(JsonSchemaFormat {
            name: "colour".into(),
            description: Some("One colour".into()),
            schema: structured_schema(),
            strict: Some(true),
        }),
        ..Default::default()
    }
}

#[cfg(test)]
pub(crate) fn structured_schema() -> Value {
    json!({"type": "object", "properties": {"name": {"type": "string"}},
           "required": ["name"], "additionalProperties": false})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn objects_are_closed_where_they_do_not_say() {
        let schema = json!({
            "type": "object",
            "properties": {
                "list": {"type": "array", "items": {"type": "object", "properties": {}}},
                "either": {"anyOf": [{"type": "object"}, {"type": "string"}]},
                "open": {"type": "object", "additionalProperties": true},
                "maybe": {"type": ["object", "null"]},
            },
            "$defs": {"thing": {"type": "object"}},
        });
        assert_eq!(
            closed_objects(&schema),
            json!({
                "type": "object",
                "properties": {
                    "list": {"type": "array", "items": {"type": "object", "properties": {},
                                                        "additionalProperties": false}},
                    "either": {"anyOf": [{"type": "object", "additionalProperties": false},
                                         {"type": "string"}]},
                    "open": {"type": "object", "additionalProperties": true},
                    "maybe": {"type": ["object", "null"], "additionalProperties": false},
                },
                "$defs": {"thing": {"type": "object", "additionalProperties": false}},
                "additionalProperties": false,
            })
        );
        // A property named like a keyword is a name, not a keyword.
        let named = json!({"type": "object", "properties": {"items": {"type": "string"}}});
        assert_eq!(
            closed_objects(&named)["properties"]["items"],
            json!({"type": "string"})
        );
    }

    #[test]
    fn openai_wire_carries_a_json_schema_response_format() {
        let wire = serde_json::to_value(wire_tools(&structured_request())).unwrap();
        assert_eq!(
            wire,
            json!({"response_format": {"type": "json_schema", "json_schema": {
                "name": "colour", "description": "One colour",
                "schema": structured_schema(), "strict": true}}})
        );
        let plain = serde_json::to_value(wire_tools(&tool_conversation())).unwrap();
        assert!(plain.get("response_format").is_none());
    }

    #[test]
    fn openai_wire_carries_reasoning_effort_only_when_asked() {
        use crate::domain::inference::ReasoningEffort;
        for effort in ReasoningEffort::ALL {
            let request = ChatRequest {
                reasoning_effort: Some(effort),
                ..Default::default()
            };
            assert_eq!(
                serde_json::to_value(wire_tools(&request)).unwrap(),
                json!({"reasoning_effort": effort.as_str()})
            );
        }
        assert_eq!(
            serde_json::to_value(wire_tools(&ChatRequest::default())).unwrap(),
            json!({})
        );
    }
    use crate::domain::inference::{ChatRole, ToolCall, ToolDefinition};

    #[test]
    fn openai_wire_carries_image_parts_in_order() {
        let request = image_request();
        let image = request.messages[0].images().next().unwrap().clone();
        assert_eq!(
            wire_content(&request.messages[0]),
            Some(json!([
                {"type": "text", "text": "What is this?"},
                {"type": "text", "text": ""},
                {"type": "image_url", "image_url": {"url": image.data_url(), "detail": "low"}},
                {"type": "text", "text": "Be brief."}
            ]))
        );
        // Text alone is still a string.
        assert_eq!(
            wire_content(&ChatMessage::text(ChatRole::User, "hi")),
            Some(json!("hi"))
        );
    }

    #[test]
    fn openai_wire_carries_tools_choice_and_calls() {
        let request = ChatRequest {
            messages: vec![ChatMessage {
                tool_calls: vec![ToolCall {
                    id: Some("call_1".into()),
                    name: Some("lookup".into()),
                    arguments: r#"{"q":"x"}"#.into(),
                }],
                ..ChatMessage::text(ChatRole::Assistant, "")
            }],
            tools: vec![ToolDefinition {
                name: "lookup".into(),
                description: Some("Looks it up".into()),
                parameters: json!({"type": "object", "properties": {"q": {"type": "string"}}}),
            }],
            tool_choice: Some(ToolChoice::Function("lookup".into())),
            parallel_tool_calls: Some(false),
            ..Default::default()
        };
        let wire = wire_tools(&request);
        assert_eq!(
            Value::Array(wire.tools.unwrap()),
            json!([{"type": "function", "function": {
                "name": "lookup", "description": "Looks it up",
                "parameters": {"type": "object", "properties": {"q": {"type": "string"}}}}}])
        );
        assert_eq!(
            wire.tool_choice.unwrap(),
            json!({"type": "function", "function": {"name": "lookup"}})
        );
        assert_eq!(wire.parallel_tool_calls, Some(false));
        assert_eq!(
            serde_json::to_value(wire_tool_calls(&request.messages[0])).unwrap(),
            json!([{"id": "call_1", "type": "function",
                    "function": {"name": "lookup", "arguments": "{\"q\":\"x\"}"}}])
        );
        let without = wire_tools(&ChatRequest::default());
        assert!(without.tools.is_none() && without.tool_choice.is_none());
        assert_eq!(wire_content(&request.messages[0]), None);
        assert!(wire_tool_calls(&ChatMessage::text(ChatRole::User, "hi")).is_none());
        assert!(tool_arguments("[1]").is_err());
        assert_eq!(tool_arguments(r#"{"a":1}"#).unwrap(), json!({"a": 1}));
    }
}
