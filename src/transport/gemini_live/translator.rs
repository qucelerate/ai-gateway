//! Gemini Live's client protocol (`BidiGenerateContent`) translated to and
//! from the OpenAI Realtime events a session speaks (D-039): GA, or the
//! beta dialect an Azure OpenAI preview deployment speaks.
//!
//! The inverse of the provider-side translator (`provider::gemini::live`):
//! there the gateway is Gemini's client, here it is the client's Gemini.
//! Pure state and no I/O, so both directions are tested on their own; the
//! transport runs it between the client's socket and the session.
//!
//! - **Setup.** The client's first message, `setup`, becomes one
//!   `session.update`. Its `setupComplete` is answered when the session
//!   confirms that update: the session sends one of its own first (the
//!   route's output cap), so the second `session.updated` is the client's.
//! - **Audio.** Gemini Live hears PCM16 at 16 kHz (any rate the client's
//!   `audio/pcm;rate=` names is taken) and speaks at 24 kHz; the session
//!   hears and speaks 24 kHz. Input is resampled to 24 kHz and split into
//!   appends the session takes; output passes as it is.
//! - **Responses.** A client asking for an answer while one is under way
//!   (text, a complete turn) interrupts it, as Gemini does: the response is
//!   cancelled and the next asked for once it is done, so the session never
//!   sees two at once.
//! - **Refusals.** What Gemini Live can ask that has no equivalent on the
//!   session (sampling options, session resumption, context compression,
//!   images and video, non-function tools) closes the socket with 1007 and a
//!   reason naming the field, as Google's own refusals do: never dropped.
//!   An `error` event from the session or its provider closes it too, the
//!   gateway's code first in the reason, since the SDK surfaces nothing
//!   else.

use std::collections::VecDeque;

use base64::Engine as _;
use serde_json::{Map, Value, json};
use tokio::time::Instant;

use crate::{
    domain::{
        gemini_api::{self, Invalid},
        realtime::{Dialect, codes},
    },
    provider::realtime::pcm::Resampler,
};

/// The rate the session hears and speaks.
const SESSION_RATE: u32 = 24_000;
/// The rate Gemini Live's input audio is, when its type names none.
const DEFAULT_INPUT_RATE: u32 = 16_000;
/// The most 24 kHz audio one append carries (8 s), so its event stays well
/// under the session's 1 MiB bound once in base64.
const MAX_APPEND_BYTES: usize = 384 * 1024;
/// Less than this much audio (100 ms at 24 kHz) is not committed: OpenAI
/// refuses a commit that short.
const MIN_COMMIT_BYTES: usize = 4_800;
/// [`MIN_COMMIT_BYTES`]' length, 100 ms, as the client's audio measures it.
const MIN_COMMIT_MICROS: u64 = 100_000;
/// Function calls awaiting their responses, at most; the oldest is
/// forgotten.
const MAX_CALLS: usize = 64;
/// Input transcriptions sent in pieces, remembered so their completion is
/// not sent again.
const MAX_TRANSCRIBED_ITEMS: usize = 16;
/// The model that transcribes the user's speech where the client asks
/// (`inputAudioTranscription`), as Voice mode asks.
const TRANSCRIPTION_MODEL: &str = "whisper-1";
/// How long the session may take to confirm the setup.
pub(crate) const SETUP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

/// The event ids the translator's own events carry, so the errors they
/// cause are known.
const SETUP_EVENT: &str = "gemini_live_setup";
const CREATE_EVENT: &str = "gemini_live_create";
const CANCEL_EVENT: &str = "gemini_live_cancel";

/// Close codes, as Google's Live service uses them: 1000 a normal end,
/// 1007 an argument it cannot take, 1008 a refusal by policy (a budget, a
/// limit, a credential), 1011 a failure.
pub(crate) const CLOSE_NORMAL: u16 = 1000;
pub(crate) const CLOSE_INVALID: u16 = 1007;
pub(crate) const CLOSE_POLICY: u16 = 1008;
pub(crate) const CLOSE_ERROR: u16 = 1011;

/// The longest close reason a WebSocket carries, in bytes.
const MAX_REASON_BYTES: usize = 123;

/// The problem code a refusal of a Gemini Live message names, as the
/// Gemini API's HTTP refusals do.
const UNSUPPORTED: &str = "gemini_request_unsupported";

/// A close of the client's socket: its code and reason.
pub(crate) type Close = (u16, String);

/// `reason` cut to what a close frame carries, on a character boundary.
pub(crate) fn close_reason(reason: &str) -> String {
    if reason.len() <= MAX_REASON_BYTES {
        return reason.to_owned();
    }
    let mut end = MAX_REASON_BYTES;
    while !reason.is_char_boundary(end) {
        end -= 1;
    }
    reason[..end].to_owned()
}

/// A refusal of what the client asked: 1007 and the reason.
fn refused(message: &str) -> Close {
    (
        CLOSE_INVALID,
        close_reason(&format!("{UNSUPPORTED}: {message}")),
    )
}

