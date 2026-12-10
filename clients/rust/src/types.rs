//! Request and response types of the inference contract 1.0.0.
//!
//! Requests serialize to exactly the documented fields. Responses ignore
//! fields they do not know, so a later 1.x gateway that adds fields keeps
//! working; the structs are `#[non_exhaustive]` so this crate can add them
//! too without a breaking release.

use serde::{Deserialize, Serialize};

/// Who a chat message is from.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    System,
    Developer,
    User,
    Assistant,
    /// A tool's result, answering one of the assistant's tool calls.
    Tool,
}

/// One message of a chat request. An assistant message that called tools
/// carries its [`ToolCall`]s (an empty content is then sent as null); a
/// [`Role::Tool`] message answers one of them by `tool_call_id`. A user
/// message may carry [`ContentPart`]s, text and images (D-036), instead of
/// a string: see [`Message::user_parts`]. A user message may also carry
/// audio clips (D-038): see [`ContentPart::audio`].
#[derive(Clone, Debug, PartialEq)]
pub struct Message {
    pub role: Role,
    /// The message's text. Not sent when `content_parts` is non-empty.
    pub content: String,
    pub tool_calls: Vec<ToolCall>,
    pub tool_call_id: Option<String>,
    /// User messages only: the content as parts, sent as an array in place
    /// of `content` when non-empty.
    pub content_parts: Vec<ContentPart>,
}

impl<'de> Deserialize<'de> for Message {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Content {
            Text(String),
            Parts(Vec<ContentPart>),
        }
        #[derive(Deserialize)]
        struct Wire {
            role: Role,
            #[serde(default)]
            content: Option<Content>,
            #[serde(default)]
            tool_calls: Vec<ToolCall>,
            #[serde(default)]
            tool_call_id: Option<String>,
        }
        let wire = Wire::deserialize(deserializer)?;
        let (content, content_parts) = match wire.content {
            None => (String::new(), Vec::new()),
            Some(Content::Text(text)) => (text, Vec::new()),
            Some(Content::Parts(parts)) => (String::new(), parts),
        };
        Ok(Self {
            role: wire.role,
            content,
            tool_calls: wire.tool_calls,
            tool_call_id: wire.tool_call_id,
            content_parts,
        })
    }
}

fn null_as_empty<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    Ok(Option::<String>::deserialize(deserializer)?.unwrap_or_default())
}

impl Serialize for Message {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut map = serializer.serialize_map(None)?;
        map.serialize_entry("role", &self.role)?;
        if !self.content_parts.is_empty() {
            map.serialize_entry("content", &self.content_parts)?;
        } else if self.content.is_empty() && !self.tool_calls.is_empty() {
            map.serialize_entry("content", &())?;
        } else {
            map.serialize_entry("content", &self.content)?;
        }
        if !self.tool_calls.is_empty() {
            map.serialize_entry("tool_calls", &self.tool_calls)?;
        }
        if let Some(id) = &self.tool_call_id {
            map.serialize_entry("tool_call_id", id)?;
        }
        map.end()
    }
}

impl Message {
    pub fn new(role: Role, content: impl Into<String>) -> Self {
        Self {
            role,
            content: content.into(),
            tool_calls: Vec::new(),
            tool_call_id: None,
            content_parts: Vec::new(),
        }
    }
    pub fn system(content: impl Into<String>) -> Self {
        Self::new(Role::System, content)
    }
    pub fn developer(content: impl Into<String>) -> Self {
        Self::new(Role::Developer, content)
    }
    pub fn user(content: impl Into<String>) -> Self {
        Self::new(Role::User, content)
    }
    /// A user message made of parts, text and images (D-036):
    ///
    /// ```
    /// use qucelerate_ai_gateway::{ContentPart, Message};
    /// # let png: Vec<u8> = Vec::new();
    /// let message = Message::user_parts(vec![
    ///     ContentPart::text("What is in this picture?"),
    ///     ContentPart::image("image/png", &png),
    /// ]);
    /// ```
    ///
    /// A model alias whose deployments do not all take images refuses the
    /// request (`images_unsupported`).
    pub fn user_parts(parts: Vec<ContentPart>) -> Self {
        Self {
            content_parts: parts,
            ..Self::new(Role::User, String::new())
        }
    }
    pub fn assistant(content: impl Into<String>) -> Self {
        Self::new(Role::Assistant, content)
    }
    /// The assistant's turn that called `tool_calls`, to send back before
    /// their results.
    pub fn assistant_tool_calls(content: impl Into<String>, tool_calls: Vec<ToolCall>) -> Self {
        Self {
            tool_calls,
            ..Self::new(Role::Assistant, content)
        }
    }
    /// A tool's result, answering the call whose id is `tool_call_id`.
    pub fn tool(tool_call_id: impl Into<String>, content: impl Into<String>) -> Self {
        Self {
            tool_call_id: Some(tool_call_id.into()),
            ..Self::new(Role::Tool, content)
        }
    }
}

/// One part of a user message's content (D-036), OpenAI-shaped. Text parts
/// are joined with newlines; an image goes inline as a base64 `data:` URL
/// (PNG, JPEG, GIF or WebP, at most 3.75 MB decoded and 8,000 pixels a
/// side, at most 20 per request). The gateway never fetches URLs.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[non_exhaustive]
pub enum ContentPart {
    Text {
        text: String,
    },
    ImageUrl {
        image_url: ImageUrl,
    },
    /// An audio clip (D-038): base64 WAV or MP3, at most 25 MB decoded and
    /// 4 per request. A model alias whose deployments do not all take audio
    /// refuses the request (`audio_input_unsupported`).
    InputAudio {
        input_audio: InputAudio,
    },
}

/// An audio part's clip: base64 (no `data:` prefix) and its format.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[non_exhaustive]
pub struct InputAudio {
    pub data: String,
    /// Must match the clip's bytes.
    pub format: AudioFormat,
}

/// The format of an audio part's clip.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum AudioFormat {
    Wav,
    Mp3,
}

/// An image part's image: a base64 `data:` URL and an optional detail.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[non_exhaustive]
pub struct ImageUrl {
    /// `data:image/<png|jpeg|gif|webp>;base64,...`; the declared type must
    /// match the image's bytes.
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<ImageDetail>,
}

/// OpenAI-family providers' image detail; other providers ignore it.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ImageDetail {
    Auto,
    Low,
    High,
}

