//! Realtime sessions on Gemini Live (D-039): `BidiGenerateContent` over a
//! WebSocket, on Agent Platform (a Google token, the deployment's project
//! and location) or the Gemini API (a key), translated to and from OpenAI's
//! GA Realtime events.
//!
//! Gemini Live takes a session's settings once, in its first message
//! (`setup`); the client's `session.update`s before the conversation starts
//! are gathered and sent as that setup when the first event that needs the
//! model arrives (audio, an item, a response), and one after it that changes
//! anything is refused. The client's 24 kHz audio is resampled to the 16 kHz
//! Gemini hears; Gemini speaks at 24 kHz. A response starts at the model's
//! first output and ends at `turnComplete`, an interruption or a function
//! call. It settles at its turn's usage: Gemini reports each turn's
//! `usageMetadata` as it accumulates (the conversation so far as its
//! input), so only the last, with or after `turnComplete`, is final; one
//! that ended earlier (interrupted, or calling a function) waits for it
//! within the grace `ga::Responses` gives.
//!
//! While Gemini has yet to accept the setup, the client's events are still
//! read, and what they send waits (at most [`MAX_HELD_BYTES`]), so a
//! client streaming audio is not held back; a setup not accepted within
//! [`SETUP_TIMEOUT`] ends the session as a timeout.

use std::{collections::VecDeque, time::Duration};

use base64::Engine as _;
use futures::{SinkExt, StreamExt};
use reqwest::header::{self, HeaderName, HeaderValue};
use serde_json::{Map, Value, json};
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::{self, Message};
use url::Url;

use super::{GeminiAdapter, PROVIDER, internal_error};
use crate::{
    config::{AgentPlatform, GeminiAuth},
    domain::{
        inference::{InferenceContext, ProviderError, ProviderErrorCategory},
        realtime::error_event,
    },
    provider::realtime::{
        RealtimeConnection,
        bridge::{self, Inbound, Outbox, Translator},
        ga::{
            self, Abilities, Ending, MAX_PENDING_TEXT_BYTES, Report, Responses, SessionConfig,
            TurnDetection, Usage,
        },
        open_socket,
        pcm::Resampler,
        unavailable, websocket_url,
    },
};

/// The rate Gemini Live hears.
const INPUT_RATE: u32 = 16_000;
/// How long Gemini may take to accept a session's setup.
const SETUP_TIMEOUT: Duration = Duration::from_secs(15);
/// What may wait for the setup to be accepted (about 15 s of 16 kHz audio,
/// base64, and room to spare).
const MAX_HELD_BYTES: usize = 2 * 1024 * 1024;
/// Function calls awaiting their output, at most; the oldest is forgotten.
const MAX_CALLS: usize = 64;

/// Gemini's prebuilt voices, in its spelling.
const VOICES: [&str; 30] = [
    "Achernar",
    "Achird",
    "Algenib",
    "Algieba",
    "Alnilam",
    "Aoede",
    "Autonoe",
    "Callirrhoe",
    "Charon",
    "Despina",
    "Enceladus",
    "Erinome",
    "Fenrir",
    "Gacrux",
    "Iapetus",
    "Kore",
    "Laomedeia",
    "Leda",
    "Orus",
    "Puck",
    "Pulcherrima",
    "Rasalgethi",
    "Sadachbia",
    "Sadaltager",
    "Schedar",
    "Sulafat",
    "Umbriel",
    "Vindemiatrix",
    "Zephyr",
    "Zubenelgenubi",
];

fn voice(name: &str) -> Option<&'static str> {
    VOICES
        .iter()
        .find(|voice| voice.eq_ignore_ascii_case(name))
        .copied()
}

const ABILITIES: Abilities = Abilities {
    provider: "Gemini Live",
    manual_turns: true,
    uninterrupted: true,
    voice,
};

/// The Live endpoint for `model` and the name its setup gives it: on Agent
/// Platform, the location's `LlmBidiService` and the model under the
/// project and location `base_url` names; on the Gemini API, its
/// `GenerativeService` at `base_url`'s version and `models/<model>`.
fn target(
    base_url: &Url,
    platform: Option<&AgentPlatform>,
    model: &str,
) -> Result<(Url, String), ProviderError> {
    if model.is_empty() || model.contains(['/', '?', '#', ' ', '\n', '\r']) {
        return Err(internal_error());
    }
    match platform {
        Some(_) => {
            // `…/v1/projects/<p>/locations/<l>/publishers/google`.
            let path = base_url.path().trim_matches('/');
            let publisher = path
                .strip_prefix("v1/")
                .filter(|rest| rest.starts_with("projects/"))
                .ok_or_else(internal_error)?;
            Ok((
                websocket_url(
                    base_url,
                    "/ws/google.cloud.aiplatform.v1.LlmBidiService/BidiGenerateContent",
                )?,
                format!("{publisher}/models/{model}"),
            ))
        }
        None => {
            let version = base_url
                .path_segments()
                .and_then(|mut segments| segments.rfind(|segment| !segment.is_empty()))
                .filter(|segment| segment.starts_with("v1"))
                .unwrap_or("v1beta");
            Ok((
                websocket_url(
                    base_url,
                    &format!(
                        "/ws/google.ai.generativelanguage.{version}.GenerativeService.BidiGenerateContent"
                    ),
                )?,
                format!("models/{model}"),
            ))
        }
    }
}

/// The handshake's credential: the key, or a Google token and the project
/// its quota is billed to.
async fn credential(
    auth: &GeminiAuth,
    timeout: Duration,
) -> Result<Vec<(HeaderName, HeaderValue)>, ProviderError> {
    let sensitive = |value: &str| {
        HeaderValue::from_str(value)
            .map(|mut value| {
                value.set_sensitive(true);
                value
            })
            .map_err(|_| internal_error())
    };
    Ok(match auth {
        GeminiAuth::ApiKey(key) => {
            vec![(HeaderName::from_static("x-goog-api-key"), sensitive(key)?)]
        }
        GeminiAuth::Google {
            token,
            quota_project,
        } => {
            let token = token
                .get_within(timeout)
                .await
                .map_err(crate::provider::credentials_error)?;
            let mut headers = vec![(
                header::AUTHORIZATION,
                sensitive(&format!("Bearer {}", token.as_str()))?,
            )];
            if let Some(project) = quota_project {
                headers.push((
                    HeaderName::from_static("x-goog-user-project"),
                    HeaderValue::from_str(project).map_err(|_| internal_error())?,
                ));
            }
            headers
        }
    })
}

/// Opens a Live session for the context's model.
pub(super) async fn connect(
    adapter: &GeminiAdapter,
    context: &InferenceContext,
) -> Result<RealtimeConnection, ProviderError> {
    let model = context.deployment.model();
    let (url, resource) = target(&adapter.base_url, adapter.agent_platform.as_ref(), model)?;
    let headers = credential(&adapter.auth, adapter.request_timeout).await?;
    let (socket, request_id) = open_socket(PROVIDER, url, headers, adapter.request_timeout).await?;
    let (sink, stream) = socket.split();
    let sink = sink
        .sink_map_err(|_| unavailable(PROVIDER))
        .with(|message: Value| {
            futures::future::ready(Ok::<_, ProviderError>(Message::text(message.to_string())))
        });
    let stream = stream.filter_map(|message| futures::future::ready(inbound(message)));
    Ok(bridge::bridge(
        PROVIDER,
        Live::new(model, resource),
        Box::pin(sink),
        Box::pin(stream),
        request_id,
    ))
}