/// What translating one message or event makes.
#[derive(Debug, Default)]
pub(crate) struct Out {
    /// Events for the session (OpenAI Realtime client events).
    pub session: Vec<String>,
    /// Messages for the client (Gemini Live server messages).
    pub client: Vec<Value>,
    /// The client's socket closes, after `client`, with this code and
    /// reason; nothing more is translated.
    pub close: Option<Close>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Modality {
    Audio,
    Text,
}

/// What the client's `setup` asked for.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Settings {
    modality: Modality,
    instructions: Option<String>,
    voice: Option<String>,
    max_output_tokens: Option<u64>,
    /// Function tools, as the session's events carry them.
    tools: Vec<Value>,
    /// The client marks each turn (`activityStart`, `activityEnd`).
    manual: bool,
    silence_ms: Option<u64>,
    prefix_padding_ms: Option<u64>,
    /// The user's speech interrupts the model.
    interrupt: bool,
    input_transcription: bool,
    output_transcription: bool,
}

/// `map[name]`, removed, in Gemini's camelCase or the snake_case Google's
/// Python SDK and protobuf JSON also take.
fn take(map: &mut Map<String, Value>, name: &str) -> Option<Value> {
    map.remove(name).or_else(|| map.remove(&snake(name)))
}

fn snake(name: &str) -> String {
    let mut snake = String::with_capacity(name.len() + 4);
    for c in name.chars() {
        if c.is_ascii_uppercase() {
            snake.push('_');
            snake.push(c.to_ascii_lowercase());
        } else {
            snake.push(c);
        }
    }
    snake
}

/// The first key left in `map`, named in a refusal.
fn leftover(map: &Map<String, Value>, at: &str) -> Result<(), Close> {
    match map.keys().next() {
        Some(key) => Err(refused(&format!(
            "{at}.{key} is not supported by the gateway"
        ))),
        None => Ok(()),
    }
}

fn object(value: Value, at: &str) -> Result<Map<String, Value>, Close> {
    match value {
        Value::Object(map) => Ok(map),
        _ => Err(refused(&format!("{at} must be an object"))),
    }
}

fn from_invalid(Invalid(message): Invalid) -> Close {
    refused(&message)
}

/// The client's first message, `setup`: the alias its `model` names and
/// the settings it asks for, or why it is refused.
pub(crate) fn parse_setup(text: &str) -> Result<(String, Settings), Close> {
    let Ok(Value::Object(mut message)) = serde_json::from_str::<Value>(text) else {
        return Err(refused(
            "the first message must be a JSON object with setup",
        ));
    };
    let Some(setup) = take(&mut message, "setup") else {
        return Err(refused("the first message must be setup"));
    };
    leftover(&message, "message")?;
    let mut setup = object(setup, "setup")?;
    let alias = match take(&mut setup, "model") {
        Some(Value::String(model)) => gemini_api::model_name(&model).to_owned(),
        _ => return Err(refused("setup.model must name a model alias")),
    };
    let mut settings = Settings {
        modality: Modality::Audio,
        instructions: None,
        voice: None,
        max_output_tokens: None,
        tools: Vec::new(),
        manual: false,
        silence_ms: None,
        prefix_padding_ms: None,
        interrupt: true,
        input_transcription: false,
        output_transcription: false,
    };
    if let Some(generation) = take(&mut setup, "generationConfig") {
        generation_config(object(generation, "setup.generationConfig")?, &mut settings)?;
    }
    if let Some(system) = take(&mut setup, "systemInstruction") {
        let text = gemini_api::system_text(system).map_err(from_invalid)?;
        settings.instructions = (!text.is_empty()).then_some(text);
    }
    if let Some(tools) = take(&mut setup, "tools") {
        settings.tools = gemini_api::tools(tools)
            .map_err(from_invalid)?
            .into_iter()
            .map(|tool| {
                let mut function = json!({"type": "function", "name": tool.function.name});
                if let Some(description) = tool.function.description {
                    function["description"] = json!(description);
                }
                function["parameters"] = tool
                    .function
                    .parameters
                    .unwrap_or_else(|| json!({"type": "object", "properties": {}}));
                function
            })
            .collect();
    }
    if let Some(input) = take(&mut setup, "realtimeInputConfig") {
        input_config(object(input, "setup.realtimeInputConfig")?, &mut settings)?;
    }
    for (name, flag) in [
        ("inputAudioTranscription", &mut settings.input_transcription),
        (
            "outputAudioTranscription",
            &mut settings.output_transcription,
        ),
    ] {
        match take(&mut setup, name) {
            None | Some(Value::Null) => {}
            Some(Value::Object(config)) => {
                leftover(&config, &format!("setup.{name}"))?;
                *flag = true;
            }
            Some(_) => return Err(refused(&format!("setup.{name} must be an object"))),
        }
    }
    // Session resumption, context window compression, proactivity and the
    // rest have no equivalent on a session.
    leftover(&setup, "setup")?;
    Ok((alias, settings))
}