impl ContentPart {
    pub fn text(text: impl Into<String>) -> Self {
        Self::Text { text: text.into() }
    }
    /// An image given as a `data:` URL you built.
    pub fn image_url(url: impl Into<String>) -> Self {
        Self::ImageUrl {
            image_url: ImageUrl {
                url: url.into(),
                detail: None,
            },
        }
    }
    /// An image from its bytes and media type (`image/png`, `image/jpeg`,
    /// `image/gif` or `image/webp`), sent as a base64 `data:` URL.
    pub fn image(media_type: &str, bytes: &[u8]) -> Self {
        Self::image_url(image_data_url(media_type, bytes))
    }
    /// An audio clip from its bytes (D-038), sent base64-encoded:
    ///
    /// ```
    /// use qucelerate_ai_gateway::{AudioFormat, ContentPart, Message};
    /// # let wav: Vec<u8> = Vec::new();
    /// let message = Message::user_parts(vec![
    ///     ContentPart::text("What does the speaker ask?"),
    ///     ContentPart::audio(AudioFormat::Wav, &wav),
    /// ]);
    /// ```
    pub fn audio(format: AudioFormat, bytes: &[u8]) -> Self {
        Self::input_audio(encode_base64(bytes), format)
    }
    /// An audio clip given as base64 you encoded (no `data:` prefix).
    pub fn input_audio(data: impl Into<String>, format: AudioFormat) -> Self {
        Self::InputAudio {
            input_audio: InputAudio {
                data: data.into(),
                format,
            },
        }
    }
    /// Sets an image part's detail; any other part is returned unchanged.
    pub fn detail(mut self, detail: ImageDetail) -> Self {
        if let Self::ImageUrl { image_url } = &mut self {
            image_url.detail = Some(detail);
        }
        self
    }
}

/// `data:<media_type>;base64,<bytes>`, the form an image part's URL takes.
pub fn image_data_url(media_type: &str, bytes: &[u8]) -> String {
    format!("data:{media_type};base64,{}", encode_base64(bytes))
}

/// Standard, padded base64.
fn encode_base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut url = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for (i, shift) in [18u32, 12, 6, 0].into_iter().enumerate() {
            if i <= chunk.len() {
                url.push(char::from(ALPHABET[((n >> shift) & 63) as usize]));
            } else {
                url.push('=');
            }
        }
    }
    url
}

/// A call the model made to one of the request's tools, OpenAI-shaped.
/// Send it back unchanged; `function.arguments` is a JSON object,
/// serialized, as the model wrote it: validate it before acting on it.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct ToolCall {
    pub id: String,
    #[serde(rename = "type", default = "function_type")]
    pub kind: String,
    pub function: FunctionCall,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct FunctionCall {
    pub name: String,
    #[serde(default)]
    pub arguments: String,
}

fn function_type() -> String {
    "function".to_owned()
}

impl ToolCall {
    pub fn new(
        id: impl Into<String>,
        name: impl Into<String>,
        arguments: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            kind: function_type(),
            function: FunctionCall {
                name: name.into(),
                arguments: arguments.into(),
            },
        }
    }
}

/// A function the model may call. `parameters` is a JSON Schema whose
/// `type` is `object`; `None` sends none (the gateway takes an empty
/// object).
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Tool {
    #[serde(rename = "type", default = "function_type")]
    pub kind: String,
    pub function: FunctionDefinition,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct FunctionDefinition {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parameters: Option<serde_json::Value>,
}

impl Tool {
    pub fn function(name: impl Into<String>) -> Self {
        Self {
            kind: function_type(),
            function: FunctionDefinition {
                name: name.into(),
                description: None,
                parameters: None,
            },
        }
    }
    pub fn description(mut self, description: impl Into<String>) -> Self {
        self.function.description = Some(description.into());
        self
    }
    pub fn parameters(mut self, schema: serde_json::Value) -> Self {
        self.function.parameters = Some(schema);
        self
    }
}

/// Whether the model must call tools.
#[derive(Clone, Debug, PartialEq)]
pub enum ToolChoice {
    /// The model decides (the default).
    Auto,
    /// The model calls none.
    None,
    /// The model calls at least one.
    Required,
    /// The model calls this function.
    Function(String),
}

impl Serialize for ToolChoice {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Auto => serializer.serialize_str("auto"),
            Self::None => serializer.serialize_str("none"),
            Self::Required => serializer.serialize_str("required"),
            Self::Function(name) => {
                serde_json::json!({"type": "function", "function": {"name": name}})
                    .serialize(serializer)
            }
        }
    }
}

impl<'de> Deserialize<'de> for ToolChoice {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = serde_json::Value::deserialize(deserializer)?;
        match &value {
            serde_json::Value::String(mode) => match mode.as_str() {
                "auto" => Ok(Self::Auto),
                "none" => Ok(Self::None),
                "required" => Ok(Self::Required),
                _ => Err(serde::de::Error::custom("unknown tool_choice")),
            },
            _ => value["function"]["name"]
                .as_str()
                .map(|name| Self::Function(name.to_owned()))
                .ok_or_else(|| serde::de::Error::custom("tool_choice names no function")),
        }
    }
}

/// Structured output (D-040): `JsonSchema` makes the reply's text JSON
/// matching a schema; `Text` asks for no constraint. A bad format is refused
/// (`response_format_invalid`), and a model alias whose route does not take
/// structured output refuses the request (`structured_output_unsupported`).
/// The answer comes back as the message's ordinary text.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[non_exhaustive]
pub enum ResponseFormat {
    Text,
    JsonSchema { json_schema: JsonSchema },
}

/// A `json_schema` response format's schema. `name` is 1 to 64 of `A-Z`,
/// `a-z`, `0-9`, `_` and `-`; `schema` is a JSON Schema whose `type` is
/// `object`.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct JsonSchema {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub schema: serde_json::Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strict: Option<bool>,
}

impl ResponseFormat {
    pub fn json_schema(name: impl Into<String>, schema: serde_json::Value) -> Self {
        Self::JsonSchema {
            json_schema: JsonSchema {
                name: name.into(),
                description: None,
                schema,
                strict: None,
            },
        }
    }
    /// Describes a `JsonSchema` format; `Text` is unchanged.
    pub fn description(mut self, description: impl Into<String>) -> Self {
        if let Self::JsonSchema { json_schema } = &mut self {
            json_schema.description = Some(description.into());
        }
        self
    }
    /// Sets a `JsonSchema` format's `strict`; `Text` is unchanged.
    pub fn strict(mut self, strict: bool) -> Self {
        if let Self::JsonSchema { json_schema } = &mut self {
            json_schema.strict = Some(strict);
        }
        self
    }
}

/// `POST /api/inference/v1/chat/completions` and its `/stream` variant.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[non_exhaustive]
pub struct ChatRequest {
    /// A model alias offered to the caller, such as `chat-default`.
    pub model: String,
    pub messages: Vec<Message>,
    /// 0 to 2.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f64>,
    /// 1 to 1048576.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u32>,
    /// Functions the model may call. A model alias that cannot take tools
    /// refuses them (`tools_unsupported`), never drops them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<Tool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_choice: Option<ToolChoice>,
    /// `false` asks for at most one call per response.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parallel_tool_calls: Option<bool>,
    /// Structured output; `None` sends none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_format: Option<ResponseFormat>,
    /// How hard a reasoning model thinks; `None` sends none, the provider's
    /// default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<ReasoningEffort>,
}

