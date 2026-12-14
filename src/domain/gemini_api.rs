//! Gemini API compatibility (Phase 18): Google's `generateContent` and
//! `embedContent` shapes, translated to and from the gateway's own chat and
//! embedding requests, so an app written for the Gemini API (Google AI
//! Studio, `@google/genai`) runs through the gateway with only its base URL
//! and key changed. The translated request goes through the same bounds,
//! routing, budgets and accounting as one sent to the OpenAI-shaped API.
//!
//! What has no equivalent on the gateway's request (penalties, logprobs
//! and other sampling options beyond temperature, `topP`, `topK`,
//! `stopSequences` and `seed` (D-057), safety settings, cached content,
//! Google's built-in tools) is refused with the field named, before
//! anything is held, rather than dropped.

use std::collections::BTreeMap;

use serde_json::{Map, Value, json};

use super::inference::{
    ChatChoice, ChatResponse, ChatStreamEvent, EmbeddingResponse, FinishReason, Usage,
};
use super::public_request::{
    ChatBody, EmbeddingBody, FunctionType, ImageGenerationBody, PublicContent, PublicFunction,
    PublicFunctionCall, PublicFunctionName, PublicMessage, PublicNamedToolChoice, PublicTool,
    PublicToolCall, PublicToolChoice,
};

/// What joins a call's id to the thought signature Gemini gave with it, as
/// the Gemini adapter carries it in a call's id (D-032). Base64 signatures
/// never contain it.
const SIGNATURE_SEPARATOR: &str = "~sig~";

/// A request the gateway cannot take: the message names what is wrong, as
/// Google's `INVALID_ARGUMENT` errors do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Invalid(pub String);

fn invalid(message: impl Into<String>) -> Invalid {
    Invalid(message.into())
}

/// The fields of `generationConfig` the gateway passes on.
const GENERATION_FIELDS: &[&str] = &[
    "temperature",
    "topP",
    "topK",
    "stopSequences",
    "seed",
    "maxOutputTokens",
    "candidateCount",
    "responseMimeType",
    "responseModalities",
    "responseSchema",
    "responseJsonSchema",
    "_responseJsonSchema",
    "thinkingConfig",
];

/// Why a field of `generationConfig` is refused.
fn unsupported_generation_field(name: &str) -> String {
    format!("generationConfig.{name} is not supported by the gateway")
}

/// `body`, a `GenerateContentRequest`, as the chat request it asks for on
/// alias `model`, with the end user the client names nowhere (the
/// `Gateway-End-User` header still applies).
pub fn chat_body(model: &str, body: Value) -> Result<ChatBody, Invalid> {
    let Value::Object(mut body) = body else {
        return Err(invalid("the request body must be a JSON object"));
    };
    // The SDK may repeat the model in the body; it must agree with the path.
    if let Some(named) = body.remove("model")
        && named.as_str().map(model_name) != Some(model)
    {
        return Err(invalid(
            "model in the body must match the model in the path",
        ));
    }
    let contents = match body.remove("contents") {
        Some(Value::Array(contents)) if !contents.is_empty() => contents,
        Some(Value::Object(content)) => vec![Value::Object(content)],
        _ => return Err(invalid("contents must be a non-empty array of Content")),
    };
    let mut messages = Vec::new();
    if let Some(system) = body.remove("systemInstruction") {
        messages.push(PublicMessage {
            role: "system".to_owned(),
            content: Some(PublicContent::Text(system_text(system)?)),
            tool_calls: None,
            tool_call_id: None,
            reasoning_content: None,
        });
    }
    let mut calls = Calls::default();
    for (index, content) in contents.into_iter().enumerate() {
        content_messages(content, index, &mut calls, &mut messages)?;
    }
    let tools = match body.remove("tools") {
        None | Some(Value::Null) => None,
        Some(value) => Some(tools(value)?),
    };
    let tool_choice = match body.remove("toolConfig") {
        None | Some(Value::Null) => None,
        Some(value) => tool_choice(value)?,
    };
    let Generation {
        temperature,
        max_tokens,
        response_format,
        reasoning_effort,
        top_p,
        top_k,
        stop,
        seed,
    } = match body.remove("generationConfig") {
        None | Some(Value::Null) => Generation::default(),
        Some(value) => generation_config(value)?,
    };
    if let Some(field) = body.keys().next() {
        return Err(invalid(match field.as_str() {
            "safetySettings" => "safetySettings is not supported: the gateway does not pass safety settings to the model".to_owned(),
            "cachedContent" => "cachedContent is not supported: the gateway does not use Gemini's context caches".to_owned(),
            other => format!("{other} is not supported by the gateway"),
        }));
    }
    Ok(ChatBody {
        model: model.to_owned(),
        messages,
        temperature,
        max_tokens,
        max_completion_tokens: None,
        stream: None,
        stream_options: None,
        user: None,
        tools,
        tool_choice,
        parallel_tool_calls: None,
        response_format,
        reasoning_effort,
        top_p,
        top_k,
        stop,
        seed,
    })
}

/// A model name as Gemini clients write it, with or without `models/`.
pub fn model_name(name: &str) -> &str {
    name.strip_prefix("models/").unwrap_or(name)
}

pub(crate) fn system_text(system: Value) -> Result<String, Invalid> {
    match system {
        Value::String(text) => Ok(text),
        Value::Object(mut content) => {
            let Some(Value::Array(parts)) = content.remove("parts") else {
                return Err(invalid("systemInstruction must have parts"));
            };
            content.remove("role");
            if !content.is_empty() {
                return Err(invalid("systemInstruction has only role and parts"));
            }
            let mut text = String::new();
            for part in parts {
                match part {
                    Value::Object(mut part) if part.len() == 1 => {
                        let Some(Value::String(fragment)) = part.remove("text") else {
                            return Err(invalid("systemInstruction takes text parts only"));
                        };
                        if !text.is_empty() {
                            text.push('\n');
                        }
                        text.push_str(&fragment);
                    }
                    _ => return Err(invalid("systemInstruction takes text parts only")),
                }
            }
            Ok(text)
        }
        _ => Err(invalid("systemInstruction must be a Content or text")),
    }
}