fn generation_config(mut config: Map<String, Value>, settings: &mut Settings) -> Result<(), Close> {
    match take(&mut config, "responseModalities") {
        None | Some(Value::Null) => {}
        Some(Value::Array(modalities)) => {
            let names: Vec<String> = modalities
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_ascii_uppercase)
                .collect();
            settings.modality = match names.as_slice() {
                [] => Modality::Audio,
                [one] if one == "AUDIO" => Modality::Audio,
                [one] if one == "TEXT" => Modality::Text,
                _ => {
                    return Err(refused(
                        "generationConfig.responseModalities must be AUDIO or TEXT, one of them",
                    ));
                }
            };
        }
        Some(_) => {
            return Err(refused(
                "generationConfig.responseModalities must be a list",
            ));
        }
    }
    match take(&mut config, "maxOutputTokens") {
        None | Some(Value::Null) => {}
        Some(value) => match value.as_u64() {
            Some(tokens) if tokens > 0 => settings.max_output_tokens = Some(tokens),
            _ => {
                return Err(refused(
                    "generationConfig.maxOutputTokens must be a positive number",
                ));
            }
        },
    }
    if let Some(speech) = take(&mut config, "speechConfig") {
        let mut speech = object(speech, "generationConfig.speechConfig")?;
        if let Some(voice) = take(&mut speech, "voiceConfig") {
            let mut voice = object(voice, "speechConfig.voiceConfig")?;
            if let Some(prebuilt) = take(&mut voice, "prebuiltVoiceConfig") {
                let mut prebuilt = object(prebuilt, "voiceConfig.prebuiltVoiceConfig")?;
                match take(&mut prebuilt, "voiceName") {
                    Some(Value::String(name)) if !name.is_empty() => settings.voice = Some(name),
                    None | Some(Value::Null) => {}
                    Some(_) => {
                        return Err(refused("prebuiltVoiceConfig.voiceName must be text"));
                    }
                }
                leftover(&prebuilt, "prebuiltVoiceConfig")?;
            }
            leftover(&voice, "speechConfig.voiceConfig")?;
        }
        // A language, several speakers: no equivalent on a session.
        leftover(&speech, "generationConfig.speechConfig")?;
    }
    // Sampling options, thinking, affective dialog, media resolution: a
    // realtime session sets none of them.
    leftover(&config, "generationConfig")
}

fn input_config(mut config: Map<String, Value>, settings: &mut Settings) -> Result<(), Close> {
    if let Some(detection) = take(&mut config, "automaticActivityDetection") {
        let mut detection = object(detection, "realtimeInputConfig.automaticActivityDetection")?;
        match take(&mut detection, "disabled") {
            None | Some(Value::Null) => {}
            Some(Value::Bool(disabled)) => settings.manual = disabled,
            Some(_) => {
                return Err(refused(
                    "automaticActivityDetection.disabled must be true or false",
                ));
            }
        }
        for (name, slot) in [
            ("silenceDurationMs", &mut settings.silence_ms),
            ("prefixPaddingMs", &mut settings.prefix_padding_ms),
        ] {
            match take(&mut detection, name) {
                None | Some(Value::Null) => {}
                Some(value) => match value.as_u64() {
                    Some(ms) => *slot = Some(ms),
                    None => {
                        return Err(refused(&format!(
                            "automaticActivityDetection.{name} must be a number of milliseconds"
                        )));
                    }
                },
            }
        }
        // Start and end of speech sensitivities have no equivalent.
        leftover(&detection, "realtimeInputConfig.automaticActivityDetection")?;
    }
    match take(&mut config, "activityHandling") {
        None | Some(Value::Null) => {}
        Some(Value::String(handling)) => match handling.as_str() {
            "ACTIVITY_HANDLING_UNSPECIFIED" | "START_OF_ACTIVITY_INTERRUPTS" => {
                settings.interrupt = true;
            }
            "NO_INTERRUPTION" => settings.interrupt = false,
            _ => {
                return Err(refused(&format!(
                    "realtimeInputConfig.activityHandling {handling} is not supported by the gateway"
                )));
            }
        },
        Some(_) => return Err(refused("realtimeInputConfig.activityHandling must be text")),
    }
    // Turn coverage: the session hears the whole stream.
    leftover(&config, "realtimeInputConfig")
}

/// One Live session's translation, from the setup on.
pub(crate) struct LiveClient {
    dialect: Dialect,
    settings: Settings,
    /// `session.updated`s still to come before the setup is complete: the
    /// session's own (its output cap) and the client's.
    updates_left: u8,
    /// When the setup must be complete by; `None` once it is.
    setup_by: Option<Instant>,
    /// The client's audio made 24 kHz; `None` until audio comes.
    input: Option<Resampler>,
    /// A `response.create` went to the session and its response has not
    /// started.
    requested: bool,
    /// A response is under way.
    responding: bool,
    /// The response under way was cancelled by the translator.
    cancelled: bool,
    /// The response asked for before it started is cancelled as it starts.
    cancel_on_start: bool,
    /// A response is asked for once the one under way is done.
    create_pending: bool,
    /// The client was told the response under way was interrupted.
    interrupted: bool,
    /// The calls the response under way made, as Gemini's `functionCalls`.
    calls: Vec<Value>,
    /// Function calls awaiting their responses, by id.
    open_calls: VecDeque<String>,
    /// 24 kHz audio bytes appended since the last commit.
    appended: usize,
    /// How much of the client's audio (at its own rate) those bytes came
    /// from, in microseconds: the resampler holds back a sample or two, so
    /// a turn as long as the session's minimum may come out just short.
    heard_micros: u64,
    /// The session heard speech start and not yet end.
    speaking: bool,
    /// Input transcriptions sent in pieces.
    transcribed: VecDeque<String>,
    closed: bool,
}