/// How hard a reasoning model thinks before it answers (D-041), sent as
/// `reasoning_effort`. Providers and models take different levels: a model
/// alias whose route does not take the level refuses the request
/// (`reasoning_effort_unsupported`).
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum ReasoningEffort {
    None,
    Minimal,
    Low,
    Medium,
    High,
    Xhigh,
    Max,
}

impl ChatRequest {
    pub fn new(model: impl Into<String>, messages: Vec<Message>) -> Self {
        Self {
            model: model.into(),
            messages,
            temperature: None,
            max_tokens: None,
            tools: Vec::new(),
            tool_choice: None,
            parallel_tool_calls: None,
            response_format: None,
            reasoning_effort: None,
        }
    }
    pub fn temperature(mut self, temperature: f64) -> Self {
        self.temperature = Some(temperature);
        self
    }
    pub fn max_tokens(mut self, max_tokens: u32) -> Self {
        self.max_tokens = Some(max_tokens);
        self
    }
    pub fn tools(mut self, tools: Vec<Tool>) -> Self {
        self.tools = tools;
        self
    }
    pub fn tool_choice(mut self, tool_choice: ToolChoice) -> Self {
        self.tool_choice = Some(tool_choice);
        self
    }
    pub fn parallel_tool_calls(mut self, parallel: bool) -> Self {
        self.parallel_tool_calls = Some(parallel);
        self
    }
    pub fn response_format(mut self, response_format: ResponseFormat) -> Self {
        self.response_format = Some(response_format);
        self
    }
    pub fn reasoning_effort(mut self, reasoning_effort: ReasoningEffort) -> Self {
        self.reasoning_effort = Some(reasoning_effort);
        self
    }
}

/// `POST /api/inference/v1/embeddings`.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[non_exhaustive]
pub struct EmbeddingRequest {
    pub model: String,
    /// 1 to 128 non-empty strings.
    pub input: Vec<String>,
}

impl EmbeddingRequest {
    pub fn new<I, S>(model: impl Into<String>, input: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self {
            model: model.into(),
            input: input.into_iter().map(Into::into).collect(),
        }
    }
}

/// The encoding of generated images.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ImageOutputFormat {
    Png,
    Jpeg,
    Webp,
}

/// `POST /api/inference/v1/images/generations` (D-037). `size` and
/// `quality` are in the provider's own terms (`1024x1024`, `16:9`; `high`,
/// `standard`, `2K`) and must be ones the alias's route lists; unset, the
/// route's defaults apply.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[non_exhaustive]
pub struct ImageGenerationRequest {
    /// An image model alias offered to the caller, such as `image-default`.
    pub model: String,
    /// At most 32,000 characters.
    pub prompt: String,
    /// 1 to 4 images; 1 when unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub n: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quality: Option<String>,
    /// PNG when unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_format: Option<ImageOutputFormat>,
    /// The end user, used where no `Gateway-End-User` header is sent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
}

impl ImageGenerationRequest {
    pub fn new(model: impl Into<String>, prompt: impl Into<String>) -> Self {
        Self {
            model: model.into(),
            prompt: prompt.into(),
            n: None,
            size: None,
            quality: None,
            output_format: None,
            user: None,
        }
    }
    pub fn n(mut self, n: u32) -> Self {
        self.n = Some(n);
        self
    }
    pub fn size(mut self, size: impl Into<String>) -> Self {
        self.size = Some(size.into());
        self
    }
    pub fn quality(mut self, quality: impl Into<String>) -> Self {
        self.quality = Some(quality.into());
        self
    }
    pub fn output_format(mut self, output_format: ImageOutputFormat) -> Self {
        self.output_format = Some(output_format);
        self
    }
    pub fn user(mut self, user: impl Into<String>) -> Self {
        self.user = Some(user.into());
        self
    }
}

/// `POST /api/inference/v1/audio/transcriptions` (D-038): the clip and the
/// options, sent as a multipart form. The gateway recognises the clip
/// (FLAC, MP3, MP4/M4A, Ogg, WAV or WebM, at most 25 MB) by its bytes; the
/// file name is passed on as given and otherwise ignored.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct TranscriptionRequest {
    /// A transcription model alias offered to the caller.
    pub model: String,
    /// The clip's bytes, sent exactly as given.
    pub file: Vec<u8>,
    /// The form's file name; `audio` when empty.
    pub file_name: String,
    /// The language spoken, an ISO-639-1 code such as `en`.
    pub language: Option<String>,
    /// Text to guide the transcript's style or vocabulary, at most 4,096
    /// characters.
    pub prompt: Option<String>,
    /// 0 to 1.
    pub temperature: Option<f64>,
    /// The end user, used where no `Gateway-End-User` header is sent.
    pub user: Option<String>,
}

impl TranscriptionRequest {
    pub fn new(
        model: impl Into<String>,
        file: impl Into<Vec<u8>>,
        file_name: impl Into<String>,
    ) -> Self {
        Self {
            model: model.into(),
            file: file.into(),
            file_name: file_name.into(),
            language: None,
            prompt: None,
            temperature: None,
            user: None,
        }
    }
    pub fn language(mut self, language: impl Into<String>) -> Self {
        self.language = Some(language.into());
        self
    }
    pub fn prompt(mut self, prompt: impl Into<String>) -> Self {
        self.prompt = Some(prompt.into());
        self
    }
    pub fn temperature(mut self, temperature: f64) -> Self {
        self.temperature = Some(temperature);
        self
    }
    pub fn user(mut self, user: impl Into<String>) -> Self {
        self.user = Some(user.into());
        self
    }

    /// The form's text fields, in order; `response_format` is always
    /// `json`.
    fn fields(&self) -> Vec<(&'static str, String)> {
        let mut fields = vec![("model", self.model.clone())];
        if let Some(language) = &self.language {
            fields.push(("language", language.clone()));
        }
        if let Some(prompt) = &self.prompt {
            fields.push(("prompt", prompt.clone()));
        }
        if let Some(temperature) = self.temperature {
            // Display is the shortest form that reads back, never an exponent.
            fields.push(("temperature", temperature.to_string()));
        }
        if let Some(user) = &self.user {
            fields.push(("user", user.clone()));
        }
        fields.push(("response_format", "json".to_owned()));
        fields
    }

