//! The public request bodies of the single-request inference endpoints and
//! their bounds. A batch input line's `body` is the same request, so batch
//! validation applies exactly these rules.

use serde::{Deserialize, Serialize};

use std::collections::HashSet;

use serde_json::Value;

use super::inference::{ChatChoice, EmbeddingResponse, FinishReason};

use super::inference::{
    ChatMessage, ChatRequest, ChatRole, ContentPart, EmbeddingRequest, JsonSchemaFormat,
    MAX_STOP_SEQUENCE_BYTES, MAX_STOP_SEQUENCES, ReasoningEffort, Sampling, ToolCall, ToolChoice,
    ToolDefinition,
};
use super::media::{AudioInput, ImageDetail, ImageInput, MAX_AUDIO_CLIPS, MAX_IMAGES};

pub const MAX_MESSAGES: usize = 128;
pub const MAX_EMBEDDINGS: usize = 128;
pub const MAX_MODEL_ALIAS_CHARS: usize = 128;
pub const MAX_TEXT_BYTES: usize = 128 * 1024;
/// A chat request's messages together: the largest inference body the
/// gateway can be configured to read (`GATEWAY_INFERENCE_MAX_BODY_BYTES`,
/// at most 64 MiB). The configured body limit and each deployment's
/// `max_input_bytes` are what bound a prompt in practice; a 128 KiB bound
/// here would refuse prompts past about 30,000 tokens whatever they allow.
pub const MAX_CHAT_TEXT_BYTES: usize = 64 * 1024 * 1024;
/// The most output tokens a chat request may ask for (D-049). A request's
/// `max_tokens` is only a ceiling: the deployment's own `max_output_tokens`
/// and what the budget can cover lower it, so this bound only keeps the
/// number sane. Coding agents ask for 32,000 and more.
pub const MAX_OUTPUT_TOKENS: u32 = 1_048_576;
/// Tools one request may define, and calls one message may carry (D-032).
pub const MAX_TOOLS: usize = 128;
pub const MAX_TOOL_CALLS: usize = 128;
/// A tool's name: what every provider accepts (`[A-Za-z_][A-Za-z0-9_-]*`).
pub const MAX_TOOL_NAME_CHARS: usize = 64;
/// A tool call's id. Ids are opaque: some providers' carry state the next
/// turn must send back (Gemini's thought signatures), so the bound is wide.
pub const MAX_TOOL_CALL_ID_BYTES: usize = 8 * 1024;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChatBody {
    pub model: String,
    pub messages: Vec<PublicMessage>,
    pub temperature: Option<f32>,
    pub max_tokens: Option<u32>,
    /// OpenAI's newer name for `max_tokens`, which OpenAI clients send in
    /// its place (Phase 20); a request may send one or the other.
    #[serde(default)]
    pub max_completion_tokens: Option<u32>,
    /// `true` streams the answer in OpenAI's `chat.completion.chunk` format
    /// (D-049). Read by the transport; a batch line may not set it.
    #[serde(default)]
    pub stream: Option<bool>,
    /// What an OpenAI-format stream adds (D-049): `include_usage` sends the
    /// usage as a last chunk.
    #[serde(default)]
    pub stream_options: Option<PublicStreamOptions>,
    /// OpenAI's end-user field: the app's user, where `Gateway-End-User`
    /// is not sent (D-028).
    #[serde(default)]
    pub user: Option<String>,
    /// Function tools the model may call (D-032).
    #[serde(default)]
    pub tools: Option<Vec<PublicTool>>,
    #[serde(default)]
    pub tool_choice: Option<PublicToolChoice>,
    #[serde(default)]
    pub parallel_tool_calls: Option<bool>,
    /// `text`, or a JSON Schema the answer must follow (D-040).
    #[serde(default)]
    pub response_format: Option<Value>,
    /// How hard the model thinks (D-041): `none`, `minimal`, `low`,
    /// `medium`, `high`, `xhigh` or `max`; absent, the provider's default.
    #[serde(default)]
    pub reasoning_effort: Option<Value>,
    /// Sampling options (D-057): see [`Sampling`]. Read by hand, so a
    /// value out of bounds or of the wrong type is refused naming the
    /// field (`sampling_invalid`).
    #[serde(default)]
    pub top_p: Option<Value>,
    /// Not OpenAI's: the extension self-hosted servers, Claude and Gemini
    /// take.
    #[serde(default)]
    pub top_k: Option<Value>,
    /// A string, or an array of at most four.
    #[serde(default)]
    pub stop: Option<Value>,
    #[serde(default)]
    pub seed: Option<Value>,
}

/// OpenAI's `stream_options` (D-049).
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PublicStreamOptions {
    /// Send a last chunk with the request's usage.
    #[serde(default)]
    pub include_usage: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PublicMessage {
    pub role: String,
    /// Required, except on an assistant message that makes tool calls:
    /// text, or an array of content parts (D-036).
    #[serde(default)]
    pub content: Option<PublicContent>,
    /// An assistant message's tool calls.
    #[serde(default)]
    pub tool_calls: Option<Vec<PublicToolCall>>,
    /// The call a `tool` message answers.
    #[serde(default)]
    pub tool_call_id: Option<String>,
    /// A model's reasoning on an earlier assistant turn, as the OpenAI-format
    /// stream sends it (D-049). OpenAI clients and coding agents send it back
    /// with the history; it is accepted and dropped, never sent to the
    /// provider, as OpenAI-compatible servers do.
    #[serde(default)]
    pub reasoning_content: Option<String>,
}

/// A message's content: text, or parts in OpenAI's shape. Parts are read by
/// hand so an unknown or malformed one is refused with a reason
/// (`chat_content_invalid`) rather than as an unreadable body.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub enum PublicContent {
    Text(String),
    Parts(Vec<Value>),
}