impl LiveClient {
    pub(crate) fn new(settings: Settings, dialect: Dialect) -> Self {
        Self {
            dialect,
            settings,
            updates_left: 2,
            setup_by: None,
            input: None,
            requested: false,
            responding: false,
            cancelled: false,
            cancel_on_start: false,
            create_pending: false,
            interrupted: false,
            calls: Vec::new(),
            open_calls: VecDeque::new(),
            appended: 0,
            heard_micros: 0,
            speaking: false,
            transcribed: VecDeque::new(),
            closed: false,
        }
    }

    /// The session's first event, the setup's `session.update`.
    pub(crate) fn start(&mut self, out: &mut Out) {
        self.setup_by = Some(Instant::now() + SETUP_TIMEOUT);
        out.session.push(self.session_update().to_string());
    }

    /// When the setup must be complete by, while it is not.
    pub(crate) fn setup_deadline(&self) -> Option<Instant> {
        self.setup_by
    }

    /// The setup was not confirmed in time.
    pub(crate) fn setup_timed_out(&mut self, out: &mut Out) {
        self.setup_by = None;
        self.close(
            out,
            (
                CLOSE_ERROR,
                "provider_failure: the session was not set up in time".to_owned(),
            ),
        );
    }

    fn close(&mut self, out: &mut Out, close: Close) {
        if !self.closed {
            self.closed = true;
            out.close = Some(close);
        }
    }

    fn session_update(&self) -> Value {
        let settings = &self.settings;
        let turn_detection = if settings.manual {
            Value::Null
        } else {
            let mut detection = json!({"type": "server_vad", "create_response": true,
                                       "interrupt_response": settings.interrupt});
            if let Some(ms) = settings.silence_ms {
                detection["silence_duration_ms"] = json!(ms);
            }
            if let Some(ms) = settings.prefix_padding_ms {
                detection["prefix_padding_ms"] = json!(ms);
            }
            detection
        };
        let mut session = Map::new();
        match self.dialect {
            Dialect::Ga => {
                let format = json!({"type": "audio/pcm", "rate": SESSION_RATE});
                session.insert("type".into(), json!("realtime"));
                session.insert(
                    "output_modalities".into(),
                    match settings.modality {
                        Modality::Audio => json!(["audio"]),
                        Modality::Text => json!(["text"]),
                    },
                );
                let mut input = json!({"format": format, "turn_detection": turn_detection});
                if settings.input_transcription {
                    input["transcription"] = json!({"model": TRANSCRIPTION_MODEL});
                }
                let mut output = json!({"format": format});
                if let Some(voice) = &settings.voice {
                    output["voice"] = json!(voice);
                }
                session.insert("audio".into(), json!({"input": input, "output": output}));
                if let Some(tokens) = settings.max_output_tokens {
                    session.insert("max_output_tokens".into(), json!(tokens));
                }
            }
            Dialect::Beta => {
                session.insert(
                    "modalities".into(),
                    match settings.modality {
                        Modality::Audio => json!(["audio", "text"]),
                        Modality::Text => json!(["text"]),
                    },
                );
                session.insert("input_audio_format".into(), json!("pcm16"));
                session.insert("output_audio_format".into(), json!("pcm16"));
                session.insert("turn_detection".into(), turn_detection);
                if settings.input_transcription {
                    session.insert(
                        "input_audio_transcription".into(),
                        json!({"model": TRANSCRIPTION_MODEL}),
                    );
                }
                if let Some(voice) = &settings.voice {
                    session.insert("voice".into(), json!(voice));
                }
                if let Some(tokens) = settings.max_output_tokens {
                    session.insert("max_response_output_tokens".into(), json!(tokens));
                }
            }
        }
        if let Some(instructions) = &settings.instructions {
            session.insert("instructions".into(), json!(instructions));
        }
        if !settings.tools.is_empty() {
            session.insert("tools".into(), json!(settings.tools));
        }
        json!({"type": "session.update", "event_id": SETUP_EVENT, "session": session})
    }

    // ---- Client to session ----

    /// A message from the client.
    pub(crate) fn client_message(&mut self, text: &str, out: &mut Out) {
        if self.closed {
            return;
        }
        if let Err(close) = self.read_client(text, out) {
            self.close(out, close);
        }
    }

    fn read_client(&mut self, text: &str, out: &mut Out) -> Result<(), Close> {
        let Ok(Value::Object(mut message)) = serde_json::from_str::<Value>(text) else {
            return Err(refused("a message must be a JSON object"));
        };
        if take(&mut message, "setup").is_some() {
            return Err(refused("setup is sent once, as the first message"));
        }
        if let Some(input) = take(&mut message, "realtimeInput") {
            self.realtime_input(object(input, "realtimeInput")?, out)?;
        }
        if let Some(content) = take(&mut message, "clientContent") {
            self.client_content(object(content, "clientContent")?, out)?;
        }
        if let Some(response) = take(&mut message, "toolResponse") {
            self.tool_response(object(response, "toolResponse")?, out)?;
        }
        leftover(&message, "message")
    }