    /// The multipart body and its content type, with a boundary from
    /// `boundary` that occurs nowhere in the form's values.
    pub(crate) fn form(&self, mut boundary: impl FnMut() -> String) -> (String, Vec<u8>) {
        let fields = self.fields();
        let file_name = if self.file_name.is_empty() {
            "audio".to_owned()
        } else {
            self.file_name
                .replace('"', "%22")
                .replace('\r', "%0D")
                .replace('\n', "%0A")
        };
        let boundary = loop {
            let candidate = boundary();
            let needle = candidate.as_bytes();
            let occurs = |haystack: &[u8]| haystack.windows(needle.len()).any(|w| w == needle);
            if !occurs(&self.file)
                && !occurs(file_name.as_bytes())
                && !fields.iter().any(|(_, value)| occurs(value.as_bytes()))
            {
                break candidate;
            }
        };
        let mut body = Vec::with_capacity(self.file.len() + 512);
        for (name, value) in &fields {
            body.extend_from_slice(
                format!(
                    "--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
                )
                .as_bytes(),
            );
        }
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{file_name}\"\r\n\
                 Content-Type: application/octet-stream\r\n\r\n"
            )
            .as_bytes(),
        );
        body.extend_from_slice(&self.file);
        body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
        (format!("multipart/form-data; boundary={boundary}"), body)
    }
}

/// A fresh multipart boundary: `----gateway-` and 32 random hex digits.
pub(crate) fn random_boundary() -> String {
    format!("----gateway-{}", uuid::Uuid::new_v4().simple())
}

/// The encoding of generated speech.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SpeechFormat {
    Mp3,
    Opus,
    Aac,
    Flac,
    Wav,
    /// Raw 16-bit little-endian samples.
    Pcm,
}

/// `POST /api/inference/v1/audio/speech` (D-038): text to speak.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[non_exhaustive]
pub struct SpeechRequest {
    /// A speech model alias offered to the caller.
    pub model: String,
    /// The text to speak, 1 to 4,096 characters.
    pub input: String,
    /// One of the provider's voices (`alloy`, `nova` for OpenAI; `Kore`,
    /// `Puck` for Gemini).
    pub voice: String,
    /// How to speak (`gpt-4o-mini-tts` only; Gemini deployments refuse it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
    /// 0.25 to 4 (OpenAI only; Gemini deployments refuse it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speed: Option<f64>,
    /// MP3 when unset; Gemini deployments return `wav` or `pcm` only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_format: Option<SpeechFormat>,
    /// The end user, used where no `Gateway-End-User` header is sent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
}

impl SpeechRequest {
    pub fn new(
        model: impl Into<String>,
        input: impl Into<String>,
        voice: impl Into<String>,
    ) -> Self {
        Self {
            model: model.into(),
            input: input.into(),
            voice: voice.into(),
            instructions: None,
            speed: None,
            response_format: None,
            user: None,
        }
    }
    pub fn instructions(mut self, instructions: impl Into<String>) -> Self {
        self.instructions = Some(instructions.into());
        self
    }
    pub fn speed(mut self, speed: f64) -> Self {
        self.speed = Some(speed);
        self
    }
    pub fn response_format(mut self, response_format: SpeechFormat) -> Self {
        self.response_format = Some(response_format);
        self
    }
    pub fn user(mut self, user: impl Into<String>) -> Self {
        self.user = Some(user.into());
        self
    }
}

/// How the gateway counted the usage it reports.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum UsageQuality {
    Exact,
    Estimated,
    Unknown,
}

/// Whether every counter of a usage report is known.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum UsageCompleteness {
    Complete,
    Partial,
    Unavailable,
}

/// Token usage. A counter the provider did not report is `None`, never 0.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[non_exhaustive]
pub struct Usage {
    #[serde(default)]
    pub input_tokens: Option<u64>,
    /// Generated tokens other than reasoning.
    #[serde(default)]
    pub output_tokens: Option<u64>,
    #[serde(default)]
    pub cached_input_tokens: Option<u64>,
    /// Reasoning tokens counted apart from `output_tokens`; `None` when the
    /// provider does not report them, in which case any reasoning is inside
    /// `output_tokens`.
    #[serde(default)]
    pub reasoning_tokens: Option<u64>,
    #[serde(default)]
    pub other_tokens: Option<u64>,
    /// Image generation only: the images returned. `None` on every other
    /// operation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub images: Option<u64>,
    /// Of `input_tokens`, those that were audio (D-038). `None` where none
    /// were counted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_input_tokens: Option<u64>,
    /// Of `output_tokens`, those that were audio: speech from a model
    /// priced by tokens (D-038). `None` where none were counted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_output_tokens: Option<u64>,
    /// Transcription only: the seconds of audio heard, rounded up (D-038).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_seconds: Option<u64>,
    /// Speech only: the characters of `input` spoken, as the gateway counts
    /// them (Unicode scalar values) (D-038).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub characters: Option<u64>,
    pub quality: UsageQuality,
    pub completeness: UsageCompleteness,
}

/// The assistant message of a choice.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[non_exhaustive]
pub struct MessageResponse {
    pub role: String,
    /// Empty when the model returned only tool calls or a refusal.
    #[serde(default, deserialize_with = "null_as_empty")]
    pub content: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub tool_call_id: Option<String>,
    /// The calls the model made; empty when it made none.
    #[serde(default)]
    pub tool_calls: Vec<ToolCall>,
}

impl MessageResponse {
    /// This response as the assistant message that continues the
    /// conversation, its tool calls included.
    pub fn to_message(&self) -> Message {
        Message::assistant_tool_calls(self.content.clone(), self.tool_calls.clone())
    }
}

/// One choice of a chat response.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[non_exhaustive]
pub struct Choice {
    pub index: u32,
    pub message: MessageResponse,
    /// An open string (`stop`, `length`, `tool_calls`, ...): handle values
    /// you do not know.
    pub finish_reason: Option<String>,
    #[serde(default)]
    pub tool_calls: Vec<serde_json::Value>,
    #[serde(default)]
    pub refusal: Option<String>,
    #[serde(default)]
    pub safety: Vec<serde_json::Value>,
    #[serde(default)]
    pub annotations: Vec<serde_json::Value>,
}

/// A chat completion.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[non_exhaustive]
pub struct ChatResponse {
    pub id: String,
    pub model: String,
    pub choices: Vec<Choice>,
    #[serde(default)]
    pub usage: Option<Usage>,
    /// The `X-Request-Id` response header: quote it when reporting a problem.
    #[serde(default, skip_deserializing)]
    pub request_id: Option<String>,
}

impl ChatResponse {
    /// The first choice's message content, the usual answer.
    pub fn content(&self) -> Option<&str> {
        self.choices
            .first()
            .map(|choice| choice.message.content.as_str())
    }
}

/// One embedding vector.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[non_exhaustive]
pub struct Embedding {
    pub object: String,
    pub index: u32,
    pub embedding: Vec<f32>,
}

/// An embeddings response: one vector per input, in input order.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[non_exhaustive]
pub struct EmbeddingResponse {
    pub object: String,
    pub model: String,
    pub data: Vec<Embedding>,
    #[serde(default)]
    pub usage: Option<Usage>,
    /// The `X-Request-Id` response header.
    #[serde(default, skip_deserializing)]
    pub request_id: Option<String>,
}