/// The calls the conversation's model turns made, so a `functionResponse`
/// finds the call it answers among the unanswered calls of the latest model
/// turn: by id where both have one, else the earliest of that name (Gemini
/// matches by name). Ids repeat across turns (Gemini's, or the `call_0` the
/// gateway gives a call Gemini left without one), so earlier turns are
/// never searched.
#[derive(Default)]
struct Calls {
    made: Vec<Call>,
    numbered: usize,
    /// The latest model turn, counted from 1.
    turn: usize,
}

struct Call {
    /// Gemini's id, or none when the call had none.
    id: Option<String>,
    name: String,
    /// The id the gateway's request carries.
    gateway_id: String,
    answered: bool,
    turn: usize,
}

impl Calls {
    fn add(&mut self, id: Option<String>, name: String, signature: Option<&str>) -> String {
        let base = id.clone().unwrap_or_else(|| {
            self.numbered += 1;
            format!("call_{}", self.numbered)
        });
        let gateway_id = match signature {
            Some(signature) => format!("{base}{SIGNATURE_SEPARATOR}{signature}"),
            None => base,
        };
        self.made.push(Call {
            id,
            name,
            gateway_id: gateway_id.clone(),
            answered: false,
            turn: self.turn,
        });
        gateway_id
    }

    fn answer(&mut self, id: Option<&str>, name: &str) -> Result<String, Invalid> {
        let turn = self.turn;
        let mut open = self
            .made
            .iter_mut()
            .filter(|call| call.turn == turn && !call.answered && call.name == name);
        let call = match id {
            Some(id) => open.find(|call| call.id.as_deref() == Some(id)),
            None => open.next(),
        };
        let Some(call) = call else {
            return Err(invalid(format!(
                "the functionResponse for {name} answers no unanswered functionCall of the model turn before it"
            )));
        };
        call.answered = true;
        Ok(call.gateway_id.clone())
    }
}

fn content_messages(
    content: Value,
    index: usize,
    calls: &mut Calls,
    messages: &mut Vec<PublicMessage>,
) -> Result<(), Invalid> {
    let Value::Object(mut content) = content else {
        return Err(invalid(format!(
            "contents[{index}] must be a Content object"
        )));
    };
    let role = match content.remove("role") {
        None | Some(Value::Null) => "user".to_owned(),
        Some(Value::String(role)) => role,
        Some(_) => return Err(invalid(format!("contents[{index}].role must be text"))),
    };
    let Some(Value::Array(parts)) = content.remove("parts") else {
        return Err(invalid(format!("contents[{index}].parts must be an array")));
    };
    if let Some(field) = content.keys().next() {
        return Err(invalid(format!(
            "contents[{index}].{field} is not supported by the gateway"
        )));
    }
    match role.as_str() {
        "user" | "function" => user_messages(parts, index, calls, messages),
        "model" => model_message(parts, index, calls, messages),
        _ => Err(invalid(format!(
            "contents[{index}].role must be user or model"
        ))),
    }
}

fn user_messages(
    parts: Vec<Value>,
    index: usize,
    calls: &mut Calls,
    messages: &mut Vec<PublicMessage>,
) -> Result<(), Invalid> {
    // A user turn's function responses go first, as tool messages, then
    // whatever else it says as one user message.
    let mut said = Vec::new();
    for part in parts {
        let Value::Object(mut part) = part else {
            return Err(invalid(format!(
                "contents[{index}].parts must be Part objects"
            )));
        };
        // Thought signatures belong to model turns; a client may echo one.
        part.remove("thoughtSignature");
        if let Some(response) = part.remove("functionResponse") {
            only_field(&part, index, "functionResponse")?;
            let Value::Object(mut response) = response else {
                return Err(invalid("a functionResponse must be an object"));
            };
            let Some(Value::String(name)) = response.remove("name") else {
                return Err(invalid("a functionResponse must have a name"));
            };
            let id = match response.remove("id") {
                Some(Value::String(id)) => Some(id),
                None | Some(Value::Null) => None,
                Some(_) => return Err(invalid("a functionResponse's id must be text")),
            };
            let result = response
                .remove("response")
                .unwrap_or(Value::Object(Map::new()));
            if let Some(field) = response.keys().next() {
                return Err(invalid(format!(
                    "functionResponse.{field} is not supported by the gateway"
                )));
            }
            let gateway_id = calls.answer(id.as_deref(), &name)?;
            messages.push(PublicMessage {
                role: "tool".to_owned(),
                content: Some(PublicContent::Text(result.to_string())),
                tool_calls: None,
                tool_call_id: Some(gateway_id),
                reasoning_content: None,
            });
        } else {
            said.push(user_part(part, index)?);
        }
    }
    if said.is_empty() {
        return Ok(());
    }
    let content = match said.as_slice() {
        [single] if single["type"] == "text" => {
            PublicContent::Text(single["text"].as_str().unwrap_or_default().to_owned())
        }
        _ => PublicContent::Parts(said),
    };
    messages.push(PublicMessage {
        role: "user".to_owned(),
        content: Some(content),
        tool_calls: None,
        tool_call_id: None,
        reasoning_content: None,
    });
    Ok(())
}

fn only_field(part: &Map<String, Value>, index: usize, kept: &str) -> Result<(), Invalid> {
    match part.keys().next() {
        Some(field) => Err(invalid(format!(
            "contents[{index}]: a {kept} part cannot also carry {field}"
        ))),
        None => Ok(()),
    }
}