    fn realtime_input(
        &mut self,
        mut input: Map<String, Value>,
        out: &mut Out,
    ) -> Result<(), Close> {
        let start = take(&mut input, "activityStart");
        let audio = take(&mut input, "audio");
        let chunks = take(&mut input, "mediaChunks");
        let text = take(&mut input, "text");
        let end = take(&mut input, "activityEnd");
        let stream_end = take(&mut input, "audioStreamEnd");
        if input.contains_key("video") {
            return Err(refused(
                "realtimeInput.video is not supported: the gateway's sessions hear audio and read text only",
            ));
        }
        leftover(&input, "realtimeInput")?;
        if (start.is_some() || end.is_some()) && !self.settings.manual {
            return Err(refused(
                "realtimeInput.activityStart and activityEnd need automaticActivityDetection.disabled",
            ));
        }
        if start.is_some() && self.settings.interrupt {
            self.interrupt(out);
        }
        if let Some(audio) = audio {
            self.audio(audio, "realtimeInput.audio", out)?;
        }
        match chunks {
            None | Some(Value::Null) => {}
            Some(Value::Array(chunks)) => {
                for chunk in chunks {
                    self.audio(chunk, "realtimeInput.mediaChunks", out)?;
                }
            }
            Some(_) => return Err(refused("realtimeInput.mediaChunks must be a list")),
        }
        match text {
            None | Some(Value::Null) => {}
            Some(Value::String(text)) => {
                out.session.push(self.user_text(&text).to_string());
                self.want_response(self.settings.interrupt, out);
            }
            Some(_) => return Err(refused("realtimeInput.text must be text")),
        }
        if end.is_some() {
            self.commit(out);
        }
        if matches!(stream_end, Some(Value::Bool(true))) && !self.settings.manual && self.speaking {
            // The microphone went off mid-speech: the turn ends here.
            self.commit(out);
        }
        Ok(())
    }

    /// A blob of the client's audio, appended at 24 kHz.
    fn audio(&mut self, blob: Value, at: &str, out: &mut Out) -> Result<(), Close> {
        let mut blob = object(blob, at)?;
        let mime = match take(&mut blob, "mimeType") {
            Some(Value::String(mime)) => mime,
            _ => {
                return Err(refused(&format!(
                    "{at}.mimeType must name the audio's type"
                )));
            }
        };
        if !mime.trim().to_ascii_lowercase().starts_with("audio/pcm") {
            return Err(refused(&format!(
                "{at} takes PCM16 audio (audio/pcm;rate=16000) only, not {mime}"
            )));
        }
        let rate = pcm_rate(&mime).unwrap_or(DEFAULT_INPUT_RATE);
        let Some(Value::String(data)) = take(&mut blob, "data") else {
            return Err(refused(&format!("{at}.data must be base64 audio")));
        };
        let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(data.as_bytes()) else {
            return Err(refused(&format!("{at}.data must be base64 audio")));
        };
        let samples = u64::try_from(bytes.len() / 2).unwrap_or(u64::MAX);
        self.heard_micros = self
            .heard_micros
            .saturating_add(samples.saturating_mul(1_000_000) / u64::from(rate.max(1)));
        let audio = if rate == SESSION_RATE {
            bytes
        } else {
            let resampler = match &mut self.input {
                Some(resampler) if resampler.source_rate() == rate => resampler,
                _ => match Resampler::new(rate, SESSION_RATE) {
                    Some(resampler) => self.input.insert(resampler),
                    None => {
                        return Err(refused(&format!(
                            "{at} must be 8 to 192 kHz audio, not {rate} Hz"
                        )));
                    }
                },
            };
            resampler.push(&bytes)
        };
        self.appended = self.appended.saturating_add(audio.len());
        for piece in audio.chunks(MAX_APPEND_BYTES) {
            out.session.push(
                json!({"type": "input_audio_buffer.append",
                       "audio": base64::engine::general_purpose::STANDARD.encode(piece)})
                .to_string(),
            );
        }
        Ok(())
    }

    /// The user's turn ends: its audio is committed and answered.
    fn commit(&mut self, out: &mut Out) {
        self.speaking = false;
        if self.appended < MIN_COMMIT_BYTES {
            if self.heard_micros < MIN_COMMIT_MICROS {
                // Too little to commit (OpenAI refuses it): it stays in the
                // buffer for the next turn.
                return;
            }
            // Long enough as the client sent it, short by what the
            // resampler holds back: made up with silence.
            let silence = vec![0_u8; MIN_COMMIT_BYTES - self.appended];
            out.session.push(
                json!({"type": "input_audio_buffer.append",
                       "audio": base64::engine::general_purpose::STANDARD.encode(silence)})
                .to_string(),
            );
        }
        self.appended = 0;
        self.heard_micros = 0;
        out.session
            .push(json!({"type": "input_audio_buffer.commit"}).to_string());
        self.want_response(false, out);
    }

    fn user_text(&self, text: &str) -> Value {
        json!({"type": "conversation.item.create", "item": {
            "type": "message", "role": "user",
            "content": [{"type": "input_text", "text": text}]}})
    }