/// One generated image, base64 in `b64_json`; [`GeneratedImage::bytes`]
/// decodes it.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[non_exhaustive]
pub struct GeneratedImage {
    pub b64_json: String,
    /// The prompt the model drew from, where it rewrote the request's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revised_prompt: Option<String>,
}

impl GeneratedImage {
    /// The image's bytes, decoded from `b64_json` (standard base64).
    pub fn bytes(&self) -> Result<Vec<u8>, crate::Error> {
        decode_base64(&self.b64_json)
            .ok_or_else(|| crate::Error::Decode("b64_json is not valid base64".into()))
    }
}

/// An image generation response: the images, in order.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[non_exhaustive]
pub struct ImageGenerationResponse {
    /// When the images were made, in Unix seconds.
    pub created: i64,
    pub model: String,
    pub data: Vec<GeneratedImage>,
    /// `usage.images` counts the images returned.
    #[serde(default)]
    pub usage: Option<Usage>,
    /// The `X-Request-Id` response header.
    #[serde(default, skip_deserializing)]
    pub request_id: Option<String>,
}

/// A transcription: the text heard.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[non_exhaustive]
pub struct TranscriptionResponse {
    pub text: String,
    /// `usage.audio_seconds` counts the audio heard, or the tokens where
    /// the model is priced by them.
    #[serde(default)]
    pub usage: Option<Usage>,
    /// The `X-Request-Id` response header.
    #[serde(default, skip_deserializing)]
    pub request_id: Option<String>,
}

/// Generated speech: the audio, exactly as the gateway sent it.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct SpeechResponse {
    pub audio: bytes::Bytes,
    /// The response's `Content-Type`, such as `audio/mpeg` or `audio/wav`.
    pub content_type: Option<String>,
    /// Read from the `X-Gateway-Usage-*` response headers; `None` when the
    /// gateway sent none. A header that is absent or does not parse leaves
    /// its counter `None` (quality `unknown`, completeness `unavailable`).
    pub usage: Option<Usage>,
    /// The `X-Request-Id` response header.
    pub request_id: Option<String>,
}

impl Usage {
    /// Speech usage from its `X-Gateway-Usage-*` headers, given as a
    /// lookup by lower-case header name.
    pub(crate) fn from_headers<'a>(header: impl Fn(&str) -> Option<&'a str>) -> Option<Self> {
        let count = |name: &str| header(name).and_then(|value| value.trim().parse::<u64>().ok());
        let input_tokens = count("x-gateway-usage-input-tokens");
        let output_tokens = count("x-gateway-usage-output-tokens");
        let audio_output_tokens = count("x-gateway-usage-audio-output-tokens");
        let characters = count("x-gateway-usage-characters");
        fn enumerated<T: serde::de::DeserializeOwned>(value: Option<&str>) -> Option<T> {
            serde_json::from_value(serde_json::Value::String(value?.trim().to_owned())).ok()
        }
        let quality: Option<UsageQuality> = enumerated(header("x-gateway-usage-quality"));
        let completeness: Option<UsageCompleteness> =
            enumerated(header("x-gateway-usage-completeness"));
        if input_tokens.is_none()
            && output_tokens.is_none()
            && audio_output_tokens.is_none()
            && characters.is_none()
            && quality.is_none()
            && completeness.is_none()
        {
            return None;
        }
        Some(Self {
            input_tokens,
            output_tokens,
            cached_input_tokens: None,
            reasoning_tokens: None,
            other_tokens: None,
            images: None,
            audio_input_tokens: None,
            audio_output_tokens,
            audio_seconds: None,
            characters,
            quality: quality.unwrap_or(UsageQuality::Unknown),
            completeness: completeness.unwrap_or(UsageCompleteness::Unavailable),
        })
    }
}

/// Standard base64, padded or not; `None` on any other character.
fn decode_base64(text: &str) -> Option<Vec<u8>> {
    let text = text.trim_end_matches('=');
    if text.len() % 4 == 1 {
        return None;
    }
    let mut out = Vec::with_capacity(text.len() / 4 * 3 + 2);
    let (mut acc, mut bits) = (0u32, 0u32);
    for byte in text.bytes() {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        acc = (acc << 6) | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    Some(out)
}

/// `response.started`: the first event of a stream.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[non_exhaustive]
pub struct ResponseStarted {
    pub model: String,
}

/// `choice.delta`: more content or refusal text for a choice.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[non_exhaustive]
pub struct ChoiceDelta {
    pub choice_index: u32,
    pub content_delta: Option<String>,
    pub refusal_delta: Option<String>,
    #[serde(default)]
    pub annotations: Vec<serde_json::Value>,
}

/// `tool_call.delta`: part of a tool call; `id` and `name` arrive once.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[non_exhaustive]
pub struct ToolCallDelta {
    pub choice_index: u32,
    pub tool_call_index: u32,
    pub id: Option<String>,
    pub name: Option<String>,
    pub arguments_delta: String,
}

/// `choice.finished`: a choice is complete.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[non_exhaustive]
pub struct ChoiceFinished {
    pub choice_index: u32,
    /// An open string; see [`Choice::finish_reason`].
    pub finish_reason: String,
}

/// `safety.annotation`: a provider safety signal for a choice.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[non_exhaustive]
pub struct SafetyAnnotation {
    pub choice_index: u32,
    pub category: String,
    pub blocked: bool,
}

/// `response.completed`: the stream finished successfully.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[non_exhaustive]
pub struct ResponseCompleted {
    pub model: String,
    #[serde(default)]
    pub usage: Option<Usage>,
}

/// An event of a chat stream. Events this version does not know are
/// skipped; a terminal `error` event ends the stream as
/// [`Error::Stream`](crate::Error::Stream).
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum StreamEvent {
    ResponseStarted(ResponseStarted),
    ChoiceDelta(ChoiceDelta),
    ToolCallDelta(ToolCallDelta),
    ChoiceFinished(ChoiceFinished),
    SafetyAnnotation(SafetyAnnotation),
    Usage(Usage),
    /// The last event of a successful stream.
    ResponseCompleted(ResponseCompleted),
}

impl StreamEvent {
    /// The SSE event name.
    pub fn name(&self) -> &'static str {
        match self {
            Self::ResponseStarted(_) => "response.started",
            Self::ChoiceDelta(_) => "choice.delta",
            Self::ToolCallDelta(_) => "tool_call.delta",
            Self::ChoiceFinished(_) => "choice.finished",
            Self::SafetyAnnotation(_) => "safety.annotation",
            Self::Usage(_) => "usage",
            Self::ResponseCompleted(_) => "response.completed",
        }
    }

    /// The event's data in wire form.
    pub fn data(&self) -> serde_json::Value {
        let value = match self {
            Self::ResponseStarted(data) => serde_json::to_value(data),
            Self::ChoiceDelta(data) => serde_json::to_value(data),
            Self::ToolCallDelta(data) => serde_json::to_value(data),
            Self::ChoiceFinished(data) => serde_json::to_value(data),
            Self::SafetyAnnotation(data) => serde_json::to_value(data),
            Self::Usage(data) => serde_json::to_value(data),
            Self::ResponseCompleted(data) => serde_json::to_value(data),
        };
        value.expect("stream events always serialize")
    }

    pub(crate) fn decode(name: &str, data: &str) -> Option<Result<Self, serde_json::Error>> {
        fn parse<T: serde::de::DeserializeOwned>(
            data: &str,
            wrap: fn(T) -> StreamEvent,
        ) -> Option<Result<StreamEvent, serde_json::Error>> {
            Some(serde_json::from_str(data).map(wrap))
        }
        match name {
            "response.started" => parse(data, Self::ResponseStarted),
            "choice.delta" => parse(data, Self::ChoiceDelta),
            "tool_call.delta" => parse(data, Self::ToolCallDelta),
            "choice.finished" => parse(data, Self::ChoiceFinished),
            "safety.annotation" => parse(data, Self::SafetyAnnotation),
            "usage" => parse(data, Self::Usage),
            "response.completed" => parse(data, Self::ResponseCompleted),
            _ => None,
        }
    }
}