/// A WebSocket message from Gemini: its JSON (sent as text or binary), or
/// the socket's end.
fn inbound(message: Result<Message, tungstenite::Error>) -> Option<Result<Inbound, ProviderError>> {
    let json = |bytes: &[u8]| {
        Some(
            serde_json::from_slice(bytes)
                .map(Inbound::Event)
                .map_err(|_| {
                    ProviderError::new(ProviderErrorCategory::Protocol).with_provider(PROVIDER)
                }),
        )
    };
    match message {
        Ok(Message::Text(text)) => json(text.as_bytes()),
        Ok(Message::Binary(bytes)) => json(&bytes),
        Ok(Message::Close(frame)) => {
            let close =
                frame.map(|frame| (u16::from(frame.code), frame.reason.as_str().to_owned()));
            if let Some((code, reason)) = close.as_ref().filter(|(code, _)| *code != 1000) {
                // Google's reason names the refused setup (a model not
                // found, a bad option); kept to the gateway's log.
                let reason: String = reason.chars().take(256).collect();
                tracing::warn!(code, reason = %reason, "Gemini Live closed a session");
            }
            Some(Ok(Inbound::Closed(close)))
        }
        Ok(Message::Ping(_) | Message::Pong(_) | Message::Frame(_)) => None,
        Err(tungstenite::Error::ConnectionClosed | tungstenite::Error::AlreadyClosed) => {
            Some(Ok(Inbound::Closed(None)))
        }
        Err(_) => Some(Err(unavailable(PROVIDER))),
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Setup {
    /// Not sent: `session.update`s are gathered.
    Pending,
    /// Sent, not yet accepted: client events wait.
    Sent,
    Complete,
}

/// The user's turn, as its transcript arrives.
struct UserTurn {
    item_id: String,
    transcript: String,
}

/// One Live session's translation.
pub(super) struct Live {
    model: String,
    resource: String,
    session_id: String,
    config: SessionConfig,
    setup: Setup,
    setup_by: Option<Instant>,
    /// Messages for Gemini that wait for its setup to be accepted, and
    /// their bytes.
    held: Vec<Value>,
    held_bytes: usize,
    input: Resampler,
    /// Gemini's audio, at another rate than 24 kHz, made 24 kHz.
    output: Option<Resampler>,
    responses: Responses,
    /// Text items not yet sent, and their bytes.
    turns: Vec<Value>,
    turn_bytes: usize,
    /// Taking turns by hand, the user's turn is open (`activityStart` sent).
    speaking: bool,
    /// The model answers by itself (after a committed turn or a function's
    /// output): the client's `response.create` asks for nothing more.
    answer_expected: bool,
    /// The model completed a turn since the client's last content (text,
    /// a function's output, a committed turn, or speech Gemini heard): a
    /// bare `response.create` has nothing new to answer.
    answered: bool,
    /// Function calls awaiting their output: call id and name.
    calls: VecDeque<(String, String)>,
    user: Option<UserTurn>,
    /// Audio was appended since the last commit: already forwarded, as
    /// the provider hears it, so it cannot be cleared.
    buffered: bool,
    /// Gemini's turn is under way (it said something since the last
    /// `turnComplete`).
    in_turn: bool,
    /// The turn's latest usage: final only with or after `turnComplete`.
    turn_usage: Option<Usage>,
    /// What this turn's responses were charged so far: a response that
    /// called a function, ended before its turn, was charged what Gemini
    /// had reported then; the turn's last response is charged the rest.
    turn_charged: Usage,
    /// The turn completed without usage: a usage report before the next
    /// turn is its.
    awaiting_final: bool,
}

impl Live {
    fn new(model: &str, resource: String) -> Self {
        Self {
            model: model.to_owned(),
            resource,
            session_id: ga::id("sess"),
            config: SessionConfig::default(),
            setup: Setup::Pending,
            setup_by: None,
            held: Vec::new(),
            held_bytes: 0,
            input: Resampler::new(ga::RATE, INPUT_RATE).expect("valid rates"),
            output: None,
            responses: Responses::default(),
            turns: Vec::new(),
            turn_bytes: 0,
            speaking: false,
            answer_expected: false,
            answered: false,
            calls: VecDeque::new(),
            user: None,
            buffered: false,
            in_turn: false,
            turn_usage: None,
            turn_charged: Usage::default(),
            awaiting_final: false,
        }
    }

    /// The `setup` message for the session's settings.
    fn setup_message(&self) -> Option<Value> {
        let config = &self.config;
        // The session always caps output first (D-039); without a cap the
        // setup is not sent.
        let cap = config.max_output_tokens?;
        let mut generation = json!({"responseModalities": ["AUDIO"], "maxOutputTokens": cap});
        if let Some((_, Some(voice))) = &config.voice {
            generation["speechConfig"] =
                json!({"voiceConfig": {"prebuiltVoiceConfig": {"voiceName": voice}}});
        }
        let mut setup = Map::new();
        setup.insert("model".into(), json!(self.resource));
        setup.insert("generationConfig".into(), generation);
        if let Some(instructions) = &config.instructions {
            setup.insert(
                "systemInstruction".into(),
                json!({"parts": [{"text": instructions}]}),
            );
        }
        if !config.tools.is_empty() {
            let declarations: Vec<Value> = config
                .tools
                .iter()
                .map(|tool| {
                    let mut declaration = json!({"name": tool.name});
                    if let Some(description) = &tool.description {
                        declaration["description"] = json!(description);
                    }
                    if let Some(parameters) = &tool.parameters {
                        declaration["parametersJsonSchema"] = parameters.clone();
                    }
                    declaration
                })
                .collect();
            setup.insert(
                "tools".into(),
                json!([{"functionDeclarations": declarations}]),
            );
        }
        let input_config = match &config.turn_detection {
            TurnDetection::Manual => json!({"automaticActivityDetection": {"disabled": true}}),
            TurnDetection::Server {
                silence_ms,
                prefix_padding_ms,
                interrupt,
            } => {
                let mut detection = json!({"disabled": false});
                if let Some(ms) = silence_ms {
                    detection["silenceDurationMs"] = json!(ms);
                }
                if let Some(ms) = prefix_padding_ms {
                    detection["prefixPaddingMs"] = json!(ms);
                }
                let mut config = json!({"automaticActivityDetection": detection});
                if !interrupt {
                    config["activityHandling"] = json!("NO_INTERRUPTION");
                }
                config
            }
        };
        setup.insert("realtimeInputConfig".into(), input_config);
        if config.transcribe_input {
            setup.insert("inputAudioTranscription".into(), json!({}));
        }
        // What the model says is always transcribed: the response's
        // transcript, for the client and the trace.
        setup.insert("outputAudioTranscription".into(), json!({}));
        Some(json!({"setup": setup}))
    }

    /// Sends the setup if it was not sent; `false` (with the failure) when
    /// it cannot be.
    fn ensure_setup(&mut self, out: &mut Outbox) -> bool {
        if self.setup != Setup::Pending {
            return true;
        }
        let Some(setup) = self.setup_message() else {
            out.failure = Some(ProviderError::not_sent(ProviderErrorCategory::Internal));
            return false;
        };
        out.upstream.push(setup);
        self.setup = Setup::Sent;
        self.setup_by = Some(Instant::now() + SETUP_TIMEOUT);
        true
    }

    /// Sends `message` once the setup is accepted.
    fn send(&mut self, out: &mut Outbox, message: Value) {
        match self.setup {
            Setup::Complete => out.upstream.push(message),
            Setup::Pending | Setup::Sent => {
                self.held_bytes = self.held_bytes.saturating_add(message.to_string().len());
                if self.held_bytes > MAX_HELD_BYTES {
                    // Far more than the setup's wait takes: the setup is
                    // not being accepted.
                    out.failure = Some(
                        ProviderError::new(ProviderErrorCategory::Timeout).with_provider(PROVIDER),
                    );
                    return;
                }
                self.held.push(message);
            }
        }
    }

    /// The text items gathered, sent as context (`turnComplete` false) or
    /// as the turn the model answers.
    fn send_turns(&mut self, out: &mut Outbox, complete: bool) {
        let turns = std::mem::take(&mut self.turns);
        self.turn_bytes = 0;
        let mut content = json!({"turnComplete": complete});
        if !turns.is_empty() {
            self.answered = false;
            content["turns"] = Value::Array(turns);
        }
        self.send(out, json!({"clientContent": content}));
    }

    fn user_item(&mut self) -> &mut UserTurn {
        self.user.get_or_insert_with(|| UserTurn {
            item_id: ga::id("item"),
            transcript: String::new(),
        })
    }

    fn session_updated(&self, out: &mut Outbox) {
        out.client.push(ga::event(
            "session.updated",
            json!({"session": self.config.session_object(&self.session_id, &self.model)}),
        ));
    }

    fn item_created(out: &mut Outbox, mut item: Map<String, Value>) {
        item.entry("id").or_insert_with(|| json!(ga::id("item")));
        item.insert("object".into(), json!("realtime.item"));
        item.insert("status".into(), json!("completed"));
        let item = Value::Object(item);
        out.client.push(ga::event(
            "conversation.item.added",
            json!({"previous_item_id": null, "item": item}),
        ));
        out.client.push(ga::event(
            "conversation.item.done",
            json!({"previous_item_id": null, "item": item}),
        ));
    }

    fn session_update(&mut self, event: &Map<String, Value>, id: Option<&str>, out: &mut Outbox) {
        let Some(Value::Object(session)) = event.get("session") else {
            out.client
                .push(ga::invalid("session.update needs a `session` object", id));
            return;
        };
        let next = match self.config.apply(session, &ABILITIES) {
            Ok(next) => next,
            Err(message) => return out.client.push(ga::unsupported(&message, id)),
        };
        if self.setup != Setup::Pending && next != self.config {
            return out.client.push(ga::unsupported(
                "Gemini Live takes a session's settings once, before the conversation starts: open a new session to change them",
                id,
            ));
        }
        self.config = next;
        self.session_updated(out);
    }

    fn append(&mut self, event: &Map<String, Value>, id: Option<&str>, out: &mut Outbox) {
        let audio = event.get("audio").and_then(Value::as_str).unwrap_or("");
        let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(audio) else {
            return out
                .client
                .push(ga::invalid("`audio` must be base64 PCM16", id));
        };
        if !self.ensure_setup(out) {
            return;
        }
        if !bytes.is_empty() {
            self.buffered = true;
        }
        if !self.turns.is_empty() {
            self.send_turns(out, false);
        }
        if self.config.turn_detection == TurnDetection::Manual && !self.speaking {
            self.speaking = true;
            self.send(out, json!({"realtimeInput": {"activityStart": {}}}));
        }
        let audio = self.input.push(&bytes);
        if !audio.is_empty() {
            let data = base64::engine::general_purpose::STANDARD.encode(audio);
            self.send(
                out,
                json!({"realtimeInput": {"audio": {"data": data,
                                                   "mimeType": format!("audio/pcm;rate={INPUT_RATE}")}}}),
            );
        }
    }

    fn commit(&mut self, out: &mut Outbox) {
        if !self.ensure_setup(out) {
            return;
        }
        self.buffered = false;
        match self.config.turn_detection {
            TurnDetection::Manual => {
                if self.speaking {
                    self.speaking = false;
                    self.answer_expected = true;
                    self.answered = false;
                    self.send(out, json!({"realtimeInput": {"activityEnd": {}}}));
                }
            }
            TurnDetection::Server { .. } => {
                self.send(out, json!({"realtimeInput": {"audioStreamEnd": true}}));
            }
        }
        let item_id = self.user_item().item_id.clone();
        out.client.push(ga::event(
            "input_audio_buffer.committed",
            json!({"previous_item_id": null, "item_id": item_id}),
        ));
    }

    fn item_create(&mut self, event: &Map<String, Value>, id: Option<&str>, out: &mut Outbox) {
        let Some(Value::Object(item)) = event.get("item") else {
            return out
                .client
                .push(ga::invalid("conversation.item.create needs an `item`", id));
        };
        match item.get("type").and_then(Value::as_str) {
            Some("message") | None => {
                let role = match item.get("role").and_then(Value::as_str) {
                    Some("user") => "user",
                    Some("assistant") => "model",
                    _ => {
                        return out.client.push(ga::unsupported(
                            "Gemini Live takes user and assistant messages; set instructions with session.update",
                            id,
                        ));
                    }
                };
                let mut parts = Vec::new();
                let mut bytes = 0;
                for part in item
                    .get("content")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    match (
                        part.get("type").and_then(Value::as_str),
                        part.get("text").and_then(Value::as_str),
                    ) {
                        (Some("input_text" | "text" | "output_text"), Some(text)) => {
                            bytes += text.len();
                            parts.push(json!({"text": text}));
                        }
                        _ => {
                            return out.client.push(ga::unsupported(
                                "through Gemini Live, items carry text; send audio with input_audio_buffer.append",
                                id,
                            ));
                        }
                    }
                }
                if parts.is_empty() {
                    return out.client.push(ga::invalid("the message has no text", id));
                }
                if self.turn_bytes + bytes > MAX_PENDING_TEXT_BYTES {
                    return out.client.push(ga::unsupported(
                        "too much text waits for a response: send response.create first",
                        id,
                    ));
                }
                if !self.ensure_setup(out) {
                    return;
                }
                self.turn_bytes += bytes;
                self.turns.push(json!({"role": role, "parts": parts}));
                Self::item_created(out, item.clone());
            }
            Some("function_call_output") => {
                let call_id = item.get("call_id").and_then(Value::as_str).unwrap_or("");
                let Some(position) = self.calls.iter().position(|(id, _)| id == call_id) else {
                    return out.client.push(ga::unsupported(
                        "no function call with this `call_id` waits for its output",
                        id,
                    ));
                };
                if !self.ensure_setup(out) {
                    return;
                }
                let (call_id, name) = self.calls.remove(position).expect("found above");
                let output = item.get("output").and_then(Value::as_str).unwrap_or("");
                // Gemini takes an object: one the output is, or the output
                // under `output`.
                let response = match serde_json::from_str::<Value>(output) {
                    Ok(Value::Object(object)) => Value::Object(object),
                    _ => json!({"output": output}),
                };
                self.answer_expected = true;
                self.answered = false;
                self.send(
                    out,
                    json!({"toolResponse": {"functionResponses": [
                        {"id": call_id, "name": name, "response": response}]}}),
                );
                Self::item_created(out, item.clone());
            }
            Some(kind) => out.client.push(ga::unsupported(
                &format!("Gemini Live takes no `{kind}` items"),
                id,
            )),
        }
    }

    fn response_create(&mut self, event: &Map<String, Value>, id: Option<&str>, out: &mut Outbox) {
        if let Some(Value::Object(response)) = event.get("response") {
            if let Err(message) = self.config.per_response(response, &ABILITIES) {
                return out.client.push(ga::unsupported(&message, id));
            }
        }
        if self.turns.is_empty() && self.answer_expected {
            // The model answers the committed turn, or the function's
            // output, by itself, perhaps already: this asks for nothing
            // more, whenever it comes.
            self.answer_expected = false;
            return;
        }
        if self.responses.active() {
            return out.client.push(error_event(
                "conversation_already_has_active_response",
                "a response is under way: wait for its response.done",
                id,
            ));
        }
        if !self.ensure_setup(out) {
            return;
        }
        if self.turns.is_empty() && self.answered {
            // The model answered the client's last content already (the
            // turn completed before this came): asking again would answer
            // twice.
            return;
        }
        self.answer_expected = false;
        self.send_turns(out, true);
    }

    fn server_content(&mut self, content: &Value, out: &mut Outbox) {
        if field(content, "interrupted").and_then(Value::as_bool) == Some(true) {
            if matches!(self.config.turn_detection, TurnDetection::Server { .. }) {
                let item_id = self.user_item().item_id.clone();
                out.client.push(ga::event(
                    "input_audio_buffer.speech_started",
                    json!({"audio_start_ms": 0, "item_id": item_id}),
                ));
            }
            self.responses.end(&mut out.client, Ending::Interrupted);
        }
        if let Some(text) = field(content, "inputTranscription")
            .and_then(|transcription| field(transcription, "text"))
            .and_then(Value::as_str)
            .filter(|text| !text.is_empty())
        {
            // The user spoke: something new to answer.
            self.answered = false;
            let user = self.user_item();
            user.transcript.push_str(text);
            let item_id = user.item_id.clone();
            if self.config.transcribe_input {
                out.client.push(ga::event(
                    "conversation.item.input_audio_transcription.delta",
                    json!({"item_id": item_id, "content_index": 0, "delta": text}),
                ));
            }
        }
        for part in field(content, "modelTurn")
            .and_then(|turn| field(turn, "parts"))
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let Some(data) = field(part, "inlineData") else {
                // Text parts of an audio model are its thoughts; what it
                // says comes as the output transcription.
                continue;
            };
            let mime = field(data, "mimeType")
                .and_then(Value::as_str)
                .unwrap_or("");
            if !mime.starts_with("audio/pcm") {
                continue;
            }
            let Some(bytes) = field(data, "data")
                .and_then(Value::as_str)
                .and_then(|data| base64::engine::general_purpose::STANDARD.decode(data).ok())
            else {
                out.failure = Some(
                    ProviderError::new(ProviderErrorCategory::Protocol).with_provider(PROVIDER),
                );
                return;
            };
            let delta = match pcm_rate(mime) {
                Some(rate) if rate != ga::RATE => {
                    let resampler = match &mut self.output {
                        Some(resampler) if resampler.source_rate() == rate => resampler,
                        _ => match Resampler::new(rate, ga::RATE) {
                            Some(resampler) => self.output.insert(resampler),
                            None => continue,
                        },
                    };
                    resampler.push(&bytes)
                }
                _ => bytes,
            };
            if !delta.is_empty() {
                self.responses.audio(
                    &mut out.client,
                    base64::engine::general_purpose::STANDARD.encode(delta),
                );
            }
        }
        if let Some(text) = field(content, "outputTranscription")
            .and_then(|transcription| field(transcription, "text"))
            .and_then(Value::as_str)
        {
            if !text.is_empty() {
                self.responses.transcript(&mut out.client, text);
            }
        }
    }

    /// Gemini said something: if its last turn had completed, a new turn
    /// begins.
    fn begin_turn(&mut self) {
        if self.in_turn {
            return;
        }
        self.in_turn = true;
        self.turn_usage = None;
        self.turn_charged = Usage::default();
        // The last turn's usage never came: its response settles with what
        // it had, or unknown.
        self.awaiting_final = false;
    }

    /// The turn ended: the user's transcript is complete, the response
    /// ends, and the turn's usage, if reported, is final.
    fn turn_complete(&mut self, out: &mut Outbox) {
        if let Some(user) = self.user.take() {
            if self.config.transcribe_input && !user.transcript.is_empty() {
                out.client.push(ga::event(
                    "conversation.item.input_audio_transcription.completed",
                    json!({"item_id": user.item_id, "content_index": 0,
                           "transcript": user.transcript}),
                ));
            }
        }
        self.responses.end(&mut out.client, Ending::Completed);
        self.in_turn = false;
        // A response.create the turn made needless has had its time; one
        // that comes now has nothing new to answer.
        self.answer_expected = false;
        self.answered = true;
        match self.turn_usage.take() {
            Some(usage) => self.turn_rest(usage, out),
            None => self.awaiting_final = true,
        }
    }

    /// The turn's final usage, less what its earlier responses were
    /// charged, to the response current now: the turn is charged once.
    fn turn_rest(&mut self, usage: Usage, out: &mut Outbox) {
        let rest = self.uncharged(usage);
        self.turn_charged = Usage::default();
        self.responses
            .add_usage(&mut out.client, rest, Report::Final);
    }

    /// What `usage`, Gemini's count for the turn so far, adds to what the
    /// turn's responses were charged.
    ///
    /// Unverified, to be confirmed on dev with one real tool-call turn:
    /// that Gemini's count accumulates across a function call within a
    /// turn, so the difference is what the turn did since the last charge.
    /// A count below what was charged in any field means it does not (it
    /// started again, say, for the generation after the call): the count is
    /// then charged whole, so the turn is never charged less than Gemini
    /// counted, and the mismatch is logged.
    fn uncharged(&self, usage: Usage) -> Usage {
        if usage.covers(self.turn_charged) {
            return usage.less(self.turn_charged);
        }
        let (charged, counted) = (self.turn_charged, usage);
        tracing::warn!(
            session_id = %self.session_id,
            counted_input_text = counted.input_text,
            counted_input_audio = counted.input_audio,
            counted_output_text = counted.output_text,
            counted_output_audio = counted.output_audio,
            charged_input_text = charged.input_text,
            charged_input_audio = charged.input_audio,
            charged_output_text = charged.output_text,
            charged_output_audio = charged.output_audio,
            "Gemini Live reported a turn's usage below what the turn was already charged; charging the count whole"
        );
        usage
    }

    fn tool_call(&mut self, call: &Value, out: &mut Outbox) {
        for function in field(call, "functionCalls")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let (Some(call_id), Some(name)) = (
                field(function, "id").and_then(Value::as_str),
                field(function, "name").and_then(Value::as_str),
            ) else {
                continue;
            };
            let arguments = field(function, "args")
                .cloned()
                .unwrap_or_else(|| json!({}))
                .to_string();
            self.responses
                .function_call(&mut out.client, call_id, name, &arguments);
            if self.calls.len() >= MAX_CALLS {
                self.calls.pop_front();
            }
            self.calls.push_back((call_id.to_owned(), name.to_owned()));
        }
        // The model waits for the outputs: as OpenAI's, the response that
        // called them is done. Gemini reports usage for the turn, which may
        // go on after the outputs (the answer, a response of its own): this
        // one is charged what Gemini reported so far (nothing, if it
        // reported nothing), and the turn's last response the rest. It
        // finishes with the `turnComplete` that follows, or after the grace.
        let so_far = self.uncharged(self.turn_usage.unwrap_or_default());
        self.responses
            .add_usage(&mut out.client, so_far, Report::Interim);
        self.turn_charged = self.turn_charged.plus(so_far);
        self.responses.end(&mut out.client, Ending::Completed);
    }
}