    fn client_content(
        &mut self,
        mut content: Map<String, Value>,
        out: &mut Out,
    ) -> Result<(), Close> {
        let turns = take(&mut content, "turns");
        let complete = match take(&mut content, "turnComplete") {
            None | Some(Value::Null) => false,
            Some(Value::Bool(complete)) => complete,
            Some(_) => return Err(refused("clientContent.turnComplete must be true or false")),
        };
        leftover(&content, "clientContent")?;
        let mut items = Vec::new();
        match turns {
            None | Some(Value::Null) => {}
            Some(Value::Array(turns)) => {
                for turn in turns {
                    items.push(self.turn_item(object(turn, "clientContent.turns")?)?);
                }
            }
            Some(_) => return Err(refused("clientContent.turns must be a list")),
        }
        out.session
            .extend(items.into_iter().map(|item| item.to_string()));
        if complete {
            self.want_response(self.settings.interrupt, out);
        }
        Ok(())
    }

    fn turn_item(&self, mut turn: Map<String, Value>) -> Result<Value, Close> {
        let (role, kind) = match take(&mut turn, "role") {
            None | Some(Value::Null) => ("user", "input_text"),
            Some(Value::String(role)) if role == "user" => ("user", "input_text"),
            Some(Value::String(role)) if role == "model" => (
                "assistant",
                match self.dialect {
                    Dialect::Ga => "output_text",
                    Dialect::Beta => "text",
                },
            ),
            Some(_) => return Err(refused("clientContent.turns.role must be user or model")),
        };
        let parts = match take(&mut turn, "parts") {
            Some(Value::Array(parts)) => parts,
            _ => return Err(refused("clientContent.turns.parts must be a list")),
        };
        leftover(&turn, "clientContent.turns")?;
        let mut content = Vec::new();
        for part in parts {
            let mut part = object(part, "clientContent.turns.parts")?;
            match take(&mut part, "text") {
                Some(Value::String(text)) => content.push(json!({"type": kind, "text": text})),
                Some(_) => return Err(refused("clientContent.turns.parts.text must be text")),
                None => {}
            }
            if let Some(key) = part.keys().next() {
                return Err(refused(&format!(
                    "clientContent.turns.parts.{key} is not supported: turns carry text; send audio with realtimeInput"
                )));
            }
        }
        if content.is_empty() {
            return Err(refused("a clientContent turn needs a text part"));
        }
        Ok(json!({"type": "conversation.item.create", "item": {
            "type": "message", "role": role, "content": content}}))
    }

    fn tool_response(
        &mut self,
        mut response: Map<String, Value>,
        out: &mut Out,
    ) -> Result<(), Close> {
        let responses = match take(&mut response, "functionResponses") {
            Some(Value::Array(responses)) if !responses.is_empty() => responses,
            _ => return Err(refused("toolResponse.functionResponses must be a list")),
        };
        leftover(&response, "toolResponse")?;
        let mut items = Vec::new();
        let mut answered = Vec::new();
        for answer in responses {
            let mut answer = object(answer, "toolResponse.functionResponses")?;
            let Some(Value::String(id)) = take(&mut answer, "id") else {
                return Err(refused(
                    "a functionResponse needs the id of the functionCall it answers",
                ));
            };
            if !self.open_calls.contains(&id) || answered.contains(&id) {
                return Err(refused(&format!(
                    "no functionCall with id {id} waits for its response"
                )));
            }
            take(&mut answer, "name");
            let output = match take(&mut answer, "response") {
                None | Some(Value::Null) => "{}".to_owned(),
                Some(value) => value.to_string(),
            };
            // Non-blocking calls' scheduling: the gateway's are blocking.
            leftover(&answer, "functionResponses")?;
            items.push(json!({"type": "conversation.item.create", "item": {
                "type": "function_call_output", "call_id": id, "output": output}}));
            answered.push(id);
        }
        self.open_calls.retain(|id| !answered.contains(id));
        out.session
            .extend(items.into_iter().map(|item| item.to_string()));
        // The model answers once every blocking call it made is answered.
        if self.open_calls.is_empty() {
            self.want_response(false, out);
        }
        Ok(())
    }

    /// The model's answer under way, if any, stops: the user spoke or wrote.
    fn interrupt(&mut self, out: &mut Out) {
        if self.responding {
            if !self.cancelled {
                self.cancelled = true;
                out.session
                    .push(json!({"type": "response.cancel", "event_id": CANCEL_EVENT}).to_string());
            }
        } else if self.requested {
            self.cancel_on_start = true;
        }
    }

    /// Asks for a response: now, or once the one under way (interrupted
    /// first when `interrupt`) is done.
    fn want_response(&mut self, interrupt: bool, out: &mut Out) {
        if self.responding || self.requested {
            if interrupt {
                self.interrupt(out);
            }
            self.create_pending = true;
            return;
        }
        self.request(out);
    }

    fn request(&mut self, out: &mut Out) {
        self.requested = true;
        let mut create = json!({"type": "response.create", "event_id": CREATE_EVENT});
        // The session caps a response that names no limit at the route's,
        // not the session's: the client's limit goes with each one.
        if let Some(tokens) = self.settings.max_output_tokens {
            create["response"] = json!({"max_output_tokens": tokens});
        }
        out.session.push(create.to_string());
    }

    // ---- Session to client ----