/// An uploaded batch input file, or a batch's output or error file.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[non_exhaustive]
pub struct FileObject {
    pub id: String,
    pub bytes: u64,
    pub filename: String,
    pub purpose: String,
    pub created_at: i64,
}

/// The endpoint every line of a batch calls.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub enum BatchEndpoint {
    #[serde(rename = "/v1/chat/completions")]
    ChatCompletions,
    #[serde(rename = "/v1/embeddings")]
    Embeddings,
}

/// A request to create a batch from an uploaded file.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[non_exhaustive]
pub struct BatchRequest {
    pub input_file_id: String,
    pub endpoint: BatchEndpoint,
    /// Always `24h`.
    pub completion_window: &'static str,
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub metadata: std::collections::BTreeMap<String, String>,
}

impl BatchRequest {
    pub fn new(input_file_id: impl Into<String>, endpoint: BatchEndpoint) -> Self {
        Self {
            input_file_id: input_file_id.into(),
            endpoint,
            completion_window: "24h",
            metadata: Default::default(),
        }
    }

    pub fn metadata(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.metadata.insert(key.into(), value.into());
        self
    }
}

/// A batch's line counts.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[non_exhaustive]
pub struct BatchCounts {
    pub total: u64,
    pub completed: u64,
    pub failed: u64,
}

/// A batch: OpenAI's batch object. `status` is an open string (validating,
/// in_progress, finalizing, completed, failed, expired, cancelling,
/// cancelled).
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[non_exhaustive]
pub struct Batch {
    pub id: String,
    pub status: String,
    pub endpoint: String,
    pub input_file_id: String,
    #[serde(default)]
    pub output_file_id: Option<String>,
    #[serde(default)]
    pub error_file_id: Option<String>,
    pub created_at: i64,
    pub expires_at: i64,
    pub request_counts: BatchCounts,
    #[serde(default)]
    pub metadata: Option<std::collections::BTreeMap<String, String>>,
    /// The gateway's own account, on a single-batch read: each job's `mode`
    /// (native or emulated) and `price_source`, and `cost` per currency.
    #[serde(default)]
    pub gateway: Option<serde_json::Value>,
    #[serde(default, skip_deserializing)]
    pub request_id: Option<String>,
}

impl Batch {
    /// Whether the batch has ended: its output and error files are final.
    pub fn done(&self) -> bool {
        matches!(
            self.status.as_str(),
            "completed" | "failed" | "expired" | "cancelled"
        )
    }
}

/// A page of batches, newest first.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[non_exhaustive]
pub struct BatchList {
    pub data: Vec<Batch>,
    #[serde(default)]
    pub has_more: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn string_content_is_unchanged() {
        let message = Message::user("hi");
        assert_eq!(
            serde_json::to_value(&message).unwrap(),
            json!({"role": "user", "content": "hi"})
        );
    }

    #[test]
    fn parts_go_as_a_content_array() {
        let message = Message::user_parts(vec![
            ContentPart::text("What is this?"),
            ContentPart::image("image/png", b"\x89PNG").detail(ImageDetail::Low),
        ]);
        let wire = json!({"role": "user", "content": [
            {"type": "text", "text": "What is this?"},
            {"type": "image_url", "image_url": {"url": "data:image/png;base64,iVBORw==", "detail": "low"}},
        ]});
        assert_eq!(serde_json::to_value(&message).unwrap(), wire);
        let back: Message = serde_json::from_value(wire).unwrap();
        assert_eq!(back, message);
    }

    #[test]
    fn image_without_detail_omits_it() {
        let part = ContentPart::image_url("data:image/gif;base64,R0lG");
        assert_eq!(
            serde_json::to_value(&part).unwrap(),
            json!({"type": "image_url", "image_url": {"url": "data:image/gif;base64,R0lG"}})
        );
        assert_eq!(
            ContentPart::text("x").detail(ImageDetail::High),
            ContentPart::text("x")
        );
    }

    #[test]
    fn data_url_base64_pads() {
        assert_eq!(image_data_url("image/png", b""), "data:image/png;base64,");
        assert_eq!(
            image_data_url("image/png", b"f"),
            "data:image/png;base64,Zg=="
        );
        assert_eq!(
            image_data_url("image/png", b"fo"),
            "data:image/png;base64,Zm8="
        );
        assert_eq!(
            image_data_url("image/png", b"foo"),
            "data:image/png;base64,Zm9v"
        );
        assert_eq!(
            image_data_url("image/webp", &[0xff, 0xfe, 0xfd, 0x00]),
            "data:image/webp;base64,//79AA=="
        );
    }

    #[test]
    fn reasoning_effort_goes_on_the_wire() {
        let request = ChatRequest::new("chat-default", vec![Message::user("Think it through.")])
            .reasoning_effort(ReasoningEffort::Xhigh);
        let wire = json!({
            "model": "chat-default",
            "messages": [{"role": "user", "content": "Think it through."}],
            "reasoning_effort": "xhigh",
        });
        assert_eq!(serde_json::to_value(&request).unwrap(), wire);
        let back: ChatRequest = serde_json::from_value(wire).unwrap();
        assert_eq!(back, request);
        let names: Vec<_> = [
            ReasoningEffort::None,
            ReasoningEffort::Minimal,
            ReasoningEffort::Low,
            ReasoningEffort::Medium,
            ReasoningEffort::High,
            ReasoningEffort::Xhigh,
            ReasoningEffort::Max,
        ]
        .iter()
        .map(|effort| serde_json::to_value(effort).unwrap())
        .collect();
        assert_eq!(
            names,
            ["none", "minimal", "low", "medium", "high", "xhigh", "max"].map(|name| json!(name))
        );
        let plain = ChatRequest::new("chat-default", vec![Message::user("hi")]);
        assert!(
            serde_json::to_value(&plain)
                .unwrap()
                .get("reasoning_effort")
                .is_none()
        );
    }