/// One part of a user turn in OpenAI's part shape, which the gateway's
/// request bounds then check (images and audio as inline bytes only).
fn user_part(mut part: Map<String, Value>, index: usize) -> Result<Value, Invalid> {
    if let Some(text) = part.remove("text") {
        part.remove("thought");
        only_field(&part, index, "text")?;
        let Value::String(text) = text else {
            return Err(invalid(format!("contents[{index}]: text must be text")));
        };
        return Ok(json!({"type": "text", "text": text}));
    }
    if let Some(data) = part.remove("inlineData") {
        only_field(&part, index, "inlineData")?;
        let Value::Object(mut data) = data else {
            return Err(invalid("inlineData must be an object"));
        };
        let (Some(Value::String(mime)), Some(Value::String(bytes))) =
            (data.remove("mimeType"), data.remove("data"))
        else {
            return Err(invalid("inlineData must have mimeType and data"));
        };
        data.remove("displayName");
        if let Some(field) = data.keys().next() {
            return Err(invalid(format!(
                "inlineData.{field} is not supported by the gateway"
            )));
        }
        let mime = mime.to_ascii_lowercase();
        if mime.starts_with("image/") {
            return Ok(
                json!({"type": "image_url", "image_url": {"url": format!("data:{mime};base64,{bytes}")}}),
            );
        }
        let format = match mime.as_str() {
            "audio/wav" | "audio/x-wav" | "audio/wave" => "wav",
            "audio/mp3" | "audio/mpeg" => "mp3",
            _ => {
                return Err(invalid(format!(
                    "inlineData of type {mime} is not supported: the gateway takes images (PNG, JPEG, GIF, WebP) and WAV or MP3 audio"
                )));
            }
        };
        return Ok(
            json!({"type": "input_audio", "input_audio": {"data": bytes, "format": format}}),
        );
    }
    Err(invalid(match part.keys().next().map(String::as_str) {
        Some("fileData") => {
            "fileData is not supported: send the file's bytes as inlineData".to_owned()
        }
        Some("functionCall") => {
            format!("contents[{index}]: a functionCall belongs in a model turn")
        }
        Some(field) => format!("contents[{index}]: {field} parts are not supported by the gateway"),
        None => format!("contents[{index}]: a part must have text, inlineData or functionResponse"),
    }))
}

fn model_message(
    parts: Vec<Value>,
    index: usize,
    calls: &mut Calls,
    messages: &mut Vec<PublicMessage>,
) -> Result<(), Invalid> {
    calls.turn += 1;
    let mut text = String::new();
    let mut tool_calls = Vec::new();
    for part in parts {
        let Value::Object(mut part) = part else {
            return Err(invalid(format!(
                "contents[{index}].parts must be Part objects"
            )));
        };
        let signature = match part.remove("thoughtSignature") {
            Some(Value::String(signature)) => Some(signature),
            _ => None,
        };
        if let Some(call) = part.remove("functionCall") {
            only_field(&part, index, "functionCall")?;
            let Value::Object(mut call) = call else {
                return Err(invalid("a functionCall must be an object"));
            };
            let Some(Value::String(name)) = call.remove("name") else {
                return Err(invalid("a functionCall must have a name"));
            };
            let id = match call.remove("id") {
                Some(Value::String(id)) => Some(id),
                None | Some(Value::Null) => None,
                Some(_) => return Err(invalid("a functionCall's id must be text")),
            };
            let args = match call.remove("args") {
                None | Some(Value::Null) => Value::Object(Map::new()),
                Some(Value::Object(args)) => Value::Object(args),
                Some(_) => return Err(invalid("a functionCall's args must be an object")),
            };
            if let Some(field) = call.keys().next() {
                return Err(invalid(format!(
                    "functionCall.{field} is not supported by the gateway"
                )));
            }
            let gateway_id = calls.add(id, name.clone(), signature.as_deref());
            tool_calls.push(PublicToolCall {
                id: gateway_id,
                kind: FunctionType::Function,
                function: PublicFunctionCall {
                    name,
                    arguments: args.to_string(),
                },
            });
        } else if let Some(fragment) = part.remove("text") {
            let thought = matches!(part.remove("thought"), Some(Value::Bool(true)));
            only_field(&part, index, "text")?;
            let Value::String(fragment) = fragment else {
                return Err(invalid(format!("contents[{index}]: text must be text")));
            };
            // The model's own thoughts are not sent back as what it said.
            if !thought {
                text.push_str(&fragment);
            }
        } else {
            return Err(invalid(format!(
                "contents[{index}]: a model turn takes text and functionCall parts only"
            )));
        }
    }
    messages.push(PublicMessage {
        role: "assistant".to_owned(),
        content: (!text.is_empty() || tool_calls.is_empty()).then_some(PublicContent::Text(text)),
        tool_calls: (!tool_calls.is_empty()).then_some(tool_calls),
        tool_call_id: None,
        reasoning_content: None,
    });
    Ok(())
}

pub(crate) fn tools(value: Value) -> Result<Vec<PublicTool>, Invalid> {
    let Value::Array(entries) = value else {
        return Err(invalid("tools must be an array"));
    };
    let mut out = Vec::new();
    for entry in entries {
        let Value::Object(mut entry) = entry else {
            return Err(invalid("tools must be Tool objects"));
        };
        let declarations = entry.remove("functionDeclarations");
        if let Some(field) = entry.keys().next() {
            return Err(invalid(format!(
                "tools.{field} is not supported: the gateway offers function declarations only"
            )));
        }
        let Some(Value::Array(declarations)) = declarations else {
            return Err(invalid("a Tool must have functionDeclarations"));
        };
        for declaration in declarations {
            let Value::Object(mut declaration) = declaration else {
                return Err(invalid("a function declaration must be an object"));
            };
            let Some(Value::String(name)) = declaration.remove("name") else {
                return Err(invalid("a function declaration must have a name"));
            };
            let description = match declaration.remove("description") {
                Some(Value::String(text)) => Some(text),
                None | Some(Value::Null) => None,
                Some(_) => return Err(invalid("a function's description must be text")),
            };
            let parameters = match (
                declaration.remove("parameters"),
                declaration.remove("parametersJsonSchema"),
            ) {
                (Some(_), Some(_)) => {
                    return Err(invalid(format!(
                        "function {name} has both parameters and parametersJsonSchema"
                    )));
                }
                (Some(schema), None) => Some(json_schema(schema)?),
                (None, Some(schema)) => Some(schema),
                (None, None) => None,
            };
            if let Some(field) = declaration.keys().next() {
                return Err(invalid(format!(
                    "functionDeclarations.{field} is not supported by the gateway"
                )));
            }
            out.push(PublicTool {
                kind: FunctionType::Function,
                function: PublicFunction {
                    name,
                    description,
                    parameters,
                    strict: None,
                },
            });
        }
    }
    Ok(out)
}