    /// An event from the session.
    pub(crate) fn session_event(&mut self, text: &str, out: &mut Out) {
        if self.closed {
            return;
        }
        let Ok(Value::Object(event)) = serde_json::from_str::<Value>(text) else {
            return;
        };
        let str_of = |name: &str| event.get(name).and_then(Value::as_str);
        match str_of("type").unwrap_or("") {
            "session.updated" => {
                if self.updates_left > 0 {
                    self.updates_left -= 1;
                    if self.updates_left == 0 {
                        self.setup_by = None;
                        out.client.push(json!({"setupComplete": {}}));
                    }
                }
            }
            "error" => self.error(&event, out),
            "response.created" => {
                self.requested = false;
                self.responding = true;
                self.cancelled = false;
                self.interrupted = false;
                self.calls.clear();
                if std::mem::take(&mut self.cancel_on_start) {
                    self.interrupt(out);
                }
            }
            "response.output_audio.delta" | "response.audio.delta" => {
                if let Some(delta) = str_of("delta").filter(|delta| !delta.is_empty()) {
                    out.client
                        .push(json!({"serverContent": {"modelTurn": {"parts": [
                        {"inlineData": {"mimeType": format!("audio/pcm;rate={SESSION_RATE}"),
                                        "data": delta}}]}}}));
                }
            }
            "response.output_text.delta" | "response.text.delta" => {
                if let Some(delta) = str_of("delta").filter(|delta| !delta.is_empty()) {
                    out.client.push(
                        json!({"serverContent": {"modelTurn": {"parts": [{"text": delta}]}}}),
                    );
                }
            }
            "response.output_audio_transcript.delta" | "response.audio_transcript.delta" => {
                if let Some(delta) = str_of("delta").filter(|delta| !delta.is_empty()) {
                    if self.settings.output_transcription {
                        out.client.push(
                            json!({"serverContent": {"outputTranscription": {"text": delta}}}),
                        );
                    }
                }
            }
            "conversation.item.input_audio_transcription.delta" => {
                if let Some(delta) = str_of("delta").filter(|delta| !delta.is_empty()) {
                    if self.settings.input_transcription {
                        let item = str_of("item_id").unwrap_or("").to_owned();
                        if !self.transcribed.contains(&item) {
                            if self.transcribed.len() >= MAX_TRANSCRIBED_ITEMS {
                                self.transcribed.pop_front();
                            }
                            self.transcribed.push_back(item);
                        }
                        out.client.push(
                            json!({"serverContent": {"inputTranscription": {"text": delta}}}),
                        );
                    }
                }
            }
            "conversation.item.input_audio_transcription.completed" => {
                let item = str_of("item_id").unwrap_or("");
                let sent = self.transcribed.iter().position(|seen| seen == item);
                if let Some(position) = sent {
                    self.transcribed.remove(position);
                } else if self.settings.input_transcription {
                    if let Some(text) = str_of("transcript").filter(|text| !text.is_empty()) {
                        out.client
                            .push(json!({"serverContent": {"inputTranscription": {"text": text}}}));
                    }
                }
            }
            "input_audio_buffer.speech_started" => {
                self.speaking = true;
                if self.responding && self.settings.interrupt && !self.interrupted {
                    self.interrupted = true;
                    out.client
                        .push(json!({"serverContent": {"interrupted": true}}));
                }
            }
            "input_audio_buffer.speech_stopped" => self.speaking = false,
            "input_audio_buffer.committed" => {
                self.appended = 0;
                self.heard_micros = 0;
                self.speaking = false;
            }
            "response.output_item.done" => {
                if let Some(item) = event.get("item") {
                    self.function_call(item);
                }
            }
            "response.done" => self.response_done(event.get("response"), out),
            // Items added, content parts, rate limits and the rest have no
            // Gemini Live message: the client learns of them in what
            // follows.
            _ => {}
        }
    }

    /// A function call the response made, once.
    fn function_call(&mut self, item: &Value) {
        if item.get("type").and_then(Value::as_str) != Some("function_call") {
            return;
        }
        let (Some(id), Some(name)) = (
            item.get("call_id").and_then(Value::as_str),
            item.get("name").and_then(Value::as_str),
        ) else {
            return;
        };
        if self.calls.iter().any(|call| call["id"] == id) {
            return;
        }
        let args = item
            .get("arguments")
            .and_then(Value::as_str)
            .and_then(|arguments| serde_json::from_str::<Value>(arguments).ok())
            .filter(Value::is_object)
            .unwrap_or_else(|| json!({}));
        self.calls
            .push(json!({"id": id, "name": name, "args": args}));
    }