    #[test]
    fn response_format_goes_on_the_wire() {
        let schema = json!({"type": "object", "properties": {"colour": {"type": "string"}}});
        let request = ChatRequest::new("chat-default", vec![Message::user("Name a colour.")])
            .response_format(
                ResponseFormat::json_schema("colour", schema.clone())
                    .description("One colour")
                    .strict(true),
            );
        let wire = json!({
            "model": "chat-default",
            "messages": [{"role": "user", "content": "Name a colour."}],
            "response_format": {"type": "json_schema", "json_schema": {
                "name": "colour", "description": "One colour", "schema": schema, "strict": true}},
        });
        assert_eq!(serde_json::to_value(&request).unwrap(), wire);
        let back: ChatRequest = serde_json::from_value(wire).unwrap();
        assert_eq!(back, request);
        assert_eq!(
            serde_json::to_value(ResponseFormat::json_schema(
                "colour",
                json!({"type": "object"})
            ))
            .unwrap(),
            json!({"type": "json_schema", "json_schema": {"name": "colour", "schema": {"type": "object"}}})
        );
        assert_eq!(
            serde_json::to_value(ResponseFormat::Text.strict(true)).unwrap(),
            json!({"type": "text"})
        );
        let plain = ChatRequest::new("chat-default", vec![Message::user("hi")]);
        assert_eq!(
            serde_json::to_value(&plain).unwrap(),
            json!({"model": "chat-default", "messages": [{"role": "user", "content": "hi"}]})
        );
    }

    #[test]
    fn image_request_sends_only_set_options() {
        let request = ImageGenerationRequest::new("image-default", "A lighthouse");
        assert_eq!(
            serde_json::to_value(&request).unwrap(),
            json!({"model": "image-default", "prompt": "A lighthouse"})
        );
        let request = request
            .n(2)
            .size("1024x1024")
            .quality("high")
            .output_format(ImageOutputFormat::Webp)
            .user("user-42");
        assert_eq!(
            serde_json::to_value(&request).unwrap(),
            json!({"model": "image-default", "prompt": "A lighthouse", "n": 2,
                   "size": "1024x1024", "quality": "high", "output_format": "webp",
                   "user": "user-42"})
        );
    }

    #[test]
    fn generated_image_decodes_its_bytes() {
        for bytes in [
            &b""[..],
            b"f",
            b"fo",
            b"foo",
            b"foob",
            &[0xff, 0xfe, 0xfd, 0x00],
        ] {
            let url = image_data_url("image/png", bytes);
            let b64 = url.trim_start_matches("data:image/png;base64,");
            let image: GeneratedImage = serde_json::from_value(json!({"b64_json": b64})).unwrap();
            assert_eq!(image.bytes().unwrap(), bytes);
            assert_eq!(image.revised_prompt, None);
        }
        let unpadded: GeneratedImage = serde_json::from_value(json!({"b64_json": "Zm8"})).unwrap();
        assert_eq!(unpadded.bytes().unwrap(), b"fo");
        for bad in ["Zm9v!", "Z", "Zm9-"] {
            let image: GeneratedImage = serde_json::from_value(json!({"b64_json": bad})).unwrap();
            assert!(
                matches!(image.bytes(), Err(crate::Error::Decode(_))),
                "{bad}"
            );
        }
    }

    #[test]
    fn image_response_reads_usage_images() {
        let response: ImageGenerationResponse = serde_json::from_value(json!({
            "created": 1764547200, "model": "image-default",
            "data": [{"b64_json": "iVBORw0KGgo=", "revised_prompt": "A lighthouse at dusk"}],
            "usage": {"input_tokens": null, "output_tokens": null, "images": 1,
                      "quality": "exact", "completeness": "complete", "future": true},
            "future": 1
        }))
        .unwrap();
        assert_eq!(
            response.data[0].revised_prompt.as_deref(),
            Some("A lighthouse at dusk")
        );
        assert_eq!(response.data[0].bytes().unwrap(), b"\x89PNG\r\n\x1a\n");
        assert_eq!(response.usage.unwrap().images, Some(1));
    }

    #[test]
    fn usage_without_images_omits_it() {
        let usage: Usage = serde_json::from_value(json!({
            "input_tokens": 3, "quality": "exact", "completeness": "complete"
        }))
        .unwrap();
        assert_eq!(usage.images, None);
        assert!(
            serde_json::to_value(&usage)
                .unwrap()
                .get("images")
                .is_none()
        );
    }

    #[test]
    fn null_and_absent_content_read_as_empty() {
        let message: Message =
            serde_json::from_value(json!({"role": "assistant", "content": null})).unwrap();
        assert_eq!(message.content, "");
        assert!(message.content_parts.is_empty());
        let message: Message = serde_json::from_value(json!({"role": "assistant"})).unwrap();
        assert_eq!(message.content, "");
    }

    #[test]
    fn audio_part_base64_encodes_the_clip() {
        let message = Message::user_parts(vec![
            ContentPart::text("What does the speaker ask?"),
            ContentPart::audio(AudioFormat::Wav, b"RIFF\x00\xff"),
            ContentPart::input_audio("SUQz", AudioFormat::Mp3),
        ]);
        let wire = json!({"role": "user", "content": [
            {"type": "text", "text": "What does the speaker ask?"},
            {"type": "input_audio", "input_audio": {"data": "UklGRgD/", "format": "wav"}},
            {"type": "input_audio", "input_audio": {"data": "SUQz", "format": "mp3"}}
        ]});
        assert_eq!(serde_json::to_value(&message).unwrap(), wire);
        assert_eq!(serde_json::from_value::<Message>(wire).unwrap(), message);
        assert_eq!(
            ContentPart::audio(AudioFormat::Wav, b"x").detail(ImageDetail::High),
            ContentPart::input_audio("eA==", AudioFormat::Wav)
        );
    }

    /// The form split at `boundary`: each part's head and bytes.
    fn form_parts(body: &[u8], boundary: &str) -> Vec<(String, Vec<u8>)> {
        let delimiter = format!("\r\n--{boundary}");
        let body = [b"\r\n".as_slice(), body].concat();
        let mut parts = Vec::new();
        let mut rest = &body[..];
        loop {
            let at = rest
                .windows(delimiter.len())
                .position(|window| window == delimiter.as_bytes())
                .unwrap();
            if at > 0 || !parts.is_empty() {
                let part = &rest[..at];
                let split = part.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
                parts.push((
                    String::from_utf8(part[2..split].to_vec()).unwrap(),
                    part[split + 4..].to_vec(),
                ));
            }
            rest = &rest[at + delimiter.len()..];
            if rest == b"--\r\n" {
                return parts;
            }
        }
    }