/// A Gemini `Schema` (OpenAPI's subset, with upper-case type names) as the
/// JSON Schema the gateway's tools carry.
fn json_schema(schema: Value) -> Result<Value, Invalid> {
    let Value::Object(schema) = schema else {
        return Err(invalid("a Schema must be an object"));
    };
    let mut out = Map::new();
    let mut nullable = false;
    for (key, value) in schema {
        match key.as_str() {
            "type" => {
                let Value::String(kind) = value else {
                    return Err(invalid("a Schema's type must be text"));
                };
                let kind = kind.to_ascii_lowercase();
                if kind == "type_unspecified" {
                    continue;
                }
                out.insert(key, Value::String(kind));
            }
            "nullable" => nullable = value == Value::Bool(true),
            "properties" => {
                let Value::Object(properties) = value else {
                    return Err(invalid("a Schema's properties must be an object"));
                };
                let mut converted = Map::new();
                for (name, property) in properties {
                    converted.insert(name, json_schema(property)?);
                }
                out.insert(key, Value::Object(converted));
            }
            "items" => {
                out.insert(key, json_schema(value)?);
            }
            "anyOf" => {
                let Value::Array(options) = value else {
                    return Err(invalid("a Schema's anyOf must be an array"));
                };
                out.insert(
                    key,
                    Value::Array(
                        options
                            .into_iter()
                            .map(json_schema)
                            .collect::<Result<_, _>>()?,
                    ),
                );
            }
            // Google's ordering hint and example have no JSON Schema meaning.
            "propertyOrdering" | "example" => {}
            "format" | "title" | "description" | "enum" | "required" | "minItems" | "maxItems"
            | "minimum" | "maximum" | "minLength" | "maxLength" | "pattern" | "default"
            | "minProperties" | "maxProperties" => {
                out.insert(key, value);
            }
            other => {
                return Err(invalid(format!(
                    "Schema field {other} is not supported by the gateway"
                )));
            }
        }
    }
    if nullable {
        if let Some(Value::String(kind)) = out.remove("type") {
            out.insert("type".to_owned(), json!([kind, "null"]));
        } else if let Some(Value::Array(options)) = out.get_mut("anyOf") {
            // A choice with no type of its own: null is one more choice.
            options.push(json!({"type": "null"}));
        }
    }
    Ok(Value::Object(out))
}

fn tool_choice(value: Value) -> Result<Option<PublicToolChoice>, Invalid> {
    let Value::Object(mut config) = value else {
        return Err(invalid("toolConfig must be an object"));
    };
    let calling = config.remove("functionCallingConfig");
    if let Some(field) = config.keys().next() {
        return Err(invalid(format!(
            "toolConfig.{field} is not supported by the gateway"
        )));
    }
    let Some(Value::Object(mut calling)) = calling else {
        return Ok(None);
    };
    let mode = match calling.remove("mode") {
        Some(Value::String(mode)) => mode.to_ascii_uppercase(),
        None | Some(Value::Null) => "AUTO".to_owned(),
        Some(_) => return Err(invalid("functionCallingConfig.mode must be text")),
    };
    let allowed = match calling.remove("allowedFunctionNames") {
        Some(Value::Array(names)) => names
            .into_iter()
            .map(|name| match name {
                Value::String(name) => Ok(name),
                _ => Err(invalid("allowedFunctionNames must be text")),
            })
            .collect::<Result<Vec<_>, _>>()?,
        None | Some(Value::Null) => Vec::new(),
        Some(_) => return Err(invalid("allowedFunctionNames must be an array")),
    };
    if let Some(field) = calling.keys().next() {
        return Err(invalid(format!(
            "functionCallingConfig.{field} is not supported by the gateway"
        )));
    }
    let choice = |value: &str| Some(PublicToolChoice::Mode(value.to_owned()));
    match (mode.as_str(), allowed.as_slice()) {
        ("AUTO" | "MODE_UNSPECIFIED", []) => Ok(choice("auto")),
        ("NONE", []) => Ok(choice("none")),
        ("ANY", []) => Ok(choice("required")),
        ("ANY", [name]) => Ok(Some(PublicToolChoice::Function(PublicNamedToolChoice {
            kind: FunctionType::Function,
            function: PublicFunctionName { name: name.clone() },
        }))),
        ("ANY", _) => Err(invalid(
            "allowedFunctionNames may name one function: the gateway cannot limit calls to several",
        )),
        ("AUTO" | "NONE" | "MODE_UNSPECIFIED", _) => {
            Err(invalid("allowedFunctionNames is taken with mode ANY only"))
        }
        (other, _) => Err(invalid(format!(
            "functionCallingConfig.mode {other} is not supported: use AUTO, ANY or NONE"
        ))),
    }
}

/// What a `generationConfig` asks for, in the gateway's terms.
#[derive(Default)]
struct Generation {
    temperature: Option<f32>,
    max_tokens: Option<u32>,
    /// OpenAI's `response_format` for a JSON answer held to a schema
    /// (D-040).
    response_format: Option<Value>,
    /// The gateway's `reasoning_effort`, from `thinkingConfig.thinkingLevel`
    /// (D-041).
    reasoning_effort: Option<Value>,
    /// `topP`, `topK`, `stopSequences` and `seed` as the gateway's
    /// `top_p`, `top_k`, `stop` and `seed` (D-057), bounded as they are.
    top_p: Option<Value>,
    top_k: Option<Value>,
    stop: Option<Value>,
    seed: Option<Value>,
}