impl Translator for Live {
    fn opened(&mut self, out: &mut Outbox) {
        out.client.push(ga::event(
            "session.created",
            json!({"session": self.config.session_object(&self.session_id, &self.model)}),
        ));
    }

    fn client_event(&mut self, text: &str, out: &mut Outbox) {
        let Ok(Value::Object(event)) = serde_json::from_str::<Value>(text) else {
            return out
                .client
                .push(ga::invalid("the event is not a JSON object", None));
        };
        let id = event.get("event_id").and_then(Value::as_str);
        match event.get("type").and_then(Value::as_str).unwrap_or("") {
            "session.update" => self.session_update(&event, id, out),
            "input_audio_buffer.append" => self.append(&event, id, out),
            "input_audio_buffer.commit" => self.commit(out),
            "input_audio_buffer.clear" => {
                // Audio is forwarded as it comes: what was appended since
                // the last commit was heard already and cannot be taken
                // back. Only an empty buffer is cleared.
                if self.buffered {
                    out.client.push(ga::unsupported(
                        "Gemini Live has heard the audio already: it cannot be cleared",
                        id,
                    ));
                } else {
                    out.client
                        .push(ga::event("input_audio_buffer.cleared", json!({})));
                }
            }
            "conversation.item.create" => self.item_create(&event, id, out),
            "response.create" => self.response_create(&event, id, out),
            "response.cancel" => self.responses.cancel(),
            // WebRTC's; nothing is buffered here.
            "output_audio_buffer.clear" => {}
            kind => out.client.push(ga::unsupported(
                &format!("Gemini Live has no equivalent of `{kind}`"),
                id,
            )),
        }
    }