    #[test]
    fn transcription_form_sends_fields_and_the_clip_intact() {
        let clip: Vec<u8> = (0..=255u8).chain(*b"\r\n--\r\n").collect();
        let request =
            TranscriptionRequest::new("transcribe-default", clip.clone(), "a\"b\r\nc é.wav")
                .language("en")
                .prompt("Gateway")
                .temperature(0.5)
                .user("user-42");
        let (content_type, body) = request.form(|| "B0".to_owned());
        assert_eq!(content_type, "multipart/form-data; boundary=B0");
        let parts = form_parts(&body, "B0");
        let fields: Vec<_> = parts[..parts.len() - 1]
            .iter()
            .map(|(head, value)| (head.as_str(), String::from_utf8(value.clone()).unwrap()))
            .collect();
        assert_eq!(
            fields,
            [
                (
                    "Content-Disposition: form-data; name=\"model\"",
                    "transcribe-default".into()
                ),
                (
                    "Content-Disposition: form-data; name=\"language\"",
                    "en".into()
                ),
                (
                    "Content-Disposition: form-data; name=\"prompt\"",
                    "Gateway".into()
                ),
                (
                    "Content-Disposition: form-data; name=\"temperature\"",
                    "0.5".into()
                ),
                (
                    "Content-Disposition: form-data; name=\"user\"",
                    "user-42".into()
                ),
                (
                    "Content-Disposition: form-data; name=\"response_format\"",
                    "json".into()
                ),
            ]
        );
        let (head, bytes) = parts.last().unwrap();
        assert_eq!(
            head,
            "Content-Disposition: form-data; name=\"file\"; filename=\"a%22b%0D%0Ac é.wav\"\r\n\
             Content-Type: application/octet-stream"
        );
        assert_eq!(bytes, &clip);
    }

    #[test]
    fn transcription_form_defaults_and_numbers() {
        let request = TranscriptionRequest::new("m", Vec::new(), "");
        let (_, body) = request.form(|| "B".to_owned());
        let text = String::from_utf8(body).unwrap();
        assert!(text.contains("filename=\"audio\""), "{text}");
        assert!(!text.contains("temperature"), "{text}");
        for (temperature, wire) in [(0.0, "0"), (1.0, "1"), (0.25, "0.25"), (1e-7, "0.0000001")] {
            let (_, body) = request
                .clone()
                .temperature(temperature)
                .form(|| "B".to_owned());
            let needle = format!("name=\"temperature\"\r\n\r\n{wire}\r\n");
            assert!(String::from_utf8(body).unwrap().contains(&needle), "{wire}");
        }
    }

    #[test]
    fn transcription_boundary_never_occurs_in_the_form() {
        let request = TranscriptionRequest::new("m", b"xx--B1yy".to_vec(), "B2.wav").prompt("B3");
        let mut candidates = ["B1", "B2", "B3", "B4"].into_iter();
        let (content_type, _) = request.form(|| candidates.next().unwrap().to_owned());
        assert_eq!(content_type, "multipart/form-data; boundary=B4");
        let (first, second) = (random_boundary(), random_boundary());
        assert_ne!(first, second);
        assert_eq!(first.len(), "----gateway-".len() + 32);
        assert!(first.starts_with("----gateway-"));
    }

    #[test]
    fn speech_request_sends_only_set_options() {
        let request = SpeechRequest::new("speech-default", "Hello.", "alloy");
        assert_eq!(
            serde_json::to_value(&request).unwrap(),
            json!({"model": "speech-default", "input": "Hello.", "voice": "alloy"})
        );
        let request = request
            .instructions("Calm.")
            .speed(0.75)
            .response_format(SpeechFormat::Pcm)
            .user("user-42");
        assert_eq!(
            serde_json::to_value(&request).unwrap(),
            json!({"model": "speech-default", "input": "Hello.", "voice": "alloy",
                   "instructions": "Calm.", "speed": 0.75, "response_format": "pcm",
                   "user": "user-42"})
        );
    }

    #[test]
    fn speech_usage_reads_the_headers_sent() {
        let lookup = |pairs: &'static [(&'static str, &'static str)]| {
            move |name: &str| {
                pairs
                    .iter()
                    .find(|(key, _)| *key == name)
                    .map(|(_, value)| *value)
            }
        };
        assert_eq!(Usage::from_headers(lookup(&[])), None);
        assert_eq!(
            Usage::from_headers(lookup(&[
                ("x-gateway-usage-characters", "x"),
                ("x-gateway-usage-quality", "perfect")
            ])),
            None
        );
        let usage = Usage::from_headers(lookup(&[
            ("x-gateway-usage-characters", "13"),
            ("x-gateway-usage-input-tokens", "-1"),
            ("x-gateway-usage-quality", "estimated"),
            ("x-gateway-usage-completeness", "partial"),
        ]))
        .unwrap();
        assert_eq!(
            serde_json::to_value(&usage).unwrap(),
            json!({"input_tokens": null, "output_tokens": null, "cached_input_tokens": null,
                   "reasoning_tokens": null, "other_tokens": null, "characters": 13,
                   "quality": "estimated", "completeness": "partial"})
        );
        let usage = Usage::from_headers(lookup(&[
            ("x-gateway-usage-input-tokens", "9"),
            ("x-gateway-usage-output-tokens", "420"),
            ("x-gateway-usage-audio-output-tokens", "400"),
        ]))
        .unwrap();
        assert_eq!(
            (
                usage.input_tokens,
                usage.output_tokens,
                usage.audio_output_tokens
            ),
            (Some(9), Some(420), Some(400))
        );
        assert_eq!(usage.quality, UsageQuality::Unknown);
        assert_eq!(usage.completeness, UsageCompleteness::Unavailable);
    }

    #[test]
    fn usage_reads_audio_counters() {
        let response: TranscriptionResponse = serde_json::from_value(json!({
            "text": "Hello.",
            "usage": {"input_tokens": 40, "audio_input_tokens": 38, "audio_seconds": 3,
                      "quality": "exact", "completeness": "complete"}
        }))
        .unwrap();
        let usage = response.usage.unwrap();
        assert_eq!(
            (
                usage.audio_input_tokens,
                usage.audio_seconds,
                usage.characters
            ),
            (Some(38), Some(3), None)
        );
        let response: TranscriptionResponse =
            serde_json::from_value(json!({"text": "", "usage": null})).unwrap();
        assert_eq!(response.usage, None);
    }
}