/// Reads `thinkingConfig` (D-041): `thinkingLevel` is the gateway's
/// reasoning effort, in lower case whatever case Google's clients send it
/// in. A thinking budget in tokens has no form on every provider, and
/// thoughts are not returned, so `thinkingBudget` and `includeThoughts:
/// true` are refused by name.
fn thinking_config(value: Value) -> Result<Option<Value>, Invalid> {
    let Value::Object(mut config) = value else {
        return Err(invalid("generationConfig.thinkingConfig must be an object"));
    };
    if config
        .remove("thinkingBudget")
        .is_some_and(|value| !value.is_null())
    {
        return Err(invalid(
            "generationConfig.thinkingConfig.thinkingBudget is not supported: use thinkingLevel",
        ));
    }
    match config.remove("includeThoughts") {
        None | Some(Value::Null) | Some(Value::Bool(false)) => {}
        Some(_) => {
            return Err(invalid(
                "generationConfig.thinkingConfig.includeThoughts is not supported: the gateway does not return thoughts",
            ));
        }
    }
    let level = match config.remove("thinkingLevel") {
        None | Some(Value::Null) => None,
        Some(Value::String(level)) => match level.to_ascii_lowercase().as_str() {
            "thinking_level_unspecified" => None,
            level @ ("minimal" | "low" | "medium" | "high" | "xhigh") => {
                Some(Value::String(level.to_owned()))
            }
            _ => {
                return Err(invalid(
                    "generationConfig.thinkingConfig.thinkingLevel must be MINIMAL, LOW, MEDIUM, HIGH or XHIGH",
                ));
            }
        },
        Some(_) => {
            return Err(invalid(
                "generationConfig.thinkingConfig.thinkingLevel must be a string",
            ));
        }
    };
    if let Some(field) = config.keys().next() {
        return Err(invalid(format!(
            "generationConfig.thinkingConfig.{field} is not supported by the gateway"
        )));
    }
    Ok(level)
}

fn generation_config(value: Value) -> Result<Generation, Invalid> {
    let Value::Object(mut config) = value else {
        return Err(invalid("generationConfig must be an object"));
    };
    for (name, value) in &config {
        if !GENERATION_FIELDS.contains(&name.as_str()) && !value.is_null() {
            return Err(invalid(unsupported_generation_field(name)));
        }
    }
    let temperature = match config.remove("temperature") {
        None | Some(Value::Null) => None,
        Some(Value::Number(value)) => value.as_f64().map(|value| value as f32),
        Some(_) => return Err(invalid("generationConfig.temperature must be a number")),
    };
    let max_tokens = match config.remove("maxOutputTokens") {
        None | Some(Value::Null) => None,
        Some(value) => Some(
            value
                .as_u64()
                .and_then(|value| u32::try_from(value).ok())
                .ok_or_else(|| {
                    invalid("generationConfig.maxOutputTokens must be a positive whole number")
                })?,
        ),
    };
    match config.remove("candidateCount") {
        None | Some(Value::Null) => {}
        Some(value) if value.as_u64() == Some(1) => {}
        Some(_) => {
            return Err(invalid(
                "generationConfig.candidateCount must be 1: the gateway returns one candidate",
            ));
        }
    }
    let json = match config.remove("responseMimeType") {
        None | Some(Value::Null) => false,
        Some(Value::String(kind)) if kind == "text/plain" => false,
        Some(Value::String(kind)) if kind == "application/json" => true,
        Some(_) => {
            return Err(invalid(
                "generationConfig.responseMimeType must be text/plain or application/json",
            ));
        }
    };
    // Google's Schema dialect, or JSON Schema as it is (the SDK may send
    // the latter as `_responseJsonSchema`).
    let google = config
        .remove("responseSchema")
        .filter(|value| !value.is_null());
    let plain = config
        .remove("responseJsonSchema")
        .filter(|value| !value.is_null())
        .or_else(|| {
            config
                .remove("_responseJsonSchema")
                .filter(|value| !value.is_null())
        });
    let schema = match (google, plain) {
        (Some(_), Some(_)) => {
            return Err(invalid(
                "generationConfig takes responseSchema or responseJsonSchema, not both",
            ));
        }
        (Some(schema), None) => Some(json_schema(schema)?),
        (None, plain) => plain,
    };
    let response_format = match (json, schema) {
        (false, None) => None,
        (false, Some(_)) => {
            return Err(invalid(
                "generationConfig.responseSchema needs responseMimeType application/json",
            ));
        }
        (true, None) => {
            return Err(invalid(
                "responseMimeType application/json needs responseSchema or responseJsonSchema: the gateway holds JSON answers to a schema",
            ));
        }
        (true, Some(schema)) => {
            if schema.get("type").and_then(Value::as_str) != Some("object") {
                return Err(invalid(
                    "the response schema's type must be OBJECT: wrap a list or a single value in an object",
                ));
            }
            Some(json!({
                "type": "json_schema",
                "json_schema": {"name": "response", "schema": schema},
            }))
        }
    };
    match config.remove("responseModalities") {
        None | Some(Value::Null) => {}
        Some(Value::Array(modalities))
            if modalities.iter().all(|modality| {
                modality
                    .as_str()
                    .is_some_and(|m| m.eq_ignore_ascii_case("text"))
            }) => {}
        Some(_) => {
            return Err(invalid(
                "generationConfig.responseModalities may ask for TEXT here: images come from generateContent, speech from the gateway's audio API",
            ));
        }
    }
    let reasoning_effort = match config.remove("thinkingConfig") {
        None | Some(Value::Null) => None,
        Some(value) => thinking_config(value)?,
    };
    // Sampling (D-057): passed on as the gateway's fields, whose bounds
    // apply; only the shape is Google's to check here.
    let stop = match config.remove("stopSequences") {
        None | Some(Value::Null) => None,
        Some(Value::Array(sequences)) => Some(Value::Array(sequences)),
        Some(_) => {
            return Err(invalid(
                "generationConfig.stopSequences must be an array of strings",
            ));
        }
    };
    Ok(Generation {
        temperature,
        max_tokens,
        response_format,
        reasoning_effort,
        top_p: config.remove("topP"),
        top_k: config.remove("topK"),
        stop,
        seed: config.remove("seed"),
    })
}

/// A call id as Gemini carries it: its own id and the thought signature
/// that goes on the part.
fn split_call_id(id: &str) -> (&str, Option<&str>) {
    match id.split_once(SIGNATURE_SEPARATOR) {
        Some((id, signature)) => (id, Some(signature)),
        None => (id, None),
    }
}