    fn upstream_event(&mut self, event: Value, out: &mut Outbox) {
        if field(&event, "setupComplete").is_some() && self.setup == Setup::Sent {
            self.setup = Setup::Complete;
            self.setup_by = None;
            self.held_bytes = 0;
            out.upstream.append(&mut self.held);
        }
        let call = field(&event, "toolCall");
        let content = field(&event, "serverContent");
        let says = call.is_some()
            || content.is_some_and(|content| {
                [
                    "interrupted",
                    "inputTranscription",
                    "modelTurn",
                    "outputTranscription",
                ]
                .iter()
                .any(|name| field(content, name).is_some())
            });
        if says {
            self.begin_turn();
        }
        if let Some(call) = call {
            self.tool_call(call, out);
        }
        if let Some(content) = content {
            self.server_content(content, out);
        }
        if let Some(usage) = field(&event, "usageMetadata").and_then(usage_of) {
            if self.awaiting_final && !says {
                // The completed turn's usage, after its `turnComplete`.
                self.awaiting_final = false;
                self.turn_rest(usage, out);
            } else if self.in_turn {
                // Final only with `turnComplete`.
                self.turn_usage = Some(usage);
            } else {
                // Between turns, and not the last turn's: no turn to charge
                // it to, and the next turn reports its own.
                tracing::warn!(
                    session_id = %self.session_id,
                    input_tokens = usage.input_text.saturating_add(usage.input_audio),
                    output_tokens = usage.output_text.saturating_add(usage.output_audio),
                    "Gemini Live reported usage outside a turn; ignored"
                );
            }
        }
        if content
            .and_then(|content| field(content, "turnComplete"))
            .and_then(Value::as_bool)
            == Some(true)
        {
            self.turn_complete(out);
        }
    }

    fn deadline(&self) -> Option<Instant> {
        match (self.setup_by, self.responses.deadline()) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    fn on_deadline(&mut self, out: &mut Outbox) {
        if self.setup_by.is_some_and(|by| by <= Instant::now()) {
            self.setup_by = None;
            out.failure =
                Some(ProviderError::new(ProviderErrorCategory::Timeout).with_provider(PROVIDER));
            return;
        }
        self.responses.on_deadline(&mut out.client);
    }

    fn closing(&mut self, _out: &mut Outbox) {
        // Closing the socket ends the Live session.
    }

    fn upstream_closed(&mut self, out: &mut Outbox) {
        self.responses.closed(&mut out.client);
    }
}

/// The sample rate an `audio/pcm;rate=<n>` type names.
fn pcm_rate(mime: &str) -> Option<u32> {
    mime.split(';')
        .filter_map(|parameter| parameter.trim().strip_prefix("rate="))
        .find_map(|rate| rate.trim().parse().ok())
}

/// `value[name]`, in Gemini's camelCase or the snake_case Agent Platform's
/// reference names it in.
fn field<'a>(value: &'a Value, name: &str) -> Option<&'a Value> {
    value.get(name).or_else(|| {
        let mut snake = String::with_capacity(name.len() + 4);
        for c in name.chars() {
            if c.is_ascii_uppercase() {
                snake.push('_');
                snake.push(c.to_ascii_lowercase());
            } else {
                snake.push(c);
            }
        }
        value.get(snake)
    })
}