    fn response_done(&mut self, response: Option<&Value>, out: &mut Out) {
        self.responding = false;
        self.requested = false;
        let status = response
            .and_then(|response| response.get("status"))
            .and_then(Value::as_str)
            .unwrap_or("completed");
        if status == "failed" {
            let message = response
                .and_then(|response| response.pointer("/status_details/error/message"))
                .and_then(Value::as_str)
                .unwrap_or("the response failed");
            return self.close(
                out,
                (
                    CLOSE_ERROR,
                    close_reason(&format!("{}: {message}", codes::PROVIDER_FAILURE)),
                ),
            );
        }
        for item in response
            .and_then(|response| response.get("output"))
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            self.function_call(item);
        }
        let usage = response
            .and_then(|response| response.get("usage"))
            .and_then(usage_metadata);
        let calls = std::mem::take(&mut self.calls);
        if status == "cancelled" && !self.interrupted {
            out.client
                .push(json!({"serverContent": {"interrupted": true}}));
        }
        if !calls.is_empty() && status != "cancelled" {
            // The model waits for the calls' responses: its turn goes on.
            for call in &calls {
                if self.open_calls.len() >= MAX_CALLS {
                    self.open_calls.pop_front();
                }
                if let Some(id) = call["id"].as_str() {
                    self.open_calls.push_back(id.to_owned());
                }
            }
            let mut message = json!({"toolCall": {"functionCalls": calls}});
            if let Some(usage) = usage {
                message["usageMetadata"] = usage;
            }
            out.client.push(message);
        } else {
            if status != "cancelled" {
                out.client
                    .push(json!({"serverContent": {"generationComplete": true}}));
            }
            let mut message = json!({"serverContent": {"turnComplete": true}});
            if let Some(usage) = usage {
                message["usageMetadata"] = usage;
            }
            out.client.push(message);
        }
        self.interrupted = false;
        self.cancelled = false;
        if std::mem::take(&mut self.create_pending) {
            self.request(out);
        }
    }

    fn error(&mut self, event: &Map<String, Value>, out: &mut Out) {
        let error = event.get("error");
        let text = |name: &str| {
            error
                .and_then(|error| error.get(name))
                .and_then(Value::as_str)
                .unwrap_or("")
        };
        let (code, kind, message, event_id) = (
            text("code"),
            text("type"),
            text("message"),
            text("event_id"),
        );
        // Races the translator cannot see coming: a cancel that found the
        // response already done, a response asked for as the session's
        // turn detection started one.
        if (event_id == CANCEL_EVENT && code == "response_cancel_not_active")
            || (event_id == CREATE_EVENT && code == "conversation_already_has_active_response")
        {
            if event_id == CREATE_EVENT {
                self.requested = false;
            }
            return;
        }
        let close = match code {
            codes::PROVIDER_FAILURE => CLOSE_ERROR,
            codes::SESSION_EXPIRED => CLOSE_NORMAL,
            codes::EVENT_INVALID
            | codes::EVENT_TOO_LARGE
            | codes::OUTPUT_CAP_EXCEEDED
            | codes::TOOLS_UNSUPPORTED
            | codes::OPTION_UNSUPPORTED => CLOSE_INVALID,
            _ if kind == "server_error" => CLOSE_ERROR,
            _ => CLOSE_POLICY,
        };
        let code = if code.is_empty() { kind } else { code };
        let message = if message.is_empty() {
            "the session refused a message"
        } else {
            message
        };
        let prefix = if event_id == SETUP_EVENT {
            "setup: "
        } else {
            ""
        };
        self.close(
            out,
            (close, close_reason(&format!("{code}: {prefix}{message}"))),
        );
    }

    /// The session closed the client's side: as it says, unless the client
    /// was closed already.
    pub(crate) fn session_closed(&mut self, close: Option<(u16, String)>, out: &mut Out) {
        let close = close.unwrap_or((CLOSE_NORMAL, String::new()));
        self.close(out, (close.0, close_reason(&close.1)));
    }
}

/// The sample rate an `audio/pcm;rate=<n>` type names.
fn pcm_rate(mime: &str) -> Option<u32> {
    mime.split(';')
        .filter_map(|parameter| parameter.trim().strip_prefix("rate="))
        .find_map(|rate| rate.trim().parse().ok())
}

/// A response's usage as Gemini Live's `usageMetadata`: its prompt and
/// response tokens, by modality, and the cached part of the prompt.
fn usage_metadata(usage: &Value) -> Option<Value> {
    let count = |path: &str| usage.pointer(path).and_then(Value::as_u64);
    let input = count("/input_tokens")?;
    let output = count("/output_tokens")?;
    let details = |text: Option<u64>, audio: Option<u64>| {
        let mut details = Vec::new();
        if let Some(tokens) = text.filter(|tokens| *tokens > 0) {
            details.push(json!({"modality": "TEXT", "tokenCount": tokens}));
        }
        if let Some(tokens) = audio.filter(|tokens| *tokens > 0) {
            details.push(json!({"modality": "AUDIO", "tokenCount": tokens}));
        }
        details
    };
    let mut metadata = json!({
        "promptTokenCount": input,
        "responseTokenCount": output,
        "totalTokenCount": count("/total_tokens").unwrap_or(input.saturating_add(output)),
    });
    let prompt = details(
        count("/input_token_details/text_tokens"),
        count("/input_token_details/audio_tokens"),
    );
    if !prompt.is_empty() {
        metadata["promptTokensDetails"] = json!(prompt);
    }
    let response = details(
        count("/output_token_details/text_tokens"),
        count("/output_token_details/audio_tokens"),
    );
    if !response.is_empty() {
        metadata["responseTokensDetails"] = json!(response);
    }
    if let Some(cached) = count("/input_token_details/cached_tokens").filter(|tokens| *tokens > 0) {
        metadata["cachedContentTokenCount"] = json!(cached);
        let cache = details(
            count("/input_token_details/cached_tokens_details/text_tokens"),
            count("/input_token_details/cached_tokens_details/audio_tokens"),
        );
        if !cache.is_empty() {
            metadata["cacheTokensDetails"] = json!(cache);
        }
    }
    Some(metadata)
}

#[cfg(test)]
mod tests;