/// A `functionCall` part for a call the gateway returned.
fn call_part(id: Option<&str>, name: Option<&str>, arguments: &str) -> Value {
    // Arguments are a JSON object from every adapter; anything else is
    // passed on whole rather than lost.
    let args = match serde_json::from_str::<Value>(arguments) {
        Ok(Value::Object(args)) => Value::Object(args),
        _ if arguments.trim().is_empty() => Value::Object(Map::new()),
        _ => json!({"arguments": arguments}),
    };
    let mut call = json!({"name": name.unwrap_or_default(), "args": args});
    let mut part = Map::new();
    if let Some(id) = id {
        let (id, signature) = split_call_id(id);
        call["id"] = json!(id);
        if let Some(signature) = signature {
            part.insert("thoughtSignature".to_owned(), json!(signature));
        }
    }
    part.insert("functionCall".to_owned(), call);
    Value::Object(part)
}

/// The gateway's finish reason as Gemini names it.
pub fn finish_reason(reason: &FinishReason) -> &'static str {
    match reason.as_str() {
        "stop" | "tool_calls" | "STOP" => "STOP",
        "length" | "MAX_TOKENS" => "MAX_TOKENS",
        "content_filter" | "SAFETY" => "SAFETY",
        "RECITATION" => "RECITATION",
        "BLOCKLIST" => "BLOCKLIST",
        "PROHIBITED_CONTENT" => "PROHIBITED_CONTENT",
        "SPII" => "SPII",
        "MALFORMED_FUNCTION_CALL" => "MALFORMED_FUNCTION_CALL",
        _ => "OTHER",
    }
}

/// Usage as Gemini's `usageMetadata`: the gateway counts output without
/// reasoning, as Gemini's `candidatesTokenCount` does.
pub fn usage_metadata(usage: &Usage) -> Value {
    let count = |counter: Option<super::inference::TokenCounter>| {
        counter.and_then(|counter| counter.value())
    };
    let input = count(usage.input_tokens());
    let output = count(usage.output_tokens());
    let thoughts = count(usage.reasoning_tokens()).filter(|tokens| *tokens > 0);
    let cached = count(usage.cached_input_tokens()).filter(|tokens| *tokens > 0);
    let mut metadata = Map::new();
    if let Some(input) = input {
        metadata.insert("promptTokenCount".to_owned(), json!(input));
    }
    if let Some(output) = output {
        metadata.insert("candidatesTokenCount".to_owned(), json!(output));
    }
    if let Some(cached) = cached {
        metadata.insert("cachedContentTokenCount".to_owned(), json!(cached));
    }
    if let Some(thoughts) = thoughts {
        metadata.insert("thoughtsTokenCount".to_owned(), json!(thoughts));
    }
    if let (Some(input), Some(output)) = (input, output) {
        metadata.insert(
            "totalTokenCount".to_owned(),
            json!(input + output + thoughts.unwrap_or(0)),
        );
    }
    Value::Object(metadata)
}

fn candidate(choice: &ChatChoice) -> Value {
    let mut parts = Vec::new();
    let text = if choice.message.content.is_empty() {
        choice.refusal.clone().unwrap_or_default()
    } else {
        choice.message.content.clone()
    };
    if !text.is_empty() {
        parts.push(json!({"text": text}));
    }
    for call in &choice.tool_calls {
        parts.push(call_part(
            call.id.as_deref(),
            call.name.as_deref(),
            &call.arguments,
        ));
    }
    let mut candidate = json!({
        "index": choice.index,
        "content": {"role": "model", "parts": parts},
    });
    if let Some(reason) = &choice.finish_reason {
        candidate["finishReason"] = json!(finish_reason(reason));
    }
    candidate
}

/// A chat response as a `GenerateContentResponse`, under the alias the
/// client asked for.
pub fn generate_response(response: &ChatResponse, model: &str, response_id: &str) -> Value {
    let mut body = json!({
        "candidates": response.choices().iter().map(candidate).collect::<Vec<_>>(),
        "modelVersion": model,
        "responseId": response_id,
    });
    if let Some(usage) = response.usage() {
        body["usageMetadata"] = usage_metadata(&usage.usage());
    }
    body
}

/// Whether `body`, a `GenerateContentRequest`, asks for images: its
/// `generationConfig.responseModalities` names `IMAGE` (either case).
pub fn asks_for_images(body: &Value) -> bool {
    body.pointer("/generationConfig/responseModalities")
        .and_then(Value::as_array)
        .is_some_and(|modalities| {
            modalities
                .iter()
                .any(|m| m.as_str().is_some_and(|m| m.eq_ignore_ascii_case("image")))
        })
}

/// The fields of `generationConfig` an image request may hold.
const IMAGE_GENERATION_FIELDS: &[&str] = &["responseModalities", "imageConfig", "candidateCount"];