/// A turn's usage as Gemini reports it, by modality: the prompt (the
/// conversation so far) and tool-use prompt as input, audio apart; the
/// cached part of it; the response and thoughts as output, audio apart.
/// Totals are at least what their details add up to. `None` without
/// counts.
fn usage_of(metadata: &Value) -> Option<Usage> {
    let count = |name: &str| field(metadata, name).and_then(Value::as_u64);
    // Audio, and every other modality.
    let details = |name: &str| {
        let mut split = (0_u64, 0_u64);
        for detail in field(metadata, name)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let tokens = field(detail, "tokenCount")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            if field(detail, "modality").and_then(Value::as_str) == Some("AUDIO") {
                split.0 = split.0.saturating_add(tokens);
            } else {
                split.1 = split.1.saturating_add(tokens);
            }
        }
        split
    };
    let prompt = count("promptTokenCount");
    let response = count("responseTokenCount").or_else(|| count("candidatesTokenCount"));
    if prompt.is_none() && response.is_none() {
        return None;
    }
    let split = |total: u64, (audio, other): (u64, u64)| {
        let total = total.max(audio.saturating_add(other));
        (audio, total - audio)
    };
    let (prompt_audio, prompt_text) = split(prompt.unwrap_or(0), details("promptTokensDetails"));
    let (tool_audio, tool_text) = split(
        count("toolUsePromptTokenCount").unwrap_or(0),
        details("toolUsePromptTokensDetails"),
    );
    let input_audio = prompt_audio.saturating_add(tool_audio);
    let input_text = prompt_text.saturating_add(tool_text);
    let (cached_audio, cached_text) = split(
        count("cachedContentTokenCount").unwrap_or(0),
        details("cacheTokensDetails"),
    );
    let mut response_details = details("responseTokensDetails");
    if response_details == (0, 0) {
        response_details = details("candidatesTokensDetails");
    }
    let (output_audio, response_text) = split(response.unwrap_or(0), response_details);
    Some(Usage {
        input_text,
        input_audio,
        // Never more cached than heard.
        cached_text: cached_text.min(input_text),
        cached_audio: cached_audio.min(input_audio),
        output_text: response_text.saturating_add(count("thoughtsTokenCount").unwrap_or(0)),
        output_audio,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn live() -> Live {
        Live::new(
            "gemini-live-2.5-flash-native-audio",
            "models/gemini-live-2.5-flash-native-audio".into(),
        )
    }

    fn client(live: &mut Live, event: Value) -> Outbox {
        let mut out = Outbox::default();
        live.client_event(&event.to_string(), &mut out);
        out
    }

    fn upstream(live: &mut Live, event: Value) -> Outbox {
        let mut out = Outbox::default();
        live.upstream_event(event, &mut out);
        out
    }

    fn events(out: &Outbox) -> Vec<Value> {
        out.client
            .iter()
            .map(|text| serde_json::from_str(text).unwrap())
            .collect()
    }

    fn kinds(out: &Outbox) -> Vec<String> {
        events(out)
            .iter()
            .map(|event| event["type"].as_str().unwrap().to_owned())
            .collect()
    }

    /// The gateway's cap and a client's settings, then audio: the setup
    /// goes first, and the audio waits for its acceptance.
    fn started(live: &mut Live) {
        client(
            live,
            json!({"type": "session.update",
                   "session": {"type": "realtime", "max_output_tokens": 1000}}),
        );
    }

    #[test]
    fn endpoints_follow_agent_platform_or_the_gemini_api() {
        let platform = AgentPlatform::new("tenant-project", "us-central1").unwrap();
        let base = Url::parse(&platform.base_url()).unwrap();
        let (url, model) =
            target(&base, Some(&platform), "gemini-live-2.5-flash-native-audio").unwrap();
        assert_eq!(
            url.as_str(),
            "wss://us-central1-aiplatform.googleapis.com/ws/google.cloud.aiplatform.v1.LlmBidiService/BidiGenerateContent"
        );
        assert_eq!(
            model,
            "projects/tenant-project/locations/us-central1/publishers/google/models/gemini-live-2.5-flash-native-audio"
        );
        let global = AgentPlatform::new("tenant-project", "global").unwrap();
        let (url, _) = target(
            &Url::parse(&global.base_url()).unwrap(),
            Some(&global),
            "gemini-3.8-live",
        )
        .unwrap();
        assert_eq!(url.host_str(), Some("aiplatform.googleapis.com"));
        let api = Url::parse("https://generativelanguage.googleapis.com/v1beta").unwrap();
        let (url, model) = target(&api, None, "gemini-3.8-live").unwrap();
        assert_eq!(
            url.as_str(),
            "wss://generativelanguage.googleapis.com/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent"
        );
        assert_eq!(model, "models/gemini-3.8-live");
        assert!(target(&api, None, "../x").is_err());
    }

    #[test]
    fn settings_gather_into_one_setup_sent_with_the_first_audio() {
        let mut live = live();
        let mut out = Outbox::default();
        live.opened(&mut out);
        assert_eq!(kinds(&out), ["session.created"]);
        started(&mut live);
        let out = client(
            &mut live,
            json!({"type": "session.update", "session": {"instructions": "Be brief.",
                   "max_output_tokens": 1000,
                   "audio": {"input": {"transcription": {"model": "whisper-1"},
                                       "turn_detection": {"type": "server_vad", "silence_duration_ms": 400}},
                             "output": {"voice": "puck"}},
                   "tools": [{"type": "function", "name": "clock", "parameters": {"type": "object"}}]}}),
        );
        assert_eq!(kinds(&out), ["session.updated"]);
        assert!(out.upstream.is_empty());
        // 24 kHz audio: three samples become two.
        let audio = base64::engine::general_purpose::STANDARD.encode([0_u8; 4_800]);
        let out = client(
            &mut live,
            json!({"type": "input_audio_buffer.append", "audio": audio}),
        );
        assert_eq!(out.upstream.len(), 1);
        let setup = &out.upstream[0]["setup"];
        assert_eq!(setup["model"], "models/gemini-live-2.5-flash-native-audio");
        assert_eq!(setup["generationConfig"]["maxOutputTokens"], 1000);
        assert_eq!(
            setup["generationConfig"]["responseModalities"],
            json!(["AUDIO"])
        );
        assert_eq!(
            setup["generationConfig"]["speechConfig"]["voiceConfig"]["prebuiltVoiceConfig"]["voiceName"],
            "Puck"
        );
        assert_eq!(setup["systemInstruction"]["parts"][0]["text"], "Be brief.");
        assert_eq!(
            setup["tools"][0]["functionDeclarations"][0]["name"],
            "clock"
        );
        assert_eq!(
            setup["realtimeInputConfig"]["automaticActivityDetection"]["silenceDurationMs"],
            400
        );
        assert_eq!(setup["inputAudioTranscription"], json!({}));
        assert_eq!(setup["outputAudioTranscription"], json!({}));
        // Until Gemini accepts it, what the client sends waits.
        let out = client(
            &mut live,
            json!({"type": "input_audio_buffer.append", "audio": "AAAAAAAAAAAA"}),
        );
        assert!(out.upstream.is_empty() && out.failure.is_none());
        let out = upstream(&mut live, json!({"setupComplete": {}}));
        assert_eq!(out.upstream.len(), 2);
        let audio = &out.upstream[0]["realtimeInput"]["audio"];
        assert_eq!(audio["mimeType"], "audio/pcm;rate=16000");
        let sent = base64::engine::general_purpose::STANDARD
            .decode(audio["data"].as_str().unwrap())
            .unwrap();
        assert_eq!(sent.len(), 3_200);
        // After it, a change is refused, and the same settings are not.
        let out = client(
            &mut live,
            json!({"type": "session.update", "event_id": "late",
                   "session": {"instructions": "Be long."}}),
        );
        assert_eq!(
            events(&out)[0]["error"]["code"],
            "realtime_option_unsupported"
        );
        assert_eq!(events(&out)[0]["error"]["event_id"], "late");
        let out = client(
            &mut live,
            json!({"type": "session.update", "session": {"max_output_tokens": 1000}}),
        );
        assert_eq!(kinds(&out), ["session.updated"]);
    }

    #[test]
    fn a_turn_becomes_a_response_settled_at_its_last_usage() {
        let mut live = live();
        started(&mut live);
        client(
            &mut live,
            json!({"type": "session.update",
                   "session": {"audio": {"input": {"transcription": {}}}}}),
        );
        client(
            &mut live,
            json!({"type": "input_audio_buffer.append", "audio": "AAAA"}),
        );
        upstream(&mut live, json!({"setupComplete": {}}));
        let out = upstream(
            &mut live,
            json!({"serverContent": {"inputTranscription": {"text": "what time"}}}),
        );
        assert_eq!(
            kinds(&out),
            ["conversation.item.input_audio_transcription.delta"]
        );
        let out = upstream(
            &mut live,
            json!({"serverContent": {"modelTurn": {"parts": [
                {"inlineData": {"mimeType": "audio/pcm;rate=24000", "data": "AAAA"}}]},
                "outputTranscription": {"text": "noon"}},
                "usageMetadata": {"promptTokenCount": 10, "responseTokenCount": 5}}),
        );
        assert_eq!(
            kinds(&out)[..4],
            [
                "response.created",
                "response.output_item.added",
                "response.content_part.added",
                "response.output_audio.delta"
            ]
        );
        // The last usage of the turn, which counts it all, settles it.
        let out = upstream(
            &mut live,
            json!({"serverContent": {"turnComplete": true},
                   "usageMetadata": {"promptTokenCount": 120, "responseTokenCount": 80,
                     "totalTokenCount": 200, "cachedContentTokenCount": 30,
                     "promptTokensDetails": [{"modality": "AUDIO", "tokenCount": 70},
                                             {"modality": "TEXT", "tokenCount": 50}],
                     "cacheTokensDetails": [{"modality": "AUDIO", "tokenCount": 10},
                                            {"modality": "TEXT", "tokenCount": 20}],
                     "responseTokensDetails": [{"modality": "AUDIO", "tokenCount": 60},
                                               {"modality": "TEXT", "tokenCount": 20}]}}),
        );
        let events = events(&out);
        let completed = events
            .iter()
            .find(|e| e["type"] == "conversation.item.input_audio_transcription.completed")
            .unwrap();
        assert_eq!(completed["transcript"], "what time");
        let done = events.last().unwrap();
        assert_eq!(done["type"], "response.done");
        let usage = &done["response"]["usage"];
        assert_eq!(usage["input_tokens"], 120);
        assert_eq!(usage["output_tokens"], 80);
        assert_eq!(usage["input_token_details"]["audio_tokens"], 70);
        assert_eq!(usage["input_token_details"]["cached_tokens"], 30);
        assert_eq!(
            usage["input_token_details"]["cached_tokens_details"]["audio_tokens"],
            10
        );
        assert_eq!(usage["output_token_details"]["audio_tokens"], 60);
        assert_eq!(
            done["response"]["output"][0]["content"][0]["transcript"],
            "noon"
        );
    }

    #[test]
    fn usage_maps_every_count_gemini_reports() {
        // Details over the total, tool-use prompts, thoughts, and the
        // snake_case Agent Platform's reference names.
        let usage = usage_of(&json!({"prompt_token_count": 10,
            "prompt_tokens_details": [{"modality": "AUDIO", "token_count": 30}],
            "tool_use_prompt_token_count": 5, "thoughts_token_count": 7,
            "response_token_count": 20,
            "response_tokens_details": [{"modality": "AUDIO", "token_count": 15}]}))
        .unwrap();
        assert_eq!(
            usage,
            Usage {
                input_text: 5,
                input_audio: 30,
                cached_text: 0,
                cached_audio: 0,
                output_text: 12,
                output_audio: 15,
            }
        );
        assert_eq!(usage_of(&json!({"totalTokenCount": 3})), None);
        // A cache count over what was heard is held to it.
        let cached =
            usage_of(&json!({"promptTokenCount": 4, "cachedContentTokenCount": 9})).unwrap();
        assert_eq!(cached.cached_text, 4);
    }

    #[test]
    fn text_items_wait_for_response_create_and_tool_outputs_answer_themselves() {
        let mut live = live();
        started(&mut live);
        let out = client(
            &mut live,
            json!({"type": "conversation.item.create", "item": {"type": "message",
                   "role": "user", "content": [{"type": "input_text", "text": "hi"}]}}),
        );
        assert_eq!(
            kinds(&out),
            ["conversation.item.added", "conversation.item.done"]
        );
        // The setup went; the item waits for the response.
        assert_eq!(out.upstream.len(), 1);
        upstream(&mut live, json!({"setupComplete": {}}));
        let out = client(&mut live, json!({"type": "response.create"}));
        assert_eq!(
            out.upstream,
            vec![json!({"clientContent": {"turnComplete": true,
                "turns": [{"role": "user", "parts": [{"text": "hi"}]}]}})]
        );
        // A function call ends the response; its output goes as the tool
        // response, and the model answers it without another turn.
        let out = upstream(
            &mut live,
            json!({"toolCall": {"functionCalls": [{"id": "c1", "name": "clock", "args": {"tz": "UTC"}}]}}),
        );
        let call = events(&out)
            .into_iter()
            .find(|e| e["type"] == "response.function_call_arguments.done")
            .unwrap();
        assert_eq!(call["arguments"], r#"{"tz":"UTC"}"#);
        let out = client(
            &mut live,
            json!({"type": "conversation.item.create", "item": {"type": "function_call_output",
                   "call_id": "c1", "output": "noon"}}),
        );
        assert_eq!(
            out.upstream,
            vec![json!({"toolResponse": {"functionResponses": [
                {"id": "c1", "name": "clock", "response": {"output": "noon"}}]}})]
        );
        let out = client(&mut live, json!({"type": "response.create"}));
        assert!(out.upstream.is_empty());
        // A bare response.create asks the model to speak.
        let out = client(&mut live, json!({"type": "response.create"}));
        assert_eq!(
            out.upstream,
            vec![json!({"clientContent": {"turnComplete": true}})]
        );
        // An unknown call id, and per-response instructions, are refused.
        let out = client(
            &mut live,
            json!({"type": "conversation.item.create", "item": {"type": "function_call_output",
                   "call_id": "nope", "output": "x"}}),
        );
        assert_eq!(
            events(&out)[0]["error"]["code"],
            "realtime_option_unsupported"
        );
        let out = client(
            &mut live,
            json!({"type": "response.create", "response": {"instructions": "shout"}}),
        );
        assert_eq!(
            events(&out)[0]["error"]["code"],
            "realtime_option_unsupported"
        );
    }

    #[test]
    fn turns_taken_by_hand_open_and_close_activity() {
        let mut live = live();
        started(&mut live);
        client(
            &mut live,
            json!({"type": "session.update",
                   "session": {"audio": {"input": {"turn_detection": null}}}}),
        );
        let out = client(
            &mut live,
            json!({"type": "input_audio_buffer.append", "audio": "AAAAAAAA"}),
        );
        assert_eq!(
            out.upstream[0]["setup"]["realtimeInputConfig"]["automaticActivityDetection"]["disabled"],
            true
        );
        let out = upstream(&mut live, json!({"setupComplete": {}}));
        assert_eq!(
            out.upstream[0],
            json!({"realtimeInput": {"activityStart": {}}})
        );
        let out = client(&mut live, json!({"type": "input_audio_buffer.commit"}));
        assert_eq!(
            out.upstream,
            vec![json!({"realtimeInput": {"activityEnd": {}}})]
        );
        assert_eq!(kinds(&out), ["input_audio_buffer.committed"]);
        // The model answers the turn; response.create adds nothing.
        assert!(
            client(&mut live, json!({"type": "response.create"}))
                .upstream
                .is_empty()
        );
    }

    #[test]
    fn an_interruption_ends_the_response_cancelled_once_its_usage_comes() {
        let mut live = live();
        started(&mut live);
        client(
            &mut live,
            json!({"type": "input_audio_buffer.append", "audio": "AAAA"}),
        );
        upstream(&mut live, json!({"setupComplete": {}}));
        upstream(
            &mut live,
            json!({"serverContent": {"modelTurn": {"parts": [
                {"inlineData": {"mimeType": "audio/pcm;rate=24000", "data": "AAAA"}}]}}}),
        );
        let out = upstream(&mut live, json!({"serverContent": {"interrupted": true}}));
        assert_eq!(kinds(&out), ["input_audio_buffer.speech_started"]);
        assert!(live.deadline().is_some());
        let out = upstream(
            &mut live,
            json!({"serverContent": {"turnComplete": true},
                   "usageMetadata": {"promptTokenCount": 3, "responseTokenCount": 2}}),
        );
        let done = events(&out).pop().unwrap();
        assert_eq!(done["response"]["status"], "cancelled");
        assert_eq!(done["response"]["usage"]["output_tokens"], 2);
    }

    fn speak(live: &mut Live) -> Outbox {
        upstream(
            live,
            json!({"serverContent": {"modelTurn": {"parts": [
                {"inlineData": {"mimeType": "audio/pcm;rate=24000", "data": "AAAA"}}]}}}),
        )
    }

    fn usage(prompt: u64, response: u64) -> Value {
        json!({"promptTokenCount": prompt, "responseTokenCount": response})
    }

    fn opened() -> Live {
        let mut live = live();
        started(&mut live);
        client(
            &mut live,
            json!({"type": "input_audio_buffer.append", "audio": "AAAA"}),
        );
        upstream(&mut live, json!({"setupComplete": {}}));
        live
    }

    #[test]
    fn an_interruption_after_usage_mid_turn_settles_at_the_turns_last() {
        let mut live = opened();
        speak(&mut live);
        // Usage mid-turn is not final.
        let out = upstream(&mut live, json!({"usageMetadata": usage(10, 4)}));
        assert!(out.client.is_empty());
        let out = upstream(&mut live, json!({"serverContent": {"interrupted": true}}));
        assert!(!kinds(&out).contains(&"response.done".to_owned()));
        let out = upstream(
            &mut live,
            json!({"serverContent": {"turnComplete": true}, "usageMetadata": usage(12, 6)}),
        );
        let done = events(&out).pop().unwrap();
        assert_eq!(done["response"]["status"], "cancelled");
        assert_eq!(done["response"]["usage"]["input_tokens"], 12);
        assert_eq!(done["response"]["usage"]["output_tokens"], 6);
        // The next turn starts afresh: its usage is its own.
        speak(&mut live);
        let out = upstream(
            &mut live,
            json!({"serverContent": {"turnComplete": true}, "usageMetadata": usage(20, 3)}),
        );
        let done = events(&out).pop().unwrap();
        assert_eq!(done["response"]["usage"]["total_tokens"], 23);
    }

    #[test]
    fn a_function_call_settles_at_the_turn_complete_that_follows() {
        let mut live = opened();
        let out = upstream(
            &mut live,
            json!({"toolCall": {"functionCalls": [{"id": "c1", "name": "clock", "args": {}}]}}),
        );
        assert!(!kinds(&out).contains(&"response.done".to_owned()));
        assert!(!live.responses.active());
        let out = upstream(
            &mut live,
            json!({"serverContent": {"turnComplete": true}, "usageMetadata": usage(30, 5)}),
        );
        let done = events(&out).pop().unwrap();
        assert_eq!(done["type"], "response.done");
        assert_eq!(done["response"]["usage"]["total_tokens"], 35);
    }

    #[tokio::test(start_paused = true)]
    async fn usage_after_turn_complete_is_the_turns_and_never_another_responses() {
        let mut live = opened();
        // A turn completes without usage; its usage comes just after.
        speak(&mut live);
        upstream(&mut live, json!({"serverContent": {"turnComplete": true}}));
        let out = upstream(&mut live, json!({"usageMetadata": usage(7, 3)}));
        let done = events(&out).pop().unwrap();
        assert_eq!(done["response"]["usage"]["total_tokens"], 10);
        // A function call with no turn after it: charged what Gemini had
        // reported (nothing), never unknown; the turn's usage, after the
        // grace, settles as a response of its own.
        upstream(
            &mut live,
            json!({"toolCall": {"functionCalls": [{"id": "c2", "name": "clock", "args": {}}]}}),
        );
        tokio::time::advance(ga::USAGE_GRACE).await;
        let mut out = Outbox::default();
        live.on_deadline(&mut out);
        assert_eq!(
            events(&out).pop().unwrap()["response"]["usage"]["total_tokens"],
            0
        );
        let out = upstream(
            &mut live,
            json!({"serverContent": {"turnComplete": true}, "usageMetadata": usage(40, 9)}),
        );
        assert_eq!(kinds(&out), ["response.created", "response.done"]);
        assert_eq!(events(&out)[1]["response"]["usage"]["total_tokens"], 49);
        // A turn whose usage never comes settles unknown; usage reported
        // for it late is dropped, and the next turn is charged its own.
        speak(&mut live);
        upstream(&mut live, json!({"serverContent": {"turnComplete": true}}));
        tokio::time::advance(ga::USAGE_GRACE).await;
        let mut out = Outbox::default();
        live.on_deadline(&mut out);
        assert!(events(&out).pop().unwrap()["response"]["usage"].is_null());
        let out = upstream(&mut live, json!({"usageMetadata": usage(60, 5)}));
        assert!(out.client.is_empty());
        speak(&mut live);
        let out = upstream(
            &mut live,
            json!({"serverContent": {"turnComplete": true}, "usageMetadata": usage(50, 2)}),
        );
        let done = events(&out).pop().unwrap();
        assert_eq!(done["response"]["usage"]["total_tokens"], 52);
    }

    /// A turn that calls a function and speaks its answer, the output sent
    /// at once: the call's response, then the answer's.
    fn tool_turn(live: &mut Live, call: &str, mid_turn: Option<Value>, last: Value) -> Vec<Value> {
        let mut seen = Vec::new();
        if let Some(mid_turn) = mid_turn {
            // Something said before the call, and the usage so far.
            seen.extend(events(&speak(live)));
            seen.extend(events(&upstream(live, json!({"usageMetadata": mid_turn}))));
        }
        seen.extend(events(&upstream(
            live,
            json!({"toolCall": {"functionCalls": [{"id": call, "name": "clock", "args": {}}]}}),
        )));
        client(
            live,
            json!({"type": "conversation.item.create", "item": {"type": "function_call_output",
                   "call_id": call, "output": "noon"}}),
        );
        seen.extend(events(&speak(live)));
        seen.extend(events(&upstream(
            live,
            json!({"serverContent": {"turnComplete": true}, "usageMetadata": last}),
        )));
        seen
    }

    #[tokio::test(start_paused = true)]
    async fn a_turn_across_a_function_call_is_charged_once_turn_after_turn() {
        let mut live = opened();
        for turn in 0..3_u64 {
            // Gemini reports nothing before the call: the call's response
            // is charged nothing, the answer the whole turn.
            let mut seen = tool_turn(&mut live, &format!("a{turn}"), None, usage(100 + turn, 20));
            tokio::time::advance(ga::USAGE_GRACE).await;
            let mut out = Outbox::default();
            live.on_deadline(&mut out);
            seen.extend(events(&out));
            let done: Vec<_> = seen
                .iter()
                .filter(|e| e["type"] == "response.done")
                .collect();
            assert_eq!(done.len(), 2, "turn {turn}");
            let total = |e: &Value| e["response"]["usage"]["total_tokens"].as_u64().unwrap();
            let charged: Vec<u64> = done.iter().map(|e| total(e)).collect();
            assert!(
                charged.contains(&0) && charged.contains(&(120 + turn)),
                "{charged:?}"
            );
        }
        // Gemini reports usage before the call: the call's response is
        // charged it, the answer the rest.
        let mut seen = tool_turn(&mut live, "b", Some(usage(70, 4)), usage(90, 15));
        tokio::time::advance(ga::USAGE_GRACE).await;
        let mut out = Outbox::default();
        live.on_deadline(&mut out);
        seen.extend(events(&out));
        let mut charged: Vec<(u64, u64)> = seen
            .iter()
            .filter(|e| e["type"] == "response.done")
            .map(|e| {
                let usage = &e["response"]["usage"];
                (
                    usage["input_tokens"].as_u64().unwrap(),
                    usage["output_tokens"].as_u64().unwrap(),
                )
            })
            .collect();
        charged.sort_unstable();
        assert_eq!(charged, [(20, 11), (70, 4)]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_count_below_the_charge_is_charged_whole() {
        let mut live = opened();
        // Gemini's count starts again for the answer: the answer is
        // charged its count whole, the call what was counted before it.
        let mut seen = tool_turn(&mut live, "r", Some(usage(70, 4)), usage(30, 9));
        tokio::time::advance(ga::USAGE_GRACE).await;
        let mut out = Outbox::default();
        live.on_deadline(&mut out);
        seen.extend(events(&out));
        let mut charged: Vec<u64> = seen
            .iter()
            .filter(|e| e["type"] == "response.done")
            .map(|e| e["response"]["usage"]["total_tokens"].as_u64().unwrap())
            .collect();
        charged.sort_unstable();
        assert_eq!(charged, [39, 74]);
    }

    #[test]
    fn a_response_create_after_the_turn_completed_asks_nothing() {
        let mut live = opened();
        client(
            &mut live,
            json!({"type": "conversation.item.create", "item": {"type": "message",
                   "role": "user", "content": [{"type": "input_text", "text": "hi"}]}}),
        );
        client(&mut live, json!({"type": "response.create"}));
        speak(&mut live);
        upstream(
            &mut live,
            json!({"serverContent": {"turnComplete": true}, "usageMetadata": usage(5, 5)}),
        );
        // A late (or repeated) response.create: the model answered already.
        let out = client(&mut live, json!({"type": "response.create"}));
        assert!(out.upstream.is_empty());
        // Once the user says something new, it asks again.
        upstream(
            &mut live,
            json!({"serverContent": {"inputTranscription": {"text": "and now?"}}}),
        );
        let out = client(&mut live, json!({"type": "response.create"}));
        assert_eq!(
            out.upstream,
            vec![json!({"clientContent": {"turnComplete": true}})]
        );
    }

    #[test]
    fn audio_heard_already_is_not_cleared_and_options_are_not_dropped() {
        let mut live = live();
        started(&mut live);
        client(
            &mut live,
            json!({"type": "session.update",
                   "session": {"audio": {"input": {"turn_detection": null}}}}),
        );
        // Nothing appended: an empty buffer is cleared.
        let out = client(&mut live, json!({"type": "input_audio_buffer.clear"}));
        assert_eq!(kinds(&out), ["input_audio_buffer.cleared"]);
        client(
            &mut live,
            json!({"type": "input_audio_buffer.append", "audio": "AAAAAAAA"}),
        );
        upstream(&mut live, json!({"setupComplete": {}}));
        // Heard already: refused, never acknowledged.
        let out = client(
            &mut live,
            json!({"type": "input_audio_buffer.clear", "event_id": "c1"}),
        );
        let error = &events(&out)[0];
        assert_eq!(error["error"]["code"], "realtime_option_unsupported");
        assert_eq!(error["error"]["event_id"], "c1");
        assert!(out.upstream.is_empty());
        // After a commit the buffer is empty again.
        client(&mut live, json!({"type": "input_audio_buffer.commit"}));
        let out = client(&mut live, json!({"type": "input_audio_buffer.clear"}));
        assert_eq!(kinds(&out), ["input_audio_buffer.cleared"]);
        // A response asking for less output than the session, or no tools,
        // is refused before anything is sent.
        for response in [
            json!({"max_output_tokens": 10}),
            json!({"tool_choice": "none"}),
        ] {
            let out = client(
                &mut live,
                json!({"type": "response.create", "response": response}),
            );
            assert_eq!(
                events(&out)[0]["error"]["code"],
                "realtime_option_unsupported"
            );
            assert!(out.upstream.is_empty());
        }
    }

    #[test]
    fn usage_between_turns_is_no_turns() {
        let mut live = opened();
        speak(&mut live);
        upstream(
            &mut live,
            json!({"serverContent": {"turnComplete": true}, "usageMetadata": usage(5, 5)}),
        );
        // Reported between turns: ignored, not the next turn's.
        let out = upstream(&mut live, json!({"usageMetadata": usage(500, 500)}));
        assert!(out.client.is_empty());
        speak(&mut live);
        let out = upstream(&mut live, json!({"serverContent": {"turnComplete": true}}));
        assert!(!kinds(&out).contains(&"response.done".to_owned()));
        let out = upstream(&mut live, json!({"usageMetadata": usage(8, 2)}));
        assert_eq!(
            events(&out).pop().unwrap()["response"]["usage"]["total_tokens"],
            10
        );
    }

    #[test]
    fn a_response_create_after_a_functions_output_asks_nothing_even_late() {
        let mut live = opened();
        upstream(
            &mut live,
            json!({"toolCall": {"functionCalls": [{"id": "c1", "name": "clock", "args": {}}]}}),
        );
        client(
            &mut live,
            json!({"type": "conversation.item.create", "item": {"type": "function_call_output",
                   "call_id": "c1", "output": "noon"}}),
        );
        // Gemini answers before the client's response.create arrives.
        speak(&mut live);
        let out = client(&mut live, json!({"type": "response.create"}));
        assert!(out.upstream.is_empty());
        assert!(out.client.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn a_turn_without_usage_overtaken_by_the_next_leaves_the_next_its_own() {
        let mut live = opened();
        speak(&mut live);
        upstream(&mut live, json!({"serverContent": {"turnComplete": true}}));
        // The next turn speaks within the grace.
        speak(&mut live);
        let out = upstream(
            &mut live,
            json!({"serverContent": {"turnComplete": true}, "usageMetadata": usage(30, 8)}),
        );
        assert_eq!(
            events(&out).pop().unwrap()["response"]["usage"]["total_tokens"],
            38
        );
        tokio::time::advance(ga::USAGE_GRACE).await;
        let mut out = Outbox::default();
        live.on_deadline(&mut out);
        assert!(events(&out).pop().unwrap()["response"]["usage"].is_null());
        // And later turns are charged as ever.
        speak(&mut live);
        let out = upstream(
            &mut live,
            json!({"serverContent": {"turnComplete": true}, "usageMetadata": usage(40, 2)}),
        );
        assert_eq!(
            events(&out).pop().unwrap()["response"]["usage"]["total_tokens"],
            42
        );
    }

    #[test]
    fn audio_sent_while_the_setup_waits_is_bounded() {
        let mut live = live();
        started(&mut live);
        let audio = base64::engine::general_purpose::STANDARD.encode(vec![0_u8; 600_000]);
        let mut failed = false;
        for _ in 0..8 {
            let out = client(
                &mut live,
                json!({"type": "input_audio_buffer.append", "audio": audio}),
            );
            if let Some(failure) = out.failure {
                assert_eq!(failure.category(), ProviderErrorCategory::Timeout);
                failed = true;
                break;
            }
        }
        assert!(failed);
    }

    #[test]
    fn what_gemini_cannot_do_is_refused_before_anything_is_sent() {
        let mut live = live();
        for session in [
            json!({"output_modalities": ["text"]}),
            json!({"audio": {"input": {"format": {"type": "audio/pcmu"}}}}),
            json!({"audio": {"output": {"voice": "nobody"}}}),
        ] {
            let out = client(
                &mut live,
                json!({"type": "session.update", "session": session}),
            );
            assert_eq!(
                events(&out)[0]["error"]["code"],
                "realtime_option_unsupported"
            );
            assert!(out.upstream.is_empty());
        }
        let out = client(&mut live, json!({"type": "conversation.item.truncate"}));
        assert_eq!(
            events(&out)[0]["error"]["code"],
            "realtime_option_unsupported"
        );
        let out = client(
            &mut live,
            json!({"type": "input_audio_buffer.append", "audio": "not base64!"}),
        );
        assert_eq!(events(&out)[0]["error"]["code"], "realtime_event_invalid");
        // No cap, no setup: the session ends rather than run uncapped.
        let out = client(
            &mut live,
            json!({"type": "input_audio_buffer.append", "audio": "AAAA"}),
        );
        assert!(out.upstream.is_empty());
        assert!(out.failure.is_some());
    }

    #[tokio::test(start_paused = true)]
    async fn a_setup_never_accepted_ends_the_session() {
        let mut live = live();
        started(&mut live);
        client(
            &mut live,
            json!({"type": "input_audio_buffer.append", "audio": "AAAA"}),
        );
        tokio::time::advance(SETUP_TIMEOUT).await;
        let mut out = Outbox::default();
        live.on_deadline(&mut out);
        assert_eq!(
            out.failure.unwrap().category(),
            ProviderErrorCategory::Timeout
        );
    }

    #[test]
    fn other_output_rates_are_made_24_khz() {
        assert_eq!(pcm_rate("audio/pcm;rate=16000"), Some(16_000));
        assert_eq!(pcm_rate("audio/pcm"), None);
        let mut live = live();
        started(&mut live);
        client(
            &mut live,
            json!({"type": "input_audio_buffer.append", "audio": "AAAA"}),
        );
        upstream(&mut live, json!({"setupComplete": {}}));
        let audio = base64::engine::general_purpose::STANDARD.encode([0_u8; 3_200]);
        let out = upstream(
            &mut live,
            json!({"serverContent": {"modelTurn": {"parts": [
                {"inlineData": {"mimeType": "audio/pcm;rate=16000", "data": audio}}]}}}),
        );
        let delta = events(&out)
            .into_iter()
            .find(|e| e["type"] == "response.output_audio.delta")
            .unwrap();
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(delta["delta"].as_str().unwrap())
            .unwrap();
        assert_eq!(bytes.len(), 4_798);
    }
}