/// The only tool type: `function`.
#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FunctionType {
    Function,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PublicTool {
    #[serde(rename = "type")]
    pub kind: FunctionType,
    pub function: PublicFunction,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PublicFunction {
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    /// A JSON Schema object; no parameters when absent.
    #[serde(default)]
    pub parameters: Option<Value>,
    /// OpenAI's strict schema adherence. `false` or absent, its default,
    /// is accepted (OpenAI SDKs and opencode send it); `true` is refused,
    /// because no provider path enforces it.
    #[serde(default)]
    pub strict: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub enum PublicToolChoice {
    /// `auto`, `none` or `required`.
    Mode(String),
    Function(PublicNamedToolChoice),
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PublicNamedToolChoice {
    #[serde(rename = "type")]
    pub kind: FunctionType,
    pub function: PublicFunctionName,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PublicFunctionName {
    pub name: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PublicToolCall {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: FunctionType,
    pub function: PublicFunctionCall,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PublicFunctionCall {
    pub name: String,
    /// A JSON object, as text.
    pub arguments: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EmbeddingBody {
    pub model: String,
    pub input: Vec<String>,
    /// As on chat (D-028).
    #[serde(default)]
    pub user: Option<String>,
}

/// An image generation request body (D-037).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImageGenerationBody {
    pub model: String,
    pub prompt: String,
    /// How many images, 1 to [`MAX_GENERATED_IMAGES`]; one when absent.
    #[serde(default)]
    pub n: Option<u64>,
    /// In the provider's terms (`1024x1024`, `16:9`); the route's default
    /// when absent.
    #[serde(default)]
    pub size: Option<String>,
    #[serde(default)]
    pub quality: Option<String>,
    /// `png` (the default), `jpeg` or `webp`.
    #[serde(default)]
    pub output_format: Option<String>,
    /// As on chat (D-028).
    #[serde(default)]
    pub user: Option<String>,
}

/// The longest image prompt, in characters (D-037).
pub const MAX_IMAGE_PROMPT_CHARS: usize = 32_000;
/// The most images one request may ask for.
pub const MAX_GENERATED_IMAGES: u64 = 4;
/// The longest size or quality, in bytes.
pub const MAX_IMAGE_OPTION_BYTES: usize = 32;

/// The alias and request `body` asks for, or why it is invalid: the detail
/// of `image_request_invalid` (D-037).
pub fn image_generation_request(
    body: ImageGenerationBody,
) -> Result<(String, crate::domain::inference::ImageRequest), &'static str> {
    if body.model.trim().is_empty() || body.model.chars().count() > MAX_MODEL_ALIAS_CHARS {
        return Err("model must be a model alias of 1 to 128 characters");
    }
    if body.prompt.trim().is_empty() || body.prompt.chars().count() > MAX_IMAGE_PROMPT_CHARS {
        return Err("prompt must be 1 to 32000 characters");
    }
    let n = body.n.unwrap_or(1);
    if !(1..=MAX_GENERATED_IMAGES).contains(&n) {
        return Err("n must be 1 to 4");
    }
    let option = |value: &Option<String>| {
        value.as_ref().is_none_or(|value| {
            !value.is_empty()
                && value.len() <= MAX_IMAGE_OPTION_BYTES
                && !value.chars().any(char::is_control)
        })
    };
    if !option(&body.size) || !option(&body.quality) {
        return Err("size and quality must each be 1 to 32 bytes");
    }
    let output_format = match body.output_format.as_deref() {
        None => crate::domain::inference::ImageFormat::Png,
        Some(format) => crate::domain::inference::ImageFormat::parse(format)
            .ok_or("output_format must be png, jpeg or webp")?,
    };
    Ok((
        body.model,
        crate::domain::inference::ImageRequest {
            prompt: body.prompt,
            n: n as u32,
            size: body.size,
            quality: body.quality,
            output_format,
        },
    ))
}

/// An image generation response (D-037): the images as base64, never URLs.
#[derive(Debug, Serialize)]
pub struct ImageGenerationBodyResponse {
    pub created: i64,
    pub model: String,
    pub data: Vec<GeneratedImageItem>,
    pub usage: Option<UsageResponse>,
}

#[derive(Debug, Serialize)]
pub struct GeneratedImageItem {
    pub b64_json: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revised_prompt: Option<String>,
}

pub fn image_generation_response(
    response: crate::domain::inference::ImageGenerationResponse,
    public_model: &str,
) -> ImageGenerationBodyResponse {
    ImageGenerationBodyResponse {
        created: response.created(),
        model: public_model.to_owned(),
        data: response
            .images()
            .iter()
            .map(|image| GeneratedImageItem {
                b64_json: image.b64_json().to_owned(),
                revised_prompt: image.revised_prompt().map(str::to_owned),
            })
            .collect(),
        usage: response.usage().map(|value| usage_response(value.usage())),
    }
}

/// A transcription request's fields (D-038), as read from its multipart
/// form: each text field once, the file's bytes once.
#[derive(Debug, Default)]
pub struct TranscriptionFields {
    pub model: Option<String>,
    pub file: Option<Vec<u8>>,
    pub language: Option<String>,
    pub prompt: Option<String>,
    pub temperature: Option<String>,
    pub response_format: Option<String>,
    pub user: Option<String>,
}

/// How a transcription is returned (D-038).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum TranscriptFormat {
    /// `{"text", "usage"}`.
    #[default]
    Json,
    /// The transcript alone, as `text/plain`.
    Text,
    /// OpenAI's verbose shape: `task`, `language`, `duration`, `text`,
    /// `segments` (where the provider timed them) and `usage`.
    VerboseJson,
}

/// The longest transcription prompt, in characters (D-038).
pub const MAX_TRANSCRIPTION_PROMPT_CHARS: usize = 4_096;
/// The longest language code, in bytes (ISO-639-1 is two; a few take a
/// region).
pub const MAX_LANGUAGE_BYTES: usize = 16;
/// The longest speech input, in characters (D-038), OpenAI's limit.
pub const MAX_SPEECH_INPUT_CHARS: usize = 4_096;
/// The longest speech instructions, in characters.
pub const MAX_SPEECH_INSTRUCTIONS_CHARS: usize = 4_096;
/// The longest voice name, in bytes.
pub const MAX_VOICE_BYTES: usize = 64;

/// The alias, request and format `fields` ask for, or why they are
/// invalid: the detail of `audio_request_invalid` (D-038).
pub fn transcription_request(
    fields: TranscriptionFields,
) -> Result<
    (
        String,
        crate::domain::inference::TranscriptionRequest,
        TranscriptFormat,
    ),
    &'static str,
> {
    let model = fields.model.unwrap_or_default();
    if model.trim().is_empty() || model.chars().count() > MAX_MODEL_ALIAS_CHARS {
        return Err("model must be a model alias of 1 to 128 characters");
    }
    let Some(file) = fields.file else {
        return Err("file is required");
    };
    let audio = super::media::AudioInput::new(file, None).map_err(|error| error.detail())?;
    if let Some(language) = &fields.language
        && (language.is_empty()
            || language.len() > MAX_LANGUAGE_BYTES
            || !language
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-'))
    {
        return Err("language must be a language code such as en");
    }
    if fields
        .prompt
        .as_ref()
        .is_some_and(|prompt| prompt.chars().count() > MAX_TRANSCRIPTION_PROMPT_CHARS)
    {
        return Err("prompt must be at most 4096 characters");
    }
    let temperature = match fields.temperature.as_deref() {
        None => None,
        Some(value) => Some(
            value
                .trim()
                .parse::<f32>()
                .ok()
                .filter(|value| value.is_finite() && (0.0..=1.0).contains(value))
                .ok_or("temperature must be a number from 0 to 1")?,
        ),
    };
    let format = match fields.response_format.as_deref() {
        None | Some("json") => TranscriptFormat::Json,
        Some("text") => TranscriptFormat::Text,
        Some("verbose_json") => TranscriptFormat::VerboseJson,
        Some(_) => return Err("response_format must be json, text or verbose_json"),
    };
    Ok((
        model,
        crate::domain::inference::TranscriptionRequest {
            audio,
            language: fields.language,
            prompt: fields.prompt.filter(|prompt| !prompt.is_empty()),
            temperature,
        },
        format,
    ))
}

/// A transcription's JSON response (D-038).
#[derive(Debug, Serialize)]
pub struct TranscriptionBodyResponse {
    pub text: String,
    pub usage: Option<UsageResponse>,
}

pub fn transcription_response(
    response: &crate::domain::inference::TranscriptionResponse,
) -> TranscriptionBodyResponse {
    TranscriptionBodyResponse {
        text: response.text().to_owned(),
        usage: response.usage().map(|value| usage_response(value.usage())),
    }
}

/// A transcription's `verbose_json` response (D-038), in OpenAI's shape as
/// far as the provider allows: `language` as the provider heard it or as
/// asked, `duration` the clip's seconds where its container states them
/// (an MP4 or WebM clip's are only bounded, so left out), `segments` only
/// where the provider timed them (Amazon Transcribe).
#[derive(Debug, Serialize)]
pub struct VerboseTranscriptionResponse {
    pub task: &'static str,
    pub language: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration: Option<f64>,
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub segments: Option<Vec<VerboseSegment>>,
    pub usage: Option<UsageResponse>,
}

#[derive(Debug, Serialize)]
pub struct VerboseSegment {
    pub id: usize,
    pub start: f64,
    pub end: f64,
    pub text: String,
}

/// `response` as `verbose_json`, `language` the one asked for and
/// `duration_ms` the clip's, where measured exactly.
pub fn verbose_transcription_response(
    response: &crate::domain::inference::TranscriptionResponse,
    language: Option<&str>,
    duration_ms: Option<u64>,
) -> VerboseTranscriptionResponse {
    let segments = response.segments();
    VerboseTranscriptionResponse {
        task: "transcribe",
        language: response.language().or(language).map(str::to_owned),
        duration: duration_ms.map(|ms| ms as f64 / 1000.0),
        text: response.text().to_owned(),
        segments: (!segments.is_empty()).then(|| {
            segments
                .iter()
                .enumerate()
                .map(|(id, segment)| VerboseSegment {
                    id,
                    start: segment.start,
                    end: segment.end,
                    text: segment.text.clone(),
                })
                .collect()
        }),
        usage: response.usage().map(|value| usage_response(value.usage())),
    }
}

/// A speech request body (D-038).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpeechBody {
    pub model: String,
    pub input: String,
    pub voice: String,
    #[serde(default)]
    pub instructions: Option<String>,
    #[serde(default)]
    pub speed: Option<f32>,
    /// `mp3` (the default), `opus`, `aac`, `flac`, `wav` or `pcm`.
    #[serde(default)]
    pub response_format: Option<String>,
    /// As on chat (D-028).
    #[serde(default)]
    pub user: Option<String>,
}

/// The alias and request `body` asks for, or why it is invalid: the detail
/// of `audio_request_invalid` (D-038).
pub fn speech_request(
    body: SpeechBody,
) -> Result<(String, crate::domain::inference::SpeechRequest), &'static str> {
    if body.model.trim().is_empty() || body.model.chars().count() > MAX_MODEL_ALIAS_CHARS {
        return Err("model must be a model alias of 1 to 128 characters");
    }
    if body.input.trim().is_empty() || body.input.chars().count() > MAX_SPEECH_INPUT_CHARS {
        return Err("input must be 1 to 4096 characters");
    }
    if body.voice.trim().is_empty()
        || body.voice.len() > MAX_VOICE_BYTES
        || body.voice.chars().any(char::is_control)
    {
        return Err("voice must be a voice name of 1 to 64 bytes");
    }
    if body
        .instructions
        .as_ref()
        .is_some_and(|text| text.chars().count() > MAX_SPEECH_INSTRUCTIONS_CHARS)
    {
        return Err("instructions must be at most 4096 characters");
    }
    if body
        .speed
        .is_some_and(|speed| !speed.is_finite() || !(0.25..=4.0).contains(&speed))
    {
        return Err("speed must be from 0.25 to 4");
    }
    let response_format = match body.response_format.as_deref() {
        None => crate::domain::inference::SpeechFormat::Mp3,
        Some(format) => crate::domain::inference::SpeechFormat::parse(format)
            .ok_or("response_format must be mp3, opus, aac, flac, wav or pcm")?,
    };
    Ok((
        body.model,
        crate::domain::inference::SpeechRequest {
            input: body.input,
            voice: body.voice,
            instructions: body.instructions.filter(|text| !text.is_empty()),
            speed: body.speed,
            response_format,
            priced_by_character: false,
        },
    ))
}

/// Why a request body is outside the supported bounds.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RequestBoundError {
    ChatRequestOutOfBounds,
    ChatRoleInvalid,
    ChatInputBoundExceeded,
    TemperatureInvalid,
    MaxTokensInvalid,
    EmbeddingRequestOutOfBounds,
    EmbeddingInputBoundExceeded,
    /// Tools, tool choice, tool calls or tool results that break the rules
    /// of D-032; the detail says which.
    ChatToolsInvalid(&'static str),
    /// Content parts that break the rules of D-036; the detail says which.
    ChatContentInvalid(&'static str),
    /// A `response_format` that breaks the rules of D-040; the detail says
    /// which.
    ResponseFormatInvalid(&'static str),
    /// A `reasoning_effort` that is not one of D-041's levels.
    ReasoningEffortInvalid,
    /// A `top_p`, `top_k`, `stop` or `seed` out of bounds or of the wrong
    /// type (D-057); the detail names the field.
    SamplingInvalid(&'static str),
}

impl RequestBoundError {
    /// The problem code the single-request endpoints answer with.
    pub const fn code(self) -> &'static str {
        match self {
            Self::ChatRequestOutOfBounds => "chat_request_out_of_bounds",
            Self::ChatRoleInvalid => "chat_role_invalid",
            Self::ChatInputBoundExceeded => "chat_input_bound_exceeded",
            Self::TemperatureInvalid => "temperature_invalid",
            Self::MaxTokensInvalid => "max_tokens_invalid",
            Self::EmbeddingRequestOutOfBounds => "embedding_request_out_of_bounds",
            Self::EmbeddingInputBoundExceeded => "embedding_input_bound_exceeded",
            Self::ChatToolsInvalid(_) => "chat_tools_invalid",
            Self::ChatContentInvalid(_) => "chat_content_invalid",
            Self::ResponseFormatInvalid(_) => "response_format_invalid",
            Self::ReasoningEffortInvalid => "reasoning_effort_invalid",
            Self::SamplingInvalid(_) => "sampling_invalid",
        }
    }
}

pub fn chat_request(body: ChatBody) -> Result<(String, ChatRequest), RequestBoundError> {
    if body.model.trim().is_empty()
        || body.model.chars().count() > MAX_MODEL_ALIAS_CHARS
        || body.messages.is_empty()
        || body.messages.len() > MAX_MESSAGES
    {
        return Err(RequestBoundError::ChatRequestOutOfBounds);
    }
    let mut total = 0usize;
    let mut add = |bytes: usize| {
        total = total.saturating_add(bytes);
        if total > MAX_CHAT_TEXT_BYTES {
            Err(RequestBoundError::ChatInputBoundExceeded)
        } else {
            Ok(())
        }
    };
    let tools = tools(body.tools.unwrap_or_default())?;
    for tool in &tools {
        add(tool.bytes())?;
    }
    let response_format = body
        .response_format
        .map(response_format)
        .transpose()?
        .flatten();
    if let Some(format) = &response_format {
        add(format.bytes())?;
    }
    let reasoning_effort = match body.reasoning_effort {
        None | Some(Value::Null) => None,
        Some(Value::String(name)) => {
            Some(ReasoningEffort::parse(&name).ok_or(RequestBoundError::ReasoningEffortInvalid)?)
        }
        Some(_) => return Err(RequestBoundError::ReasoningEffortInvalid),
    };
    let stop = stop_sequences(body.stop)?;
    for sequence in &stop {
        add(sequence.len())?;
    }
    let sampling = sampling(body.top_p, body.top_k, stop, body.seed)?;
    let names: HashSet<&str> = tools.iter().map(|tool| tool.name.as_str()).collect();
    let tool_choice = match body.tool_choice {
        None => None,
        Some(PublicToolChoice::Mode(mode)) => Some(match mode.as_str() {
            "auto" => ToolChoice::Auto,
            "none" => ToolChoice::None,
            "required" => ToolChoice::Required,
            _ => {
                return Err(tools_invalid(
                    "tool_choice must be auto, none, required or a function",
                ));
            }
        }),
        Some(PublicToolChoice::Function(named)) => {
            if !names.contains(named.function.name.as_str()) {
                return Err(tools_invalid(
                    "tool_choice names a function that tools does not define",
                ));
            }
            Some(ToolChoice::Function(named.function.name))
        }
    };
    if tools.is_empty() && (tool_choice.is_some() || body.parallel_tool_calls.is_some()) {
        return Err(tools_invalid(
            "tool_choice and parallel_tool_calls need tools",
        ));
    }
    // Grown as read, not sized from the request (bounded by MAX_MESSAGES
    // above all the same).
    let mut messages = Vec::new();
    let mut media = MediaCount::default();
    // The calls of the latest assistant message not yet answered.
    let mut pending: Vec<String> = Vec::new();
    for message in body.messages {
        let role = match message.role.as_str() {
            "system" => ChatRole::System,
            "developer" => ChatRole::Developer,
            "user" => ChatRole::User,
            "assistant" => ChatRole::Assistant,
            "tool" => ChatRole::Tool,
            _ => return Err(RequestBoundError::ChatRoleInvalid),
        };
        let calls = message.tool_calls.unwrap_or_default();
        if !calls.is_empty() && role != ChatRole::Assistant {
            return Err(tools_invalid("only assistant messages carry tool_calls"));
        }
        if message.reasoning_content.is_some() && role != ChatRole::Assistant {
            return Err(RequestBoundError::ChatContentInvalid(
                "only an assistant message carries reasoning_content",
            ));
        }
        if message.tool_call_id.is_some() != (role == ChatRole::Tool) {
            return Err(tools_invalid(
                "a tool message, and only a tool message, has tool_call_id",
            ));
        }
        let (content, parts) = match message.content {
            Some(PublicContent::Text(content)) => (content, Vec::new()),
            Some(PublicContent::Parts(parts)) => content_parts(parts, role, &mut media)?,
            None if !calls.is_empty() => (String::new(), Vec::new()),
            None => return Err(RequestBoundError::ChatRequestOutOfBounds),
        };
        add(content.len())?;
        if role == ChatRole::Tool {
            let id = message.tool_call_id.clone().unwrap_or_default();
            let Some(at) = pending.iter().position(|pending| *pending == id) else {
                return Err(tools_invalid(
                    "a tool message must answer a call of the assistant message just before it",
                ));
            };
            pending.remove(at);
            add(id.len())?;
        } else if !pending.is_empty() {
            return Err(tools_invalid(
                "every tool call must be answered by a tool message before the next message",
            ));
        }
        if calls.len() > MAX_TOOL_CALLS {
            return Err(tools_invalid("a message carries at most 128 tool calls"));
        }
        let mut tool_calls = Vec::new();
        for call in calls {
            if !valid_call_id(&call.id) || pending.contains(&call.id) {
                return Err(tools_invalid(
                    "tool call ids must be distinct, visible text",
                ));
            }
            if !valid_tool_name(&call.function.name) {
                return Err(tools_invalid("a tool call names an invalid function"));
            }
            if !serde_json::from_str::<Value>(&call.function.arguments)
                .is_ok_and(|value| value.is_object())
            {
                return Err(tools_invalid("tool call arguments must be a JSON object"));
            }
            add(call.id.len() + call.function.name.len() + call.function.arguments.len())?;
            pending.push(call.id.clone());
            tool_calls.push(ToolCall {
                id: Some(call.id),
                name: Some(call.function.name),
                arguments: call.function.arguments,
            });
        }
        messages.push(ChatMessage {
            role,
            content,
            name: None,
            tool_call_id: message.tool_call_id,
            tool_calls,
            parts,
        });
    }
    if !pending.is_empty() {
        return Err(tools_invalid(
            "every tool call must be answered by a tool message",
        ));
    }
    let carries_tools = messages
        .iter()
        .any(|message| message.role == ChatRole::Tool || !message.tool_calls.is_empty());
    if carries_tools && tools.is_empty() {
        return Err(tools_invalid(
            "a conversation with tool calls must define tools",
        ));
    }
    if body
        .temperature
        .is_some_and(|value| !value.is_finite() || !(0.0..=2.0).contains(&value))
    {
        return Err(RequestBoundError::TemperatureInvalid);
    }
    if body.max_tokens.is_some() && body.max_completion_tokens.is_some() {
        return Err(RequestBoundError::MaxTokensInvalid);
    }
    let max_tokens = body.max_tokens.or(body.max_completion_tokens);
    if max_tokens.is_some_and(|value| !(1..=MAX_OUTPUT_TOKENS).contains(&value)) {
        return Err(RequestBoundError::MaxTokensInvalid);
    }
    Ok((
        body.model,
        ChatRequest {
            messages,
            temperature: body.temperature,
            max_tokens,
            tools,
            tool_choice,
            parallel_tool_calls: body.parallel_tool_calls,
            response_format,
            reasoning_effort,
            sampling,
        },
    ))
}

/// Reads OpenAI's `stop` (D-057): a string, an array of strings, or null.
/// An empty array asks for nothing.
fn stop_sequences(value: Option<Value>) -> Result<Vec<String>, RequestBoundError> {
    let invalid = RequestBoundError::SamplingInvalid;
    let sequences = match value {
        None | Some(Value::Null) => return Ok(Vec::new()),
        Some(Value::String(text)) => vec![text],
        Some(Value::Array(items)) => items
            .into_iter()
            .map(|item| match item {
                Value::String(text) => Ok(text),
                _ => Err(invalid("stop must be a string or an array of strings")),
            })
            .collect::<Result<_, _>>()?,
        Some(_) => return Err(invalid("stop must be a string or an array of strings")),
    };
    if sequences.len() > MAX_STOP_SEQUENCES {
        return Err(invalid("stop takes at most 4 sequences"));
    }
    if sequences
        .iter()
        .any(|text| text.is_empty() || text.len() > MAX_STOP_SEQUENCE_BYTES)
    {
        return Err(invalid(
            "each stop sequence must be from 1 to 256 bytes long",
        ));
    }
    Ok(sequences)
}

/// Checks the sampling options' bounds (D-057): `top_p` a number from 0
/// to 1, `top_k` a whole number from 1 to 2,147,483,647 (Gemini's `topK`
/// is 32 bits) and `seed` any 64-bit whole number, as OpenAI takes it.
/// Null is the same as absent.
fn sampling(
    top_p: Option<Value>,
    top_k: Option<Value>,
    stop: Vec<String>,
    seed: Option<Value>,
) -> Result<Sampling, RequestBoundError> {
    let invalid = RequestBoundError::SamplingInvalid;
    let top_p = match top_p {
        None | Some(Value::Null) => None,
        Some(Value::Number(value)) => Some(
            value
                .as_f64()
                .filter(|value| value.is_finite() && (0.0..=1.0).contains(value))
                .ok_or(invalid("top_p must be a number from 0 to 1"))? as f32,
        ),
        Some(_) => return Err(invalid("top_p must be a number from 0 to 1")),
    };
    let top_k = match top_k {
        None | Some(Value::Null) => None,
        Some(value) => Some(
            value
                .as_u64()
                .filter(|value| (1..=MAX_TOP_K).contains(value))
                .and_then(|value| u32::try_from(value).ok())
                .ok_or(invalid("top_k must be a whole number from 1 to 2147483647"))?,
        ),
    };
    let seed = match seed {
        None | Some(Value::Null) => None,
        Some(value) => Some(
            value
                .as_i64()
                .ok_or(invalid("seed must be a whole number (64-bit)"))?,
        ),
    };
    Ok(Sampling {
        top_p,
        top_k,
        stop,
        seed,
    })
}

/// The largest `top_k` (D-057): Gemini's `topK` is a 32-bit integer.
const MAX_TOP_K: u64 = i32::MAX as u64;

/// Why a `reasoning_effort` is refused (D-041).
pub const REASONING_EFFORT_INVALID: &str =
    "reasoning_effort must be none, minimal, low, medium, high, xhigh or max";

/// The most bytes a structured output's schema may take as compact JSON.
pub const MAX_RESPONSE_SCHEMA_BYTES: usize = 64 * 1024;

/// Reads OpenAI's `response_format` (D-040): `text` asks for nothing,
/// `json_schema` names a schema the answer must follow. `json_object` (JSON
/// of any shape) is refused, since not every provider can hold an answer to
/// it; a schema says the same and every provider takes one.
fn response_format(value: Value) -> Result<Option<JsonSchemaFormat>, RequestBoundError> {
    let invalid = RequestBoundError::ResponseFormatInvalid;
    let Value::Object(mut format) = value else {
        return Err(invalid("response_format must be an object"));
    };
    let kind = format.remove("type");
    match kind.as_ref().and_then(Value::as_str) {
        Some("text") if format.is_empty() => return Ok(None),
        Some("text") => return Err(invalid("a text response_format has only type")),
        Some("json_schema") => {}
        Some("json_object") => {
            return Err(invalid(
                "json_object is not supported: send a json_schema response_format",
            ));
        }
        _ => return Err(invalid("response_format type must be text or json_schema")),
    }
    let Some(Value::Object(mut spec)) = format.remove("json_schema") else {
        return Err(invalid(
            "a json_schema response_format needs a json_schema object",
        ));
    };
    if !format.is_empty() {
        return Err(invalid(
            "a json_schema response_format has only type and json_schema",
        ));
    }
    let name = match spec.remove("name") {
        Some(Value::String(name)) if valid_schema_name(&name) => name,
        _ => {
            return Err(invalid(
                "json_schema.name is 1 to 64 letters, digits, underscores or hyphens",
            ));
        }
    };
    let description = match spec.remove("description") {
        None | Some(Value::Null) => None,
        Some(Value::String(text)) => Some(text).filter(|text| !text.is_empty()),
        Some(_) => return Err(invalid("json_schema.description must be a string")),
    };
    let strict = match spec.remove("strict") {
        None | Some(Value::Null) => None,
        Some(Value::Bool(strict)) => Some(strict),
        Some(_) => return Err(invalid("json_schema.strict must be true or false")),
    };
    let Some(schema) = spec.remove("schema") else {
        return Err(invalid("json_schema.schema is required"));
    };
    if !spec.is_empty() {
        return Err(invalid(
            "json_schema has only name, description, schema and strict",
        ));
    }
    if schema.get("type").and_then(Value::as_str) != Some("object") {
        return Err(invalid(
            "json_schema.schema must be a JSON Schema object with \"type\": \"object\"",
        ));
    }
    if serde_json::to_string(&schema).map_or(usize::MAX, |text| text.len())
        > MAX_RESPONSE_SCHEMA_BYTES
    {
        return Err(invalid("json_schema.schema is at most 64 KiB as JSON"));
    }
    Ok(Some(JsonSchemaFormat {
        name,
        description,
        schema,
        strict,
    }))
}

/// A structured output's name: what OpenAI takes (`[A-Za-z0-9_-]{1,64}`).
fn valid_schema_name(name: &str) -> bool {
    (1..=MAX_TOOL_NAME_CHARS).contains(&name.len())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

fn tools_invalid(detail: &'static str) -> RequestBoundError {
    RequestBoundError::ChatToolsInvalid(detail)
}

fn content_invalid(detail: &'static str) -> RequestBoundError {
    RequestBoundError::ChatContentInvalid(detail)
}

/// The images and audio clips a request carries so far.
#[derive(Default)]
struct MediaCount {
    images: usize,
    audio: usize,
}

/// A message's content parts (D-036, D-038), as its text and its parts.
/// Text-only parts become plain text (joined by newlines), so they reach
/// every provider as text always has; parts are kept only where there is an
/// image or audio clip. `media` counts the request's so far.
fn content_parts(
    parts: Vec<Value>,
    role: ChatRole,
    media: &mut MediaCount,
) -> Result<(String, Vec<ContentPart>), RequestBoundError> {
    if parts.is_empty() {
        return Err(content_invalid("content must not be an empty array"));
    }
    let mut out = Vec::new();
    for part in parts {
        let Value::Object(mut part) = part else {
            return Err(content_invalid("a content part must be an object"));
        };
        let kind = part.remove("type");
        match kind.as_ref().and_then(Value::as_str) {
            Some("text") => {
                let Some(Value::String(text)) = part.remove("text") else {
                    return Err(content_invalid("a text part's text must be a string"));
                };
                if !part.is_empty() {
                    return Err(content_invalid("a text part has only type and text"));
                }
                out.push(ContentPart::Text(text));
            }
            Some("image_url") => {
                if role != ChatRole::User {
                    return Err(content_invalid("only user messages carry images"));
                }
                let Some(Value::Object(mut image)) = part.remove("image_url") else {
                    return Err(content_invalid(
                        "an image_url part's image_url must be an object",
                    ));
                };
                if !part.is_empty() {
                    return Err(content_invalid(
                        "an image_url part has only type and image_url",
                    ));
                }
                let Some(Value::String(url)) = image.remove("url") else {
                    return Err(content_invalid("an image_url's url must be a string"));
                };
                let detail = match image.remove("detail") {
                    None | Some(Value::Null) => None,
                    Some(Value::String(detail)) => Some(ImageDetail::parse(&detail).ok_or(
                        content_invalid("an image's detail must be auto, low or high"),
                    )?),
                    Some(_) => {
                        return Err(content_invalid(
                            "an image's detail must be auto, low or high",
                        ));
                    }
                };
                if !image.is_empty() {
                    return Err(content_invalid("an image_url has only url and detail"));
                }
                media.images += 1;
                if media.images > MAX_IMAGES {
                    return Err(content_invalid("a request carries at most 20 images"));
                }
                let image = ImageInput::from_data_url(&url, detail)
                    .map_err(|error| content_invalid(error.detail()))?;
                out.push(ContentPart::Image(image));
            }
            // An audio clip (D-038): base64 WAV or MP3, checked and
            // measured as an image is.
            Some("input_audio") => {
                if role != ChatRole::User {
                    return Err(content_invalid("only user messages carry audio"));
                }
                let Some(Value::Object(mut audio)) = part.remove("input_audio") else {
                    return Err(content_invalid(
                        "an input_audio part's input_audio must be an object",
                    ));
                };
                if !part.is_empty() {
                    return Err(content_invalid(
                        "an input_audio part has only type and input_audio",
                    ));
                }
                let Some(Value::String(data)) = audio.remove("data") else {
                    return Err(content_invalid("an input_audio's data must be a string"));
                };
                let Some(Value::String(format)) = audio.remove("format") else {
                    return Err(content_invalid(
                        "an input_audio's format must be wav or mp3",
                    ));
                };
                if !audio.is_empty() {
                    return Err(content_invalid("an input_audio has only data and format"));
                }
                media.audio += 1;
                if media.audio > MAX_AUDIO_CLIPS {
                    return Err(content_invalid("a request carries at most 4 audio clips"));
                }
                let audio = AudioInput::from_base64(&data, &format)
                    .map_err(|error| content_invalid(error.detail()))?;
                out.push(ContentPart::Audio(audio));
            }
            _ => {
                return Err(content_invalid(
                    "a content part's type must be text, image_url or input_audio",
                ));
            }
        }
    }
    let text = out
        .iter()
        .filter_map(|part| match part {
            ContentPart::Text(text) => Some(text.as_str()),
            ContentPart::Image(_) | ContentPart::Audio(_) => None,
        })
        .collect::<Vec<_>>()
        .join("\n");
    let has_media = out.iter().any(|part| !matches!(part, ContentPart::Text(_)));
    Ok((text, if has_media { out } else { Vec::new() }))
}

/// A tool name every provider accepts.
pub fn valid_tool_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
        && name.len() <= MAX_TOOL_NAME_CHARS
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

fn valid_call_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_TOOL_CALL_ID_BYTES
        && !id.chars().any(|c| c.is_control() || c.is_whitespace())
}

fn tools(tools: Vec<PublicTool>) -> Result<Vec<ToolDefinition>, RequestBoundError> {
    if tools.len() > MAX_TOOLS {
        return Err(tools_invalid("a request defines at most 128 tools"));
    }
    let mut names = HashSet::new();
    tools
        .into_iter()
        .map(|tool| {
            let PublicFunction {
                name,
                description,
                parameters,
                strict,
            } = tool.function;
            if strict == Some(true) {
                return Err(tools_invalid(
                    "strict: true is not supported; send false or leave it out",
                ));
            }
            if !valid_tool_name(&name) {
                return Err(tools_invalid(
                    "a tool name is 1 to 64 letters, digits, underscores or hyphens, not starting with a digit or hyphen",
                ));
            }
            if !names.insert(name.clone()) {
                return Err(tools_invalid("tool names must be distinct"));
            }
            let parameters = parameters
                .unwrap_or_else(|| serde_json::json!({"type": "object", "properties": {}}));
            if parameters.get("type").and_then(Value::as_str) != Some("object") {
                return Err(tools_invalid(
                    "a tool's parameters must be a JSON Schema object with \"type\": \"object\"",
                ));
            }
            Ok(ToolDefinition {
                name,
                description: description.filter(|text| !text.is_empty()),
                parameters,
            })
        })
        .collect()
}

pub fn embedding_request(
    body: EmbeddingBody,
) -> Result<(String, EmbeddingRequest), RequestBoundError> {
    if body.model.trim().is_empty()
        || body.model.chars().count() > MAX_MODEL_ALIAS_CHARS
        || body.input.is_empty()
        || body.input.iter().any(|value| value.is_empty())
        || body.input.len() > MAX_EMBEDDINGS
    {
        return Err(RequestBoundError::EmbeddingRequestOutOfBounds);
    }
    body.input.iter().try_fold(0usize, |total, value| {
        total
            .checked_add(value.len())
            .filter(|&next| next <= MAX_TEXT_BYTES)
            .ok_or(RequestBoundError::EmbeddingInputBoundExceeded)
    })?;
    Ok((body.model, EmbeddingRequest { input: body.input }))
}

// The public response bodies, as the single endpoints answer and a batch
// output line carries them.

#[derive(Debug, Serialize)]
pub struct ChatBodyResponse {
    pub id: String,
    /// `chat.completion`, as OpenAI's clients expect (D-049).
    pub object: &'static str,
    /// When the response was made, in Unix seconds (D-049).
    pub created: i64,
    pub model: String,
    pub choices: Vec<ChoiceResponse>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<UsageResponse>,
    /// Set when the response cache answered the request (D-045).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache: Option<crate::domain::semantic_cache::CacheHitView>,
}

#[derive(Debug, Serialize)]
pub struct ChoiceResponse {
    pub index: u32,
    pub message: MessageResponse,
    pub finish_reason: Option<FinishReason>,
    pub tool_calls: Vec<crate::domain::inference::ToolCall>,
    pub refusal: Option<String>,
    pub safety: Vec<crate::domain::inference::SafetyAnnotation>,
    pub annotations: Vec<crate::domain::inference::Annotation>,
}

#[derive(Debug, Serialize)]
pub struct MessageResponse {
    pub role: &'static str,
    pub content: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    /// The choice's tool calls in the request's shape (D-032), so the
    /// message can be sent back as it is. Absent when there are none.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<ToolCallResponse>,
}

/// A tool call as an assistant message carries it.
#[derive(Debug, Serialize)]
pub struct ToolCallResponse {
    pub id: Option<String>,
    #[serde(rename = "type")]
    pub kind: FunctionType,
    pub function: FunctionCallResponse,
}

#[derive(Debug, Serialize)]
pub struct FunctionCallResponse {
    pub name: Option<String>,
    pub arguments: String,
}

#[derive(Debug, Serialize)]
pub struct EmbeddingBodyResponse {
    pub object: &'static str,
    pub model: String,
    pub data: Vec<EmbeddingItem>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<UsageResponse>,
}

#[derive(Debug, Serialize)]
pub struct EmbeddingItem {
    pub object: &'static str,
    pub index: u32,
    pub embedding: Vec<f32>,
}

#[derive(Debug, Serialize)]
pub struct UsageResponse {
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub cached_input_tokens: Option<u64>,
    pub reasoning_tokens: Option<u64>,
    pub other_tokens: Option<u64>,
    /// Images generated (D-037); absent for every other operation.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub images: Option<u64>,
    /// Of `input_tokens`, those that were audio (D-038); absent where none
    /// were counted.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio_input_tokens: Option<u64>,
    /// Of `output_tokens`, those that were audio (D-038).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio_output_tokens: Option<u64>,
    /// Seconds of audio transcribed, rounded up (D-038).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio_seconds: Option<u64>,
    /// Characters spoken (D-038).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub characters: Option<u64>,
    /// The wire values are lowercase, like every other value in the API; the
    /// domain enums' own serde form is internal.
    pub quality: &'static str,
    pub completeness: &'static str,
}

pub fn quality_value(quality: crate::domain::inference::UsageQuality) -> &'static str {
    use crate::domain::inference::UsageQuality;
    match quality {
        UsageQuality::Exact => "exact",
        UsageQuality::Estimated => "estimated",
        UsageQuality::Unknown => "unknown",
    }
}

pub fn completeness_value(
    completeness: crate::domain::inference::UsageCompleteness,
) -> &'static str {
    use crate::domain::inference::UsageCompleteness;
    match completeness {
        UsageCompleteness::Complete => "complete",
        UsageCompleteness::Partial => "partial",
        UsageCompleteness::Unavailable => "unavailable",
    }
}

pub fn choice_response(choice: &ChatChoice) -> ChoiceResponse {
    ChoiceResponse {
        index: choice.index,
        message: MessageResponse {
            role: match choice.message.role {
                ChatRole::System => "system",
                ChatRole::Developer => "developer",
                ChatRole::User => "user",
                ChatRole::Assistant => "assistant",
                ChatRole::Tool => "tool",
            },
            content: choice.message.content.clone(),
            name: choice.message.name.clone(),
            tool_call_id: choice.message.tool_call_id.clone(),
            tool_calls: choice
                .tool_calls
                .iter()
                .map(|call| ToolCallResponse {
                    id: call.id.clone(),
                    kind: FunctionType::Function,
                    function: FunctionCallResponse {
                        name: call.name.clone(),
                        arguments: call.arguments.clone(),
                    },
                })
                .collect(),
        },
        finish_reason: choice.finish_reason.clone(),
        tool_calls: choice.tool_calls.clone(),
        refusal: choice.refusal.clone(),
        safety: choice.safety.clone(),
        annotations: choice.annotations.clone(),
    }
}

pub fn usage_response(usage: crate::domain::inference::Usage) -> UsageResponse {
    let value = |counter: Option<crate::domain::inference::TokenCounter>| {
        counter.and_then(|counter| counter.value())
    };
    UsageResponse {
        input_tokens: value(usage.input_tokens()),
        output_tokens: value(usage.output_tokens()),
        cached_input_tokens: value(usage.cached_input_tokens()),
        reasoning_tokens: value(usage.reasoning_tokens()),
        other_tokens: value(usage.other_tokens()),
        images: value(usage.image_count()),
        audio_input_tokens: value(usage.audio_input_tokens()),
        audio_output_tokens: value(usage.audio_output_tokens()),
        audio_seconds: value(usage.audio_seconds()),
        characters: value(usage.characters()),
        quality: quality_value(usage.quality()),
        completeness: completeness_value(usage.completeness()),
    }
}

pub fn embedding_response(
    response: EmbeddingResponse,
    public_model: &str,
) -> EmbeddingBodyResponse {
    EmbeddingBodyResponse {
        object: "list",
        model: public_model.to_owned(),
        data: response
            .data()
            .iter()
            .map(|item| EmbeddingItem {
                object: "embedding",
                index: item.index(),
                embedding: item.vector().to_vec(),
            })
            .collect(),
        usage: response.usage().map(|value| usage_response(value.usage())),
    }
}

#[cfg(test)]
mod tool_tests {
    use super::*;
    use serde_json::json;

    fn parse(body: Value) -> Result<ChatRequest, RequestBoundError> {
        chat_request(serde_json::from_value::<ChatBody>(body).expect("wire shape")).map(|(_, r)| r)
    }

    fn weather() -> Value {
        json!({"type": "function", "function": {
            "name": "get_weather", "description": "Current weather",
            "parameters": {"type": "object", "properties": {"city": {"type": "string"}}}}})
    }

    fn turn() -> Value {
        json!([
            {"role": "user", "content": "weather?"},
            {"role": "assistant", "content": null, "tool_calls": [
                {"id": "call_1", "type": "function",
                 "function": {"name": "get_weather", "arguments": "{\"city\":\"Paris\"}"}}]},
            {"role": "tool", "tool_call_id": "call_1", "content": "18C"}
        ])
    }

    fn invalid(body: Value) -> &'static str {
        match parse(body) {
            Err(RequestBoundError::ChatToolsInvalid(detail)) => detail,
            other => panic!("expected chat_tools_invalid, got {other:?}"),
        }
    }

    #[test]
    fn reasoning_sent_back_on_an_assistant_turn_is_accepted_and_dropped() {
        let mut messages = turn();
        messages[1]["reasoning_content"] = json!("The user wants Paris's weather.");
        let body = json!({"model": "m", "messages": messages.clone(), "tools": [weather()]});
        let request = parse(body).expect("an echoed reasoning_content is accepted");
        let without =
            parse(json!({"model": "m", "messages": turn(), "tools": [weather()]})).unwrap();
        // Dropped: the domain request is the one without it.
        assert_eq!(format!("{request:?}"), format!("{without:?}"));
        // A client that clears it sends null.
        messages[1]["reasoning_content"] = Value::Null;
        parse(json!({"model": "m", "messages": messages.clone(), "tools": [weather()]}))
            .expect("a null reasoning_content is accepted");
        // Only on an assistant message: elsewhere it is refused, not dropped.
        let mut on_user = turn();
        on_user[0]["reasoning_content"] = json!("x");
        match parse(json!({"model": "m", "messages": on_user, "tools": [weather()]})) {
            Err(RequestBoundError::ChatContentInvalid(detail)) => {
                assert!(detail.contains("reasoning_content"))
            }
            other => panic!("expected chat_content_invalid, got {other:?}"),
        }
        // Anything but text or null is refused, as the contract says.
        messages[1]["reasoning_content"] = json!({"a": 1});
        assert!(
            serde_json::from_value::<ChatBody>(
                json!({"model": "m", "messages": messages, "tools": [weather()]})
            )
            .is_err()
        );
    }

    #[test]
    fn tools_calls_and_results_parse_into_the_domain() {
        let request = parse(json!({
            "model": "m", "messages": turn(), "tools": [weather()],
            "tool_choice": {"type": "function", "function": {"name": "get_weather"}},
            "parallel_tool_calls": false
        }))
        .unwrap();
        assert_eq!(request.tools.len(), 1);
        assert_eq!(
            request.tools[0].description.as_deref(),
            Some("Current weather")
        );
        assert_eq!(
            request.tool_choice,
            Some(ToolChoice::Function("get_weather".into()))
        );
        assert_eq!(request.parallel_tool_calls, Some(false));
        assert_eq!(request.messages[1].content, "");
        assert_eq!(
            request.messages[1].tool_calls[0].id.as_deref(),
            Some("call_1")
        );
        assert_eq!(request.messages[2].role, ChatRole::Tool);
        assert!(request.uses_tools());
        // Parameters default to an empty object schema.
        let bare = parse(json!({"model": "m", "messages": [{"role": "user", "content": "x"}],
            "tools": [{"type": "function", "function": {"name": "now"}}], "tool_choice": "required"}))
        .unwrap();
        assert_eq!(
            bare.tools[0].parameters,
            json!({"type": "object", "properties": {}})
        );
        assert_eq!(bare.tool_choice, Some(ToolChoice::Required));
        let plain =
            parse(json!({"model": "m", "messages": [{"role": "user", "content": "x"}]})).unwrap();
        assert!(!plain.uses_tools());
    }

    #[test]
    fn strict_false_is_accepted_and_strict_true_refused() {
        let mut tool = weather();
        tool["function"]["strict"] = json!(false);
        let with_false = parse(json!({"model": "m", "messages": turn(), "tools": [tool.clone()]}))
            .expect("strict: false, as opencode sends it, is accepted");
        let without =
            parse(json!({"model": "m", "messages": turn(), "tools": [weather()]})).unwrap();
        assert_eq!(format!("{with_false:?}"), format!("{without:?}"));
        tool["function"]["strict"] = Value::Null;
        parse(json!({"model": "m", "messages": turn(), "tools": [tool.clone()]}))
            .expect("strict: null is accepted");
        tool["function"]["strict"] = json!(true);
        assert!(
            invalid(json!({"model": "m", "messages": turn(), "tools": [tool]})).contains("strict")
        );
    }

    #[test]
    fn sampling_options_are_carried_and_bounded() {
        let user = json!([{"role": "user", "content": "x"}]);
        let request = parse(
            json!({"model": "m", "messages": user, "top_p": 0.9, "top_k": 40,
            "stop": ["END", "\n\n"], "seed": -3}),
        )
        .unwrap();
        assert_eq!(
            request.sampling,
            Sampling {
                top_p: Some(0.9),
                top_k: Some(40),
                stop: vec!["END".into(), "\n\n".into()],
                seed: Some(-3),
            }
        );
        // A single string, an empty array and nulls.
        let one = parse(json!({"model": "m", "messages": user, "stop": "END"})).unwrap();
        assert_eq!(one.sampling.stop, vec!["END".to_owned()]);
        let none = parse(
            json!({"model": "m", "messages": user, "stop": [], "top_p": null,
            "top_k": null, "seed": null}),
        )
        .unwrap();
        assert!(none.sampling.is_empty());
        // The bounds themselves are taken.
        let edges = parse(
            json!({"model": "m", "messages": user, "top_p": 0, "top_k": 2_147_483_647_u32,
            "seed": i64::MIN}),
        )
        .unwrap();
        assert_eq!(edges.sampling.top_p, Some(0.0));
        assert_eq!(edges.sampling.top_k, Some(2_147_483_647));
        assert_eq!(edges.sampling.seed, Some(i64::MIN));
        let refused = |body: Value| match parse(body) {
            Err(RequestBoundError::SamplingInvalid(detail)) => detail,
            other => panic!("expected sampling_invalid, got {other:?}"),
        };
        for (field, value, says) in [
            ("top_p", json!(1.5), "top_p"),
            ("top_p", json!(-0.1), "top_p"),
            ("top_p", json!("0.5"), "top_p"),
            ("top_k", json!(0), "top_k"),
            ("top_k", json!(-1), "top_k"),
            ("top_k", json!(2.5), "top_k"),
            ("top_k", json!(2_147_483_648_u64), "top_k"),
            ("seed", json!(1.5), "seed"),
            ("seed", json!("7"), "seed"),
            ("seed", json!(u64::MAX), "seed"),
            ("stop", json!(["a", "b", "c", "d", "e"]), "at most 4"),
            ("stop", json!([""]), "1 to 256"),
            ("stop", json!("x".repeat(257)), "1 to 256"),
            ("stop", json!([1]), "array of strings"),
            ("stop", json!({"text": "x"}), "array of strings"),
        ] {
            let mut body = json!({"model": "m", "messages": user});
            body[field] = value;
            assert!(refused(body).contains(says), "{field}");
        }
        assert_eq!(
            RequestBoundError::SamplingInvalid("x").code(),
            "sampling_invalid"
        );
    }

    #[test]
    fn malformed_tool_requests_are_refused_with_a_reason() {
        let user = json!([{"role": "user", "content": "x"}]);
        let tool = |name: &str| json!({"type": "function", "function": {"name": name}});
        invalid(json!({"model": "m", "messages": user, "tools": [tool("a b")]}));
        invalid(json!({"model": "m", "messages": user, "tools": [tool("a"), tool("a")]}));
        invalid(
            json!({"model": "m", "messages": user, "tools": [{"type": "function",
            "function": {"name": "a", "parameters": {"type": "string"}}}]}),
        );
        invalid(json!({"model": "m", "messages": user, "tool_choice": "auto"}));
        invalid(json!({"model": "m", "messages": user, "parallel_tool_calls": true}));
        invalid(
            json!({"model": "m", "messages": user, "tools": [tool("a")], "tool_choice": "sometimes"}),
        );
        invalid(json!({"model": "m", "messages": user, "tools": [tool("a")],
            "tool_choice": {"type": "function", "function": {"name": "b"}}}));
        let tools = json!([weather()]);
        // Calls and results with no tools defined.
        invalid(json!({"model": "m", "messages": turn()}));
        // An unanswered call.
        let mut unanswered = turn();
        unanswered.as_array_mut().unwrap().pop();
        invalid(json!({"model": "m", "messages": unanswered, "tools": tools}));
        // A result for a call that was not made.
        let mut stray = turn();
        stray[2]["tool_call_id"] = json!("call_9");
        invalid(json!({"model": "m", "messages": stray, "tools": tools}));
        // Arguments that are not a JSON object.
        let mut arguments = turn();
        arguments[1]["tool_calls"][0]["function"]["arguments"] = json!("[1]");
        invalid(json!({"model": "m", "messages": arguments, "tools": tools}));
        // Calls on a user message; a tool_call_id on an assistant message.
        let mut on_user = turn();
        on_user[0]["tool_calls"] = on_user[1]["tool_calls"].clone();
        invalid(json!({"model": "m", "messages": on_user, "tools": tools}));
        // Duplicate call ids in one message.
        let mut duplicate = turn();
        let call = duplicate[1]["tool_calls"][0].clone();
        duplicate[1]["tool_calls"]
            .as_array_mut()
            .unwrap()
            .push(call);
        invalid(json!({"model": "m", "messages": duplicate, "tools": tools}));
        // A user message between a call and its result.
        let mut interrupted = turn();
        interrupted
            .as_array_mut()
            .unwrap()
            .insert(2, json!({"role": "user", "content": "hurry"}));
        invalid(json!({"model": "m", "messages": interrupted, "tools": tools}));
        // Content may be absent only on an assistant message with calls.
        assert_eq!(
            parse(json!({"model": "m", "messages": [{"role": "user"}]})).unwrap_err(),
            RequestBoundError::ChatRequestOutOfBounds
        );
        // Unknown fields stay refused.
        assert!(
            serde_json::from_value::<ChatBody>(json!({"model": "m",
            "messages": user, "tools": [{"type": "function",
            "function": {"name": "a", "examples": []}}]}))
            .is_err()
        );
    }

    #[test]
    fn tool_definitions_count_toward_the_text_bound() {
        let big = "x".repeat(MAX_CHAT_TEXT_BYTES);
        assert_eq!(
            parse(
                json!({"model": "m", "messages": [{"role": "user", "content": "x"}],
                "tools": [{"type": "function", "function": {"name": "a", "description": big}}]})
            )
            .unwrap_err(),
            RequestBoundError::ChatInputBoundExceeded
        );
    }

    fn with_format(format: Value) -> Result<ChatRequest, RequestBoundError> {
        parse(
            json!({"model": "m", "messages": [{"role": "user", "content": "x"}],
                     "response_format": format}),
        )
    }

    fn format_invalid(format: Value) -> &'static str {
        match with_format(format) {
            Err(RequestBoundError::ResponseFormatInvalid(detail)) => detail,
            other => panic!("expected response_format_invalid, got {other:?}"),
        }
    }

    #[test]
    fn a_json_schema_response_format_parses_into_the_domain() {
        let schema = json!({"type": "object", "properties": {"n": {"type": "integer"}},
                            "required": ["n"], "additionalProperties": false});
        let request = with_format(json!({"type": "json_schema", "json_schema": {
            "name": "count", "description": "A count", "schema": schema, "strict": true}}))
        .unwrap();
        let format = request.response_format.as_ref().unwrap();
        assert_eq!(format.name, "count");
        assert_eq!(format.description.as_deref(), Some("A count"));
        assert_eq!(format.schema, schema);
        assert_eq!(format.strict, Some(true));
        assert!(request.uses_structured_output());
        // The schema stays out of debug output, as tool parameters do.
        assert!(!format!("{format:?}").contains("integer"));
        // Text asks for nothing.
        let text = with_format(json!({"type": "text"})).unwrap();
        assert!(!text.uses_structured_output());
    }

    #[test]
    fn malformed_response_formats_are_refused_with_a_reason() {
        let schema = json!({"type": "object"});
        assert!(format_invalid(json!("json")).contains("object"));
        assert!(format_invalid(json!({"type": "json_object"})).contains("json_schema"));
        assert!(format_invalid(json!({"type": "xml"})).contains("text or json_schema"));
        assert!(format_invalid(json!({"type": "text", "json_schema": {}})).contains("only type"));
        assert!(format_invalid(json!({"type": "json_schema"})).contains("json_schema object"));
        let spec =
            |spec: Value| format_invalid(json!({"type": "json_schema", "json_schema": spec}));
        assert!(spec(json!({"schema": schema})).contains("name"));
        assert!(spec(json!({"name": "a b", "schema": schema})).contains("name"));
        assert!(spec(json!({"name": "x".repeat(65), "schema": schema})).contains("name"));
        assert!(spec(json!({"name": "a"})).contains("schema is required"));
        assert!(spec(json!({"name": "a", "schema": {"type": "array"}})).contains("\"object\""));
        assert!(spec(json!({"name": "a", "schema": schema, "strict": "yes"})).contains("strict"));
        assert!(spec(json!({"name": "a", "schema": schema, "extra": 1})).contains("only name"));
        let big = json!({"type": "object", "description": "x".repeat(MAX_RESPONSE_SCHEMA_BYTES)});
        assert!(spec(json!({"name": "a", "schema": big})).contains("64 KiB"));
    }

    #[test]
    fn a_response_schema_counts_toward_the_text_bound() {
        let text = "x".repeat(MAX_CHAT_TEXT_BYTES - 16);
        let body = |format: Value| {
            json!({"model": "m", "messages": [{"role": "user", "content": text}],
                   "response_format": format})
        };
        assert!(parse(body(json!({"type": "text"}))).is_ok());
        assert_eq!(
            parse(body(json!({"type": "json_schema", "json_schema": {
                "name": "a", "schema": {"type": "object", "description": "x".repeat(32)}}})))
            .unwrap_err(),
            RequestBoundError::ChatInputBoundExceeded
        );
    }

    #[test]
    fn reasoning_effort_parses_each_level_and_refuses_anything_else() {
        let with = |effort: Value| {
            parse(
                json!({"model": "m", "messages": [{"role": "user", "content": "x"}],
                         "reasoning_effort": effort}),
            )
        };
        for effort in ReasoningEffort::ALL {
            assert_eq!(
                with(json!(effort.as_str())).unwrap().reasoning_effort,
                Some(effort)
            );
        }
        // Null and absent ask for nothing: the provider's default.
        assert_eq!(with(Value::Null).unwrap().reasoning_effort, None);
        let plain =
            parse(json!({"model": "m", "messages": [{"role": "user", "content": "x"}]})).unwrap();
        assert_eq!(plain.reasoning_effort, None);
        for bad in [
            json!("HIGH"),
            json!("extreme"),
            json!(""),
            json!(3),
            json!({}),
        ] {
            assert_eq!(
                with(bad).unwrap_err(),
                RequestBoundError::ReasoningEffortInvalid
            );
        }
        assert_eq!(
            RequestBoundError::ReasoningEffortInvalid.code(),
            "reasoning_effort_invalid"
        );
    }
}

#[cfg(test)]
mod audio_tests {
    use super::*;
    use serde_json::json;

    fn clip() -> Vec<u8> {
        crate::provider::audio::wav_from_pcm(&[0; 48_000])
    }

    fn fields(file: Option<Vec<u8>>) -> TranscriptionFields {
        TranscriptionFields {
            model: Some("whisper".into()),
            file,
            ..TranscriptionFields::default()
        }
    }

    #[test]
    fn transcription_fields_are_checked_and_measured() {
        let (alias, request, format) = transcription_request(TranscriptionFields {
            language: Some("en".into()),
            prompt: Some(String::new()),
            temperature: Some("0.2".into()),
            response_format: Some("text".into()),
            ..fields(Some(clip()))
        })
        .unwrap();
        assert_eq!(alias, "whisper");
        assert_eq!(format, TranscriptFormat::Text);
        assert_eq!(request.audio.duration_ms(), 1000);
        assert_eq!(request.prompt, None);
        assert_eq!(request.temperature, Some(0.2));
        for (bad, detail) in [
            (fields(None), "file is required"),
            (
                TranscriptionFields {
                    model: None,
                    ..fields(Some(clip()))
                },
                "model must be a model alias of 1 to 128 characters",
            ),
            (
                TranscriptionFields {
                    language: Some("en us".into()),
                    ..fields(Some(clip()))
                },
                "language must be a language code such as en",
            ),
            (
                TranscriptionFields {
                    temperature: Some("NaN".into()),
                    ..fields(Some(clip()))
                },
                "temperature must be a number from 0 to 1",
            ),
            (
                TranscriptionFields {
                    prompt: Some("x".repeat(4097)),
                    ..fields(Some(clip()))
                },
                "prompt must be at most 4096 characters",
            ),
        ] {
            assert_eq!(transcription_request(bad).unwrap_err(), detail);
        }
        assert!(transcription_request(fields(Some(b"garbage".to_vec()))).is_err());
    }

    #[test]
    fn speech_bodies_are_bounded() {
        let body = |value: serde_json::Value| serde_json::from_value::<SpeechBody>(value).unwrap();
        let (_, request) = speech_request(body(json!({
            "model": "tts", "input": "héllo", "voice": "alloy", "instructions": ""
        })))
        .unwrap();
        assert_eq!(request.characters(), 5);
        assert_eq!(request.instructions, None);
        assert_eq!(
            request.response_format,
            crate::domain::inference::SpeechFormat::Mp3
        );
        for bad in [
            json!({"model": "tts", "input": " ", "voice": "alloy"}),
            json!({"model": "tts", "input": "hi", "voice": ""}),
            json!({"model": "tts", "input": "hi", "voice": "alloy", "speed": 0.2}),
            json!({"model": "tts", "input": "hi", "voice": "alloy", "response_format": "m4a"}),
            json!({"model": "", "input": "hi", "voice": "alloy"}),
        ] {
            assert!(speech_request(body(bad.clone())).is_err(), "{bad}");
        }
        assert!(
            serde_json::from_value::<SpeechBody>(
                json!({"model": "tts", "input": "hi", "voice": "a", "stream": true})
            )
            .is_err()
        );
    }

    #[test]
    fn chat_audio_parts_are_checked_and_kept_in_order() {
        let data = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, clip());
        let part = |format: &str| json!({"type": "input_audio", "input_audio": {"data": data, "format": format}});
        let body = |content: serde_json::Value, role: &str| {
            serde_json::from_value::<ChatBody>(json!({
                "model": "m", "messages": [{"role": role, "content": content}]
            }))
            .unwrap()
        };
        let (_, request) = chat_request(body(
            json!([{"type": "text", "text": "What is said?"}, part("wav")]),
            "user",
        ))
        .unwrap();
        assert!(request.uses_audio());
        assert_eq!(request.messages[0].content, "What is said?");
        assert_eq!(request.audio_token_bound(), 64);
        for (content, role) in [
            (json!([part("mp3")]), "user"),
            (json!([part("ogg")]), "user"),
            (json!([part("wav")]), "system"),
            (
                json!([{"type": "input_audio", "input_audio": {"data": "!!", "format": "wav"}}]),
                "user",
            ),
            (
                json!([{"type": "input_audio", "input_audio": {"data": data, "format": "wav", "x": 1}}]),
                "user",
            ),
            (
                json!([
                    part("wav"),
                    part("wav"),
                    part("wav"),
                    part("wav"),
                    part("wav")
                ]),
                "user",
            ),
        ] {
            assert!(
                matches!(
                    chat_request(body(content.clone(), role)),
                    Err(RequestBoundError::ChatContentInvalid(_))
                ),
                "{content}"
            );
        }
    }
}