/// `body`, a `GenerateContentRequest` asking for images, as the image
/// generation request (D-037) it asks for on alias `model`: one user turn
/// of text is the prompt; `imageConfig.aspectRatio` is the size (a route
/// option of that ratio, `16:9` or `1536x1024` alike) and
/// `imageConfig.imageSize` the quality (`1K`, `2K`, `4K`), each the route's
/// default when absent; `candidateCount` the number of images. Everything a
/// prompt could not carry (a conversation, an image to edit, a system
/// instruction, tools, sampling) is refused by name.
pub fn image_body(model: &str, body: Value) -> Result<ImageGenerationBody, Invalid> {
    let Value::Object(mut body) = body else {
        return Err(invalid("the request body must be a JSON object"));
    };
    if let Some(named) = body.remove("model")
        && named.as_str().map(model_name) != Some(model)
    {
        return Err(invalid(
            "model in the body must match the model in the path",
        ));
    }
    let contents = match body.remove("contents") {
        Some(Value::Array(contents)) => contents,
        Some(Value::Object(content)) => vec![Value::Object(content)],
        _ => return Err(invalid("contents must be a non-empty array of Content")),
    };
    let [content] = contents.as_slice() else {
        return Err(invalid(
            "an image request takes one user turn: the gateway generates images from a prompt, not a conversation",
        ));
    };
    if let Some(name) = content.as_object().and_then(|content| {
        content
            .keys()
            .find(|name| !matches!(name.as_str(), "role" | "parts"))
    }) {
        return Err(invalid(format!(
            "contents[0].{name} is not supported on an image request"
        )));
    }
    if content
        .get("role")
        .is_some_and(|role| !role.is_null() && role.as_str() != Some("user"))
    {
        return Err(invalid("an image request's turn must be the user's"));
    }
    let Some(parts) = content.get("parts").and_then(Value::as_array) else {
        return Err(invalid("contents[0].parts must be an array of Part"));
    };
    let mut prompt = Vec::new();
    for part in parts {
        match part.get("text").and_then(Value::as_str) {
            Some(text) if part.as_object().is_some_and(|part| part.len() == 1) => prompt.push(text),
            _ => {
                return Err(invalid(
                    "an image request's parts must be text: the gateway does not edit images",
                ));
            }
        }
    }
    let config = match body.remove("generationConfig") {
        Some(Value::Object(config)) => config,
        _ => return Err(invalid("generationConfig must be an object")),
    };
    if let Some(name) = body.keys().next() {
        return Err(invalid(format!(
            "{name} is not supported on an image request"
        )));
    }
    if let Some(name) = config
        .keys()
        .find(|name| !IMAGE_GENERATION_FIELDS.contains(&name.as_str()))
    {
        return Err(invalid(format!(
            "generationConfig.{name} is not supported on an image request"
        )));
    }
    if let Some(Value::Array(modalities)) = config.get("responseModalities")
        && modalities.iter().any(|m| {
            !m.as_str()
                .is_some_and(|m| m.eq_ignore_ascii_case("image") || m.eq_ignore_ascii_case("text"))
        })
    {
        return Err(invalid(
            "generationConfig.responseModalities may ask for TEXT and IMAGE only",
        ));
    }
    let n = match config.get("candidateCount") {
        None | Some(Value::Null) => None,
        Some(count) => Some(count.as_u64().ok_or_else(|| {
            invalid("generationConfig.candidateCount must be a positive integer")
        })?),
    };
    let (mut size, mut quality) = (None, None);
    match config.get("imageConfig") {
        None | Some(Value::Null) => {}
        Some(Value::Object(image)) => {
            for (name, value) in image {
                let text = || {
                    value
                        .as_str()
                        .map(str::to_owned)
                        .ok_or_else(|| invalid(format!("imageConfig.{name} must be a string")))
                };
                match name.as_str() {
                    "aspectRatio" => size = Some(text()?),
                    "imageSize" => quality = Some(text()?),
                    _ => {
                        return Err(invalid(format!(
                            "generationConfig.imageConfig.{name} is not supported by the gateway"
                        )));
                    }
                }
            }
        }
        Some(_) => return Err(invalid("generationConfig.imageConfig must be an object")),
    }
    Ok(ImageGenerationBody {
        model: model.to_owned(),
        prompt: prompt.join("\n"),
        n,
        size,
        quality,
        output_format: None,
        user: None,
    })
}

/// Generated images as a `GenerateContentResponse`: one candidate per
/// image, its `inlineData` part the image, under the alias the client
/// asked for.
pub fn image_response(
    response: &super::inference::ImageGenerationResponse,
    model: &str,
    response_id: &str,
) -> Value {
    let candidates: Vec<Value> = response
        .images()
        .iter()
        .enumerate()
        .map(|(index, image)| {
            let mime = image
                .media_type()
                .map_or("image/png", super::media::ImageMediaType::as_str);
            json!({
                "index": index,
                "content": {"role": "model", "parts": [
                    {"inlineData": {"mimeType": mime, "data": image.b64_json()}}
                ]},
                "finishReason": "STOP",
            })
        })
        .collect();
    let mut body = json!({
        "candidates": candidates,
        "modelVersion": model,
        "responseId": response_id,
    });
    if let Some(usage) = response.usage() {
        body["usageMetadata"] = usage_metadata(&usage.usage());
    }
    body
}

/// Turns the gateway's stream events into the `GenerateContentResponse`
/// chunks Gemini streams: text as it comes, each function call whole once
/// its choice finishes, and usage last.
pub struct StreamTranslator {
    model: String,
    response_id: String,
    /// Calls being assembled, by choice and call index.
    calls: BTreeMap<(u32, u32), PendingCall>,
    usage: Option<Usage>,
}

#[derive(Default)]
struct PendingCall {
    id: Option<String>,
    name: Option<String>,
    arguments: String,
}

impl StreamTranslator {
    pub fn new(model: &str, response_id: &str) -> Self {
        Self {
            model: model.to_owned(),
            response_id: response_id.to_owned(),
            calls: BTreeMap::new(),
            usage: None,
        }
    }

    fn chunk(&self, candidate: Option<Value>, usage: Option<&Usage>) -> Value {
        let mut chunk = json!({"modelVersion": self.model, "responseId": self.response_id});
        if let Some(candidate) = candidate {
            chunk["candidates"] = json!([candidate]);
        }
        if let Some(usage) = usage {
            chunk["usageMetadata"] = usage_metadata(usage);
        }
        chunk
    }

    /// The chunks one event makes, often none.
    pub fn event(&mut self, event: ChatStreamEvent) -> Vec<Value> {
        match event {
            ChatStreamEvent::ChoiceDelta(delta) => {
                let text = [delta.content_delta, delta.refusal_delta]
                    .into_iter()
                    .flatten()
                    .collect::<String>();
                if text.is_empty() {
                    return Vec::new();
                }
                vec![self.chunk(
                    Some(json!({
                        "index": delta.choice_index,
                        "content": {"role": "model", "parts": [{"text": text}]},
                    })),
                    None,
                )]
            }
            ChatStreamEvent::ToolCallDelta(delta) => {
                let call = self
                    .calls
                    .entry((delta.choice_index, delta.tool_call_index))
                    .or_default();
                if delta.id.is_some() {
                    call.id = delta.id;
                }
                if delta.name.is_some() {
                    call.name = delta.name;
                }
                call.arguments.push_str(&delta.arguments_delta);
                Vec::new()
            }
            ChatStreamEvent::ChoiceFinished(finished) => {
                let index = finished.choice_index();
                let keys: Vec<_> = self
                    .calls
                    .range((index, 0)..=(index, u32::MAX))
                    .map(|(key, _)| *key)
                    .collect();
                let parts: Vec<Value> = keys
                    .into_iter()
                    .filter_map(|key| self.calls.remove(&key))
                    .map(|call| {
                        call_part(call.id.as_deref(), call.name.as_deref(), &call.arguments)
                    })
                    .collect();
                vec![self.chunk(
                    Some(json!({
                        "index": index,
                        "content": {"role": "model", "parts": parts},
                        "finishReason": finish_reason(finished.finish_reason()),
                    })),
                    None,
                )]
            }
            ChatStreamEvent::Usage(snapshot) => {
                self.usage = Some(snapshot.usage());
                Vec::new()
            }
            ChatStreamEvent::ResponseCompleted(completion) => {
                let usage = completion
                    .usage()
                    .map(|snapshot| snapshot.usage())
                    .or(self.usage);
                vec![self.chunk(None, usage.as_ref())]
            }
            ChatStreamEvent::ResponseStarted(_) | ChatStreamEvent::SafetyAnnotation(_) => {
                Vec::new()
            }
        }
    }
}

/// The text of an `embedContent` request's content.
fn embed_text(content: Option<Value>) -> Result<String, Invalid> {
    let Some(Value::Object(mut content)) = content else {
        return Err(invalid("content must be a Content with text parts"));
    };
    content.remove("role");
    let Some(Value::Array(parts)) = content.remove("parts") else {
        return Err(invalid("content must have parts"));
    };
    let mut text = String::new();
    for part in parts {
        match part {
            Value::Object(mut part) if part.len() == 1 => match part.remove("text") {
                Some(Value::String(fragment)) => {
                    if !text.is_empty() {
                        text.push('\n');
                    }
                    text.push_str(&fragment);
                }
                _ => return Err(invalid("the gateway embeds text parts only")),
            },
            _ => return Err(invalid("the gateway embeds text parts only")),
        }
    }
    Ok(text)
}

/// Refuses an embedding request's options the gateway cannot pass on.
fn embed_options(request: &Map<String, Value>) -> Result<(), Invalid> {
    match request.iter().find(|(_, value)| !value.is_null()) {
        Some((field, _)) => Err(invalid(format!(
            "{field} is not supported: the gateway embeds with the deployment's defaults"
        ))),
        None => Ok(()),
    }
}

/// An `embedContent` request as the gateway's embedding request.
pub fn embed_body(model: &str, body: Value) -> Result<EmbeddingBody, Invalid> {
    Ok(EmbeddingBody {
        model: model.to_owned(),
        input: vec![embed_request_text(model, body)?],
        user: None,
    })
}

fn embed_request_text(model: &str, body: Value) -> Result<String, Invalid> {
    let Value::Object(mut body) = body else {
        return Err(invalid("the request body must be a JSON object"));
    };
    if let Some(named) = body.remove("model")
        && named.as_str().map(model_name) != Some(model)
    {
        return Err(invalid(
            "model in the body must match the model in the path",
        ));
    }
    let text = embed_text(body.remove("content"))?;
    embed_options(&body)?;
    Ok(text)
}

/// A `batchEmbedContents` request as one embedding request.
pub fn batch_embed_body(model: &str, body: Value) -> Result<EmbeddingBody, Invalid> {
    let Value::Object(mut body) = body else {
        return Err(invalid("the request body must be a JSON object"));
    };
    let Some(Value::Array(requests)) = body.remove("requests") else {
        return Err(invalid("requests must be an array"));
    };
    if let Some(field) = body.keys().next() {
        return Err(invalid(format!("{field} is not supported by the gateway")));
    }
    if requests.is_empty() {
        return Err(invalid("requests must not be empty"));
    }
    Ok(EmbeddingBody {
        model: model.to_owned(),
        input: requests
            .into_iter()
            .map(|request| embed_request_text(model, request))
            .collect::<Result<_, _>>()?,
        user: None,
    })
}

/// Embeddings in the shape of the call that asked for them.
pub fn embed_response(response: &EmbeddingResponse, batch: bool) -> Value {
    let embeddings: Vec<Value> = response
        .data()
        .iter()
        .map(|item| json!({"values": item.vector()}))
        .collect();
    if batch {
        json!({"embeddings": embeddings})
    } else {
        json!({"embedding": embeddings.into_iter().next().unwrap_or(json!({"values": []}))})
    }
}

/// Google's `status` for an HTTP status.
pub fn google_status(status: u16) -> &'static str {
    match status {
        400 | 413 | 415 | 422 => "INVALID_ARGUMENT",
        401 => "UNAUTHENTICATED",
        402 | 429 => "RESOURCE_EXHAUSTED",
        403 => "PERMISSION_DENIED",
        404 => "NOT_FOUND",
        409 => "ABORTED",
        412 => "FAILED_PRECONDITION",
        499 => "CANCELLED",
        501 => "UNIMPLEMENTED",
        503 | 502 => "UNAVAILABLE",
        504 => "DEADLINE_EXCEEDED",
        _ if status >= 500 => "INTERNAL",
        _ => "UNKNOWN",
    }
}

/// Google's error body: `code`, `message` and `status`, with the gateway's
/// problem code and request id in an `ErrorInfo` detail.
pub fn google_error(status: u16, message: &str, code: Option<&str>, request_id: &str) -> Value {
    let mut metadata = json!({"request_id": request_id});
    if let Some(code) = code {
        metadata["problem_code"] = json!(code);
    }
    json!({"error": {
        "code": status,
        "message": message,
        "status": google_status(status),
        "details": [{
            "@type": "type.googleapis.com/google.rpc.ErrorInfo",
            "reason": code.unwrap_or("gateway_error"),
            "domain": "ai-gateway",
            "metadata": metadata,
        }],
    }})
}

#[cfg(test)]
mod tests;
