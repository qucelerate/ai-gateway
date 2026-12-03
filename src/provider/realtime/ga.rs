//! OpenAI's GA Realtime events, for the adapters whose providers speak
//! another protocol (Gemini Live, Amazon Nova Sonic): what a client's
//! `session.update` asks of a session, and the server events a response
//! makes, `response.done` with its usage among them.
//!
//! The session (`application::realtime`) reads these events as it reads
//! OpenAI's: a response starts at `response.created` and settles at
//! `response.done`'s usage.

use std::time::Duration;

use serde_json::{Map, Value, json};
use tokio::time::Instant;

use crate::domain::realtime::codes;

/// The one audio format a client may ask for: PCM16 at 24 kHz, both ways.
pub(crate) const RATE: u32 = 24_000;

/// How long a response that ended without its usage waits for it before it
/// finishes without (and settles unknown).
pub(crate) const USAGE_GRACE: Duration = Duration::from_secs(2);

/// The largest text a session buffers for the provider before a
/// `response.create` sends it.
pub(crate) const MAX_PENDING_TEXT_BYTES: usize = 1024 * 1024;

/// The voices of OpenAI's realtime models. A client that names one gets the
/// provider's default voice.
const OPENAI_VOICES: [&str; 13] = [
    "alloy", "ash", "ballad", "cedar", "coral", "echo", "fable", "marin", "nova", "onyx", "sage",
    "shimmer", "verse",
];

/// What a provider's protocol can do of what a session may ask.
pub(crate) struct Abilities {
    /// The provider's display name, for refusals.
    pub provider: &'static str,
    /// Whether turns may be taken by the client (`turn_detection: null`).
    pub manual_turns: bool,
    /// Whether the user's speech may be left to finish what the model says
    /// (`interrupt_response: false`).
    pub uninterrupted: bool,
    /// The provider's voice for a name a client asks for, in its spelling;
    /// `None` when it has no such voice.
    pub voice: fn(&str) -> Option<&'static str>,
}

impl Abilities {
    /// The provider's voice for `name`: its own spelling of one of its
    /// voices, or its default (`Ok(None)`) for an OpenAI voice.
    pub(crate) fn resolve_voice(&self, name: &str) -> Result<Option<&'static str>, String> {
        if OPENAI_VOICES.contains(&name.to_ascii_lowercase().as_str()) {
            return Ok(None);
        }
        (self.voice)(name).map(Some).ok_or_else(|| {
            format!(
                "{} has no voice `{name}`: name one of its voices, or one of OpenAI's for its default",
                self.provider
            )
        })
    }
}

/// How turns are taken.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum TurnDetection {
    /// The provider hears when the user stops (OpenAI's `server_vad` and
    /// `semantic_vad`).
    Server {
        silence_ms: Option<u64>,
        prefix_padding_ms: Option<u64>,
        interrupt: bool,
    },
    /// The client commits each turn.
    Manual,
}

/// A function the model may call.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct FunctionTool {
    pub name: String,
    pub description: Option<String>,
    pub parameters: Option<Value>,
}

/// What a session's `session.update`s asked for.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SessionConfig {
    pub instructions: Option<String>,
    /// The voice as the client named it, and the provider's voice for it
    /// (`None` for its default).
    pub voice: Option<(String, Option<&'static str>)>,
    pub max_output_tokens: Option<u32>,
    pub turn_detection: TurnDetection,
    pub transcribe_input: bool,
    pub tools: Vec<FunctionTool>,
}

impl Default for SessionConfig {
    fn default() -> Self {
        Self {
            instructions: None,
            voice: None,
            max_output_tokens: None,
            turn_detection: TurnDetection::Server {
                silence_ms: None,
                prefix_padding_ms: None,
                interrupt: true,
            },
            transcribe_input: false,
            tools: Vec::new(),
        }
    }
}

impl SessionConfig {
    /// `session` (a GA `session.update`'s) applied to this configuration:
    /// what it sets replaces what was set, what it leaves out stays. An
    /// option the provider cannot serve is refused with why, and nothing is
    /// changed.
    pub(crate) fn apply(
        &self,
        session: &Map<String, Value>,
        abilities: &Abilities,
    ) -> Result<Self, String> {
        let provider = abilities.provider;
        let mut next = self.clone();
        if let Some(kind) = session.get("type").and_then(Value::as_str) {
            if kind != "realtime" {
                return Err(format!(
                    "{provider} serves `realtime` sessions only, not `{kind}`"
                ));
            }
        }
        if session
            .get("prompt")
            .is_some_and(|prompt| !prompt.is_null())
        {
            return Err(format!("{provider} takes no stored prompts"));
        }
        match session.get("instructions") {
            None => {}
            Some(Value::Null) => next.instructions = None,
            Some(Value::String(text)) => {
                next.instructions = (!text.is_empty()).then(|| text.clone());
            }
            Some(_) => return Err("`instructions` must be a string".into()),
        }
        if let Some(modalities) = session.get("output_modalities") {
            check_modalities(modalities, provider)?;
        }
        match session.get("max_output_tokens") {
            None => {}
            Some(Value::Number(number)) => {
                next.max_output_tokens = number.as_u64().and_then(|n| u32::try_from(n).ok());
            }
            Some(Value::String(inf)) if inf == "inf" => next.max_output_tokens = None,
            Some(_) => return Err("`max_output_tokens` must be a number or \"inf\"".into()),
        }
        match session.get("tool_choice") {
            None | Some(Value::Null) => {}
            Some(Value::String(choice)) if choice == "auto" => {}
            Some(_) => {
                return Err(format!(
                    "{provider} chooses tools itself: `tool_choice` may only be \"auto\""
                ));
            }
        }
        if let Some(tools) = session.get("tools") {
            next.tools = function_tools(tools, provider)?;
        }
        if let Some(audio) = session.get("audio") {
            let Value::Object(audio) = audio else {
                return Err("`audio` must be an object".into());
            };
            if let Some(input) = audio.get("input").and_then(Value::as_object) {
                if let Some(format) = input.get("format") {
                    check_format(format, provider)?;
                }
                match input.get("turn_detection") {
                    None => {}
                    Some(Value::Null) if abilities.manual_turns => {
                        next.turn_detection = TurnDetection::Manual;
                    }
                    Some(Value::Null) => {
                        return Err(format!(
                            "{provider} takes turns itself: `turn_detection` may not be null"
                        ));
                    }
                    Some(detection) => {
                        next.turn_detection = turn_detection(detection, abilities)?;
                    }
                }
                match input.get("transcription") {
                    None => {}
                    Some(Value::Null) => next.transcribe_input = false,
                    Some(Value::Object(_)) => next.transcribe_input = true,
                    Some(_) => return Err("`transcription` must be an object or null".into()),
                }
            }
            if let Some(output) = audio.get("output").and_then(Value::as_object) {
                if let Some(format) = output.get("format") {
                    check_format(format, provider)?;
                }
                match output.get("voice") {
                    None | Some(Value::Null) => {}
                    Some(Value::String(name)) => {
                        next.voice = Some((name.clone(), abilities.resolve_voice(name)?));
                    }
                    Some(_) => return Err("`voice` must be a string".into()),
                }
                if let Some(speed) = output.get("speed").and_then(Value::as_f64) {
                    if (speed - 1.0).abs() > f64::EPSILON {
                        return Err(format!("{provider} speaks at one speed: `speed` must be 1"));
                    }
                }
            }
        }
        Ok(next)
    }

    /// Refuses a `response.create`'s `response` that asks for anything but
    /// what the session is set to: both providers fix their settings for
    /// the session, so an option that differs would be silently ignored.
    /// Each field the GA event allows is decided on its own:
    ///
    /// - `instructions`, `audio` (output format and voice),
    ///   `output_modalities`, `tools` and `tool_choice`: fine where they
    ///   equal the session's (a voice by the provider voice it names),
    ///   refused otherwise.
    /// - `max_output_tokens`: fine at or above the session's (the session's
    ///   lower cap still bounds the answer: the session layer fills in the
    ///   route's cap where the client gave none), refused below it.
    /// - `conversation`: `auto` only (no out-of-band responses); `input`,
    ///   `prompt` and `metadata` (which would not be echoed): refused when
    ///   set.
    /// - Anything else: refused.
    pub(crate) fn per_response(
        &self,
        response: &Map<String, Value>,
        abilities: &Abilities,
    ) -> Result<(), String> {
        let provider = abilities.provider;
        for (key, value) in response {
            match key.as_str() {
                "conversation" => {
                    if !(value.is_null() || value == "auto") {
                        return Err(format!(
                            "{provider} answers within the conversation only: `conversation` must be \"auto\""
                        ));
                    }
                }
                "input" | "prompt" => {
                    if !value.is_null() {
                        return Err(format!(
                            "{provider} answers the conversation as it stands: a response may not set `{key}`; use conversation.item.create"
                        ));
                    }
                }
                "metadata" => {
                    if !(value.is_null() || value.as_object().is_some_and(Map::is_empty)) {
                        return Err(format!("{provider} keeps no response `metadata`"));
                    }
                }
                "max_output_tokens" => {
                    let asked = match value {
                        Value::Null => continue,
                        Value::String(inf) if inf == "inf" => None,
                        Value::Number(number) => number.as_u64(),
                        _ => return Err("`max_output_tokens` must be a number or \"inf\"".into()),
                    };
                    if let Some(session) = self.max_output_tokens {
                        if asked.is_some_and(|asked| asked < u64::from(session)) {
                            return Err(format!(
                                "{provider} sets the output limit for the session ({session} tokens): a response may not lower it; set it with session.update before the conversation starts"
                            ));
                        }
                    }
                }
                "instructions" | "audio" | "output_modalities" | "tools" | "tool_choice" => {
                    let mut one = Map::new();
                    one.insert(key.clone(), value.clone());
                    let next = self.apply(&one, abilities)?;
                    let voice = |config: &Self| config.voice.as_ref().and_then(|voice| voice.1);
                    let same = Self {
                        voice: self.voice.clone(),
                        ..next.clone()
                    } == *self
                        && voice(&next) == voice(self);
                    if !same {
                        return Err(format!(
                            "{provider} sets `{key}` for the session: a response may not change it; set it with session.update before the conversation starts"
                        ));
                    }
                }
                other => {
                    return Err(format!("{provider} sets no `{other}` for one response"));
                }
            }
        }
        Ok(())
    }

    /// The session as GA's `session.created` and `session.updated` show it.
    pub(crate) fn session_object(&self, id: &str, model: &str) -> Value {
        let format = json!({"type": "audio/pcm", "rate": RATE});
        let turn_detection = match &self.turn_detection {
            TurnDetection::Manual => Value::Null,
            TurnDetection::Server {
                silence_ms,
                prefix_padding_ms,
                interrupt,
            } => {
                let mut detection = json!({"type": "server_vad", "create_response": true,
                                           "interrupt_response": interrupt});
                if let Some(ms) = silence_ms {
                    detection["silence_duration_ms"] = json!(ms);
                }
                if let Some(ms) = prefix_padding_ms {
                    detection["prefix_padding_ms"] = json!(ms);
                }
                detection
            }
        };
        let tools: Vec<Value> = self
            .tools
            .iter()
            .map(|tool| {
                json!({"type": "function", "name": tool.name,
                       "description": tool.description, "parameters": tool.parameters})
            })
            .collect();
        json!({
            "type": "realtime",
            "object": "realtime.session",
            "id": id,
            "model": model,
            "output_modalities": ["audio"],
            "instructions": self.instructions.clone().unwrap_or_default(),
            "tools": tools,
            "tool_choice": "auto",
            "max_output_tokens": self.max_output_tokens.map_or_else(|| json!("inf"), |n| json!(n)),
            "audio": {
                "input": {
                    "format": format,
                    "transcription": if self.transcribe_input {
                        json!({"model": model})
                    } else {
                        Value::Null
                    },
                    "turn_detection": turn_detection,
                },
                "output": {
                    "format": format,
                    "voice": self.voice.as_ref().map(|(name, _)| name.clone()),
                },
            },
        })
    }
}

fn check_modalities(modalities: &Value, provider: &str) -> Result<(), String> {
    let audio = modalities
        .as_array()
        .is_some_and(|list| list.iter().any(|value| value == "audio"));
    if audio {
        Ok(())
    } else {
        Err(format!(
            "{provider} answers in audio: `output_modalities` must include \"audio\""
        ))
    }
}

/// Only PCM16 at 24 kHz: G.711 is not translated.
fn check_format(format: &Value, provider: &str) -> Result<(), String> {
    let kind = format.get("type").and_then(Value::as_str);
    let rate = format.get("rate").and_then(Value::as_u64);
    if matches!(kind, None | Some("audio/pcm")) && matches!(rate, None | Some(24_000)) {
        Ok(())
    } else {
        Err(format!(
            "through {provider}, audio is PCM16 at 24 kHz (`audio/pcm`, rate 24000) both ways"
        ))
    }
}

fn turn_detection(detection: &Value, abilities: &Abilities) -> Result<TurnDetection, String> {
    let provider = abilities.provider;
    let kind = detection.get("type").and_then(Value::as_str);
    if !matches!(kind, None | Some("server_vad" | "semantic_vad")) {
        return Err(format!(
            "{provider} takes `server_vad` or `semantic_vad` turn detection, or null"
        ));
    }
    if detection.get("create_response") == Some(&Value::Bool(false)) {
        return Err(format!(
            "{provider} always answers when the user stops: `create_response` may not be false"
        ));
    }
    let interrupt = detection.get("interrupt_response") != Some(&Value::Bool(false));
    if !interrupt && !abilities.uninterrupted {
        return Err(format!(
            "{provider} always stops when the user talks over it: `interrupt_response` may not be false"
        ));
    }
    Ok(TurnDetection::Server {
        silence_ms: detection.get("silence_duration_ms").and_then(Value::as_u64),
        prefix_padding_ms: detection.get("prefix_padding_ms").and_then(Value::as_u64),
        interrupt,
    })
}

fn function_tools(tools: &Value, provider: &str) -> Result<Vec<FunctionTool>, String> {
    let Value::Array(tools) = tools else {
        return Err("`tools` must be a list".into());
    };
    tools
        .iter()
        .map(|tool| {
            let name = tool.get("name").and_then(Value::as_str);
            match (tool.get("type").and_then(Value::as_str), name) {
                (Some("function") | None, Some(name)) if !name.is_empty() => Ok(FunctionTool {
                    name: name.to_owned(),
                    description: tool
                        .get("description")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    parameters: tool.get("parameters").filter(|p| !p.is_null()).cloned(),
                }),
                _ => Err(format!("{provider} takes function tools, each with a name")),
            }
        })
        .collect()
}

/// A GA server event of `kind` with `fields`, and an event id of its own.
pub(crate) fn event(kind: &str, mut fields: Value) -> String {
    if let Value::Object(map) = &mut fields {
        map.insert("type".into(), json!(kind));
        map.insert(
            "event_id".into(),
            json!(format!("event_gw{}", uuid::Uuid::new_v4().simple())),
        );
    }
    fields.to_string()
}

/// A GA `error` event refusing what the provider cannot do.
pub(crate) fn unsupported(message: &str, event_id: Option<&str>) -> String {
    crate::domain::realtime::error_event(codes::OPTION_UNSUPPORTED, message, event_id)
}

/// A GA `error` event refusing an event the gateway cannot read.
pub(crate) fn invalid(message: &str, event_id: Option<&str>) -> String {
    crate::domain::realtime::error_event(codes::EVENT_INVALID, message, event_id)
}

/// A new id with `prefix`, as OpenAI's look.
pub(crate) fn id(prefix: &str) -> String {
    let simple = uuid::Uuid::new_v4().simple().to_string();
    format!("{prefix}_gw{}", &simple[..20])
}

/// Tokens a response read and wrote, by kind. The input and output totals
/// include their audio; the cached counts are part of the input.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct Usage {
    pub input_text: u64,
    pub input_audio: u64,
    pub cached_text: u64,
    pub cached_audio: u64,
    pub output_text: u64,
    pub output_audio: u64,
}

impl Usage {
    /// As GA's `response.done` reports it.
    pub(crate) fn to_json(self) -> Value {
        let input = self.input_text.saturating_add(self.input_audio);
        let output = self.output_text.saturating_add(self.output_audio);
        json!({
            "total_tokens": input.saturating_add(output),
            "input_tokens": input,
            "output_tokens": output,
            "input_token_details": {
                "text_tokens": self.input_text,
                "audio_tokens": self.input_audio,
                "cached_tokens": self.cached_text.saturating_add(self.cached_audio),
                "cached_tokens_details": {
                    "text_tokens": self.cached_text,
                    "audio_tokens": self.cached_audio,
                },
            },
            "output_token_details": {
                "text_tokens": self.output_text,
                "audio_tokens": self.output_audio,
            },
        })
    }

    /// What was read (input and its cached part) and what was written
    /// (output), apart.
    pub(crate) fn split(self) -> (Self, Self) {
        (
            Self {
                output_text: 0,
                output_audio: 0,
                ..self
            },
            Self {
                output_text: self.output_text,
                output_audio: self.output_audio,
                ..Self::default()
            },
        )
    }

    /// What `self` counts beyond `earlier`, each count at least zero, the
    /// cached never more than the input they are part of.
    pub(crate) fn less(self, earlier: Self) -> Self {
        let input_text = self.input_text.saturating_sub(earlier.input_text);
        let input_audio = self.input_audio.saturating_sub(earlier.input_audio);
        Self {
            input_text,
            input_audio,
            cached_text: self
                .cached_text
                .saturating_sub(earlier.cached_text)
                .min(input_text),
            cached_audio: self
                .cached_audio
                .saturating_sub(earlier.cached_audio)
                .min(input_audio),
            output_text: self.output_text.saturating_sub(earlier.output_text),
            output_audio: self.output_audio.saturating_sub(earlier.output_audio),
        }
    }

    /// Whether it counts at least as much as `other` in every field.
    pub(crate) fn covers(self, other: Self) -> bool {
        self.input_text >= other.input_text
            && self.input_audio >= other.input_audio
            && self.cached_text >= other.cached_text
            && self.cached_audio >= other.cached_audio
            && self.output_text >= other.output_text
            && self.output_audio >= other.output_audio
    }

    /// Whether it counts nothing.
    pub(crate) fn is_zero(self) -> bool {
        self == Self::default()
    }

    /// Both added up.
    pub(crate) fn plus(self, other: Self) -> Self {
        Self {
            input_text: self.input_text.saturating_add(other.input_text),
            input_audio: self.input_audio.saturating_add(other.input_audio),
            cached_text: self.cached_text.saturating_add(other.cached_text),
            cached_audio: self.cached_audio.saturating_add(other.cached_audio),
            output_text: self.output_text.saturating_add(other.output_text),
            output_audio: self.output_audio.saturating_add(other.output_audio),
        }
    }
}

/// How a response ended.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Ending {
    Completed,
    /// The user talked over it.
    Interrupted,
    /// The client cancelled it.
    Cancelled,
}

struct Current {
    id: String,
    /// The assistant message's item and its index in the output, once the
    /// response says anything.
    message: Option<(String, usize)>,
    transcript: String,
    /// Function calls and the message, in output order, as `response.done`
    /// lists them.
    outputs: Vec<Value>,
    cancelled: bool,
    ended: Option<Ending>,
    /// What the provider reported for it so far.
    usage: Option<Usage>,
    /// Ended, when it stops waiting for usage.
    finish_at: Option<Instant>,
    /// It said something (audio, its transcript, or a function call).
    spoke: bool,
}

/// What a usage report is.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Report {
    /// The rest of a turn's usage, once the turn is over (Gemini's at
    /// `turnComplete`): the current response's, which finishes with it if
    /// it ended.
    Final,
    /// What the provider did since its last report (Nova Sonic's running
    /// totals): an ended response keeps gathering its output until its
    /// grace is over.
    Running,
    /// What a response that ends before its turn does is charged, the rest
    /// of the turn's usage coming later (a Gemini response that called a
    /// function): known, if zero, so it never settles unknown.
    Interim,
}

/// The responses of a session, as GA server events: a response starts at
/// the provider's first output, says audio and its transcript, may call
/// functions, and ends with `response.done` and the usage the provider
/// reported for it.
///
/// Usage is attributed to one response each, so that none is charged twice
/// and real output is never free. Nothing here is a session-wide state that
/// could keep a later response's usage from it.
///
/// - Input reported while no response is under way (the user's words,
///   which providers count before they answer) waits for the next response
///   and is its.
/// - An ended response waits up to [`USAGE_GRACE`] for usage reported after
///   its end (a [`Report::Final`] finishes it at once), then finishes with
///   what it gathered, or, with nothing, without usage: the session settles
///   it unknown at its hold, to be reconciled.
/// - A response that starts while the last is still in its grace overtakes
///   it: the last waits out its grace on its own, and output reported
///   before the new one says anything is the last's; after, the new one's.
/// - Output in a [`Report::Running`] total with no response to attach it to
///   (Nova Sonic counts an answer's first tokens before its first content
///   starts) waits for the next response with the input, and is settled as
///   a response of its own if the provider's session ends first. Other
///   output with no response is settled at once as a response of its own.
///   Either way, if the response that finished last settled
///   unknown: it is then that response's late usage, left to its
///   reconciliation (charging it again would charge it twice), and only its
///   input part waits for the next response. A [`Report::Final`] with no
///   response after an unknown one is dropped whole.
/// - When the provider's session ends, ended responses finish, and input
///   still waiting is settled as a response of its own. A response cut off
///   is left to the session, which settles it unknown. When the client's
///   session ends nothing more can be settled here: the session settles a
///   response still open unknown at its hold, and input that no response
///   took (the user spoke and hung up before any answer) is not charged.
#[derive(Default)]
pub(crate) struct Responses {
    current: Option<Current>,
    /// An ended response a newer one overtook, waiting out its grace.
    finishing: Option<Current>,
    /// Input reported while no response was under way: the next one's.
    pending: Option<Usage>,
    /// The response finished last settled without usage.
    last_unknown: bool,
}

impl Responses {
    /// Whether a response is under way (started and not ended).
    pub(crate) fn active(&self) -> bool {
        self.current
            .as_ref()
            .is_some_and(|current| current.ended.is_none())
    }

    /// Starts a response unless one is under way.
    pub(crate) fn start(&mut self, client: &mut Vec<String>) {
        self.under_way(client);
    }

    /// The response under way, started now if there is none (one that
    /// ended waits out its grace apart).
    fn under_way(&mut self, client: &mut Vec<String>) -> &mut Current {
        if self
            .current
            .as_ref()
            .is_some_and(|current| current.ended.is_some())
        {
            if let Some(older) = self.finishing.take() {
                self.finish_one(client, older);
            }
            self.finishing = self.current.take();
        }
        if self.current.is_none() {
            let id = id("resp");
            client.push(event(
                "response.created",
                json!({"response": {"id": id, "object": "realtime.response",
                                    "status": "in_progress", "output": [], "usage": null}}),
            ));
            self.current = Some(Current {
                id,
                message: None,
                transcript: String::new(),
                outputs: Vec::new(),
                cancelled: false,
                ended: None,
                // What the user said before it started is its input.
                usage: self.pending.take(),
                finish_at: None,
                spoke: false,
            });
        }
        self.current.as_mut().expect("a response was started")
    }

    /// The response's assistant message, opened on its first word.
    fn message(&mut self, client: &mut Vec<String>) -> (String, String, usize) {
        let current = self.under_way(client);
        current.spoke = true;
        if current.message.is_none() {
            let item_id = id("item");
            let index = current.outputs.len();
            current.outputs.push(Value::Null);
            current.message = Some((item_id.clone(), index));
            let response_id = current.id.clone();
            client.push(event(
                "response.output_item.added",
                json!({"response_id": response_id, "output_index": index,
                       "item": {"id": item_id, "object": "realtime.item", "type": "message",
                                "status": "in_progress", "role": "assistant", "content": []}}),
            ));
            client.push(event(
                "response.content_part.added",
                json!({"response_id": response_id, "item_id": item_id, "output_index": index,
                       "content_index": 0, "part": {"type": "output_audio", "transcript": ""}}),
            ));
        }
        let (item_id, index) = current.message.clone().expect("the message was opened");
        (current.id.clone(), item_id, index)
    }

    /// Audio the response says (base64 PCM16 at 24 kHz).
    pub(crate) fn audio(&mut self, client: &mut Vec<String>, delta: String) {
        if delta.is_empty() {
            return;
        }
        let (response_id, item_id, index) = self.message(client);
        if self
            .current
            .as_ref()
            .is_some_and(|current| current.cancelled)
        {
            return;
        }
        client.push(event(
            "response.output_audio.delta",
            json!({"response_id": response_id, "item_id": item_id, "output_index": index,
                   "content_index": 0, "delta": delta}),
        ));
    }

    /// Text of what the response says.
    pub(crate) fn transcript(&mut self, client: &mut Vec<String>, delta: &str) {
        if delta.is_empty() {
            return;
        }
        let (response_id, item_id, index) = self.message(client);
        let current = self.current.as_mut().expect("the response was started");
        current.transcript.push_str(delta);
        if current.cancelled {
            return;
        }
        client.push(event(
            "response.output_audio_transcript.delta",
            json!({"response_id": response_id, "item_id": item_id, "output_index": index,
                   "content_index": 0, "delta": delta}),
        ));
    }

    /// The transcript the provider settled on for what the response said,
    /// replacing the deltas'.
    pub(crate) fn final_transcript(&mut self, text: String) {
        if let Some(current) = &mut self.current {
            current.transcript = text;
        }
    }

    /// A function the response calls, with its arguments (a JSON text).
    pub(crate) fn function_call(
        &mut self,
        client: &mut Vec<String>,
        call_id: &str,
        name: &str,
        arguments: &str,
    ) {
        let current = self.under_way(client);
        current.spoke = true;
        let response_id = current.id.clone();
        let index = current.outputs.len();
        let item_id = id("item");
        let item = |status: &str, arguments: &str| {
            json!({"id": item_id, "object": "realtime.item", "type": "function_call",
                   "status": status, "call_id": call_id, "name": name, "arguments": arguments})
        };
        current.outputs.push(item("completed", arguments));
        client.push(event(
            "response.output_item.added",
            json!({"response_id": response_id, "output_index": index,
                   "item": item("in_progress", "")}),
        ));
        client.push(event(
            "response.function_call_arguments.done",
            json!({"response_id": response_id, "item_id": item_id, "output_index": index,
                   "call_id": call_id, "name": name, "arguments": arguments}),
        ));
        client.push(event(
            "response.output_item.done",
            json!({"response_id": response_id, "output_index": index,
                   "item": item("completed", arguments)}),
        ));
    }

    /// The client cancelled the response: what it still says is not
    /// forwarded, and it ends cancelled.
    pub(crate) fn cancel(&mut self) {
        if let Some(current) = &mut self.current {
            current.cancelled = true;
        }
    }

    /// Usage the provider reported, attributed as [`Responses`] says.
    pub(crate) fn add_usage(&mut self, client: &mut Vec<String>, mut usage: Usage, report: Report) {
        if usage.is_zero() && report != Report::Interim {
            if report == Report::Final {
                // The turn's rest is nothing: an ended response is done.
                if self.current.as_ref().is_some_and(|c| c.ended.is_some()) {
                    self.finish_current(client);
                }
            }
            return;
        }
        // Output still reported for an overtaken response, before the newer
        // one said anything, is the overtaken one's.
        if report == Report::Running
            && !self.current.as_ref().is_some_and(|current| current.spoke)
            && let Some(finishing) = &mut self.finishing
        {
            let (input, output) = usage.split();
            if !output.is_zero() {
                finishing.usage = Some(finishing.usage.unwrap_or_default().plus(output));
            }
            if input.is_zero() {
                return;
            }
            usage = input;
        }
        let pending = &mut self.pending;
        match &mut self.current {
            // An ended response gathers what it wrote; what is read now is
            // the next turn's.
            Some(current) if current.ended.is_some() && report == Report::Running => {
                let (input, output) = usage.split();
                if !output.is_zero() {
                    current.usage = Some(current.usage.unwrap_or_default().plus(output));
                }
                if !input.is_zero() {
                    *pending = Some(pending.unwrap_or_default().plus(input));
                }
            }
            Some(current) => {
                current.usage = Some(current.usage.unwrap_or_default().plus(usage));
                if current.ended.is_some() && report == Report::Final {
                    self.finish_current(client);
                }
            }
            None => {
                let (input, output) = usage.split();
                if self.last_unknown {
                    // The late usage of a response settled unknown: its
                    // reconciliation accounts for it.
                    tracing::debug!(
                        "realtime usage reported after its response settled unknown; left to reconciliation"
                    );
                    if report != Report::Final && !input.is_zero() {
                        *pending = Some(pending.unwrap_or_default().plus(input));
                    }
                } else if output.is_zero() || report == Report::Running {
                    // Running totals count output as it is generated, and
                    // Nova Sonic reports its answer's first tokens before
                    // the answer's first content starts: they wait for the
                    // response that content starts, as input does.
                    *pending = Some(pending.unwrap_or_default().plus(usage));
                } else {
                    // Output with no response: settled as one of its own.
                    let current = self.under_way(client);
                    current.usage = Some(current.usage.unwrap_or_default().plus(usage));
                    current.ended = Some(Ending::Completed);
                    self.finish_current(client);
                }
            }
        }
    }

    /// The response ended: it finishes once its usage is final, or after
    /// [`USAGE_GRACE`], gathering what is reported meanwhile.
    pub(crate) fn end(&mut self, _client: &mut Vec<String>, ending: Ending) {
        let Some(current) = &mut self.current else {
            return;
        };
        if current.ended.is_some() {
            return;
        }
        current.ended = Some(if current.cancelled {
            Ending::Cancelled
        } else {
            ending
        });
        current.finish_at = Some(Instant::now() + USAGE_GRACE);
    }

    /// When the next ended response stops waiting for usage.
    pub(crate) fn deadline(&self) -> Option<Instant> {
        let current = self
            .current
            .as_ref()
            .filter(|current| current.ended.is_some())
            .and_then(|current| current.finish_at);
        let finishing = self.finishing.as_ref().and_then(|older| older.finish_at);
        match (current, finishing) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    /// Responses whose wait is over finish with what was reported, or
    /// without usage (settled unknown).
    pub(crate) fn on_deadline(&mut self, client: &mut Vec<String>) {
        let now = Instant::now();
        if self
            .finishing
            .as_ref()
            .is_some_and(|older| older.finish_at.is_none_or(|at| at <= now))
            && let Some(older) = self.finishing.take()
        {
            self.finish_one(client, older);
        }
        if self.current.as_ref().is_some_and(|current| {
            current.ended.is_some() && current.finish_at.is_some_and(|at| at <= now)
        }) {
            self.finish_current(client);
        }
    }

    /// The provider's session ended: ended responses finish; input no
    /// response took is settled as one; a response cut off is left to the
    /// session, which settles it unknown.
    pub(crate) fn closed(&mut self, client: &mut Vec<String>) {
        if let Some(older) = self.finishing.take() {
            self.finish_one(client, older);
        }
        if self
            .current
            .as_ref()
            .is_some_and(|current| current.ended.is_some())
        {
            self.finish_current(client);
        }
        // Input reported for a turn no response answered (the next user's
        // words, reported while the last response waited out its grace):
        // the next turn's, and there is none now, so it settles on its own.
        // It is never a finished response's late usage, which is dropped
        // before it gets here.
        if self.current.is_none() && self.pending.is_some_and(|usage| !usage.is_zero()) {
            let current = self.under_way(client);
            current.ended = Some(Ending::Completed);
            self.finish_current(client);
        }
    }

    fn finish_current(&mut self, client: &mut Vec<String>) {
        if let Some(current) = self.current.take() {
            self.finish_one(client, current);
        }
    }

    /// `response.done` for `current`, with the usage reported for it.
    fn finish_one(&mut self, client: &mut Vec<String>, mut current: Current) {
        let ending = current.ended.unwrap_or(Ending::Completed);
        if let Some((item_id, index)) = current.message.take() {
            let response_id = &current.id;
            let transcript = &current.transcript;
            let item = json!({"id": item_id, "object": "realtime.item", "type": "message",
                              "status": "completed", "role": "assistant",
                              "content": [{"type": "output_audio", "transcript": transcript}]});
            for (kind, fields) in [
                (
                    "response.output_audio.done",
                    json!({"response_id": response_id, "item_id": item_id,
                           "output_index": index, "content_index": 0}),
                ),
                (
                    "response.output_audio_transcript.done",
                    json!({"response_id": response_id, "item_id": item_id,
                           "output_index": index, "content_index": 0, "transcript": transcript}),
                ),
                (
                    "response.content_part.done",
                    json!({"response_id": response_id, "item_id": item_id,
                           "output_index": index, "content_index": 0,
                           "part": {"type": "output_audio", "transcript": transcript}}),
                ),
                (
                    "response.output_item.done",
                    json!({"response_id": response_id, "output_index": index, "item": item}),
                ),
            ] {
                client.push(event(kind, fields));
            }
            if let Some(slot) = current.outputs.get_mut(index) {
                *slot = item;
            }
        }
        let (status, details) = match ending {
            Ending::Completed => ("completed", Value::Null),
            Ending::Interrupted => (
                "cancelled",
                json!({"type": "cancelled", "reason": "turn_detected"}),
            ),
            Ending::Cancelled => (
                "cancelled",
                json!({"type": "cancelled", "reason": "client_cancelled"}),
            ),
        };
        self.last_unknown = current.usage.is_none();
        let usage = current.usage.map_or(Value::Null, Usage::to_json);
        client.push(event(
            "response.done",
            json!({"response": {"id": current.id, "object": "realtime.response",
                                "status": status, "status_details": details,
                                "output": current.outputs, "usage": usage}}),
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::realtime::{ServerEvent, server_event};

    fn abilities() -> Abilities {
        Abilities {
            provider: "Test",
            manual_turns: false,
            uninterrupted: false,
            voice: |name| (name.eq_ignore_ascii_case("kore")).then_some("Kore"),
        }
    }

    fn parse(events: &[String]) -> Vec<Value> {
        events
            .iter()
            .map(|text| serde_json::from_str(text).unwrap())
            .collect()
    }

    #[test]
    fn a_session_update_sets_what_the_provider_serves() {
        let session = json!({"type": "realtime", "instructions": "Be brief.",
            "max_output_tokens": 500,
            "audio": {"input": {"format": {"type": "audio/pcm", "rate": 24000},
                                "turn_detection": {"type": "server_vad", "silence_duration_ms": 300},
                                "transcription": {"model": "whisper-1"}},
                      "output": {"format": {"type": "audio/pcm", "rate": 24000}, "voice": "kore"}},
            "tools": [{"type": "function", "name": "clock", "parameters": {"type": "object"}}]});
        let config = SessionConfig::default()
            .apply(session.as_object().unwrap(), &abilities())
            .unwrap();
        assert_eq!(config.instructions.as_deref(), Some("Be brief."));
        assert_eq!(config.max_output_tokens, Some(500));
        assert_eq!(config.voice, Some(("kore".into(), Some("Kore"))));
        assert!(config.transcribe_input);
        assert_eq!(config.tools[0].name, "clock");
        assert_eq!(
            config.turn_detection,
            TurnDetection::Server {
                silence_ms: Some(300),
                prefix_padding_ms: None,
                interrupt: true
            }
        );
        // An OpenAI voice is the provider's default.
        let openai = config
            .apply(
                json!({"audio": {"output": {"voice": "alloy"}}})
                    .as_object()
                    .unwrap(),
                &abilities(),
            )
            .unwrap();
        assert_eq!(openai.voice, Some(("alloy".into(), None)));
        assert_eq!(openai.instructions.as_deref(), Some("Be brief."));
        let shown = openai.session_object("sess_1", "model");
        assert_eq!(shown["audio"]["output"]["voice"], "alloy");
        assert_eq!(shown["max_output_tokens"], 500);
    }

    #[test]
    fn options_the_provider_cannot_serve_are_refused() {
        let refused = [
            json!({"type": "transcription"}),
            json!({"output_modalities": ["text"]}),
            json!({"audio": {"input": {"format": {"type": "audio/pcmu"}}}}),
            json!({"audio": {"output": {"format": {"type": "audio/pcm", "rate": 16000}}}}),
            json!({"audio": {"output": {"voice": "nobody"}}}),
            json!({"audio": {"output": {"speed": 1.5}}}),
            json!({"audio": {"input": {"turn_detection": null}}}),
            json!({"audio": {"input": {"turn_detection": {"type": "server_vad", "create_response": false}}}}),
            json!({"audio": {"input": {"turn_detection": {"type": "server_vad", "interrupt_response": false}}}}),
            json!({"tools": [{"type": "mcp", "server_url": "x"}]}),
            json!({"tool_choice": "required"}),
            json!({"prompt": {"id": "p"}}),
        ];
        for session in refused {
            assert!(
                SessionConfig::default()
                    .apply(session.as_object().unwrap(), &abilities())
                    .is_err(),
                "{session}"
            );
        }
        // Where the provider takes turns from the client, null is manual.
        let manual = Abilities {
            manual_turns: true,
            ..abilities()
        };
        let config = SessionConfig::default()
            .apply(
                json!({"audio": {"input": {"turn_detection": null}}})
                    .as_object()
                    .unwrap(),
                &manual,
            )
            .unwrap();
        assert_eq!(config.turn_detection, TurnDetection::Manual);
    }

    #[test]
    fn a_response_reads_as_openais_and_settles_its_usage() {
        let mut responses = Responses::default();
        let mut client = Vec::new();
        responses.audio(&mut client, "AAAA".into());
        responses.transcript(&mut client, "it is ");
        responses.transcript(&mut client, "noon");
        responses.function_call(&mut client, "call_1", "clock", "{}");
        assert!(responses.active());
        let usage = Usage {
            input_text: 40,
            input_audio: 60,
            cached_text: 20,
            cached_audio: 10,
            output_text: 20,
            output_audio: 60,
        };
        responses.end(&mut client, Ending::Completed);
        assert!(!responses.active());
        responses.add_usage(&mut client, usage, Report::Final);
        let events = parse(&client);
        let kinds: Vec<_> = events.iter().map(|e| e["type"].as_str().unwrap()).collect();
        assert_eq!(kinds[0], "response.created");
        assert_eq!(*kinds.last().unwrap(), "response.done");
        assert!(kinds.contains(&"response.output_audio.delta"));
        assert!(kinds.contains(&"response.function_call_arguments.done"));
        // The session reads the usage and the transcript as OpenAI's.
        let ServerEvent::ResponseDone {
            usage, transcript, ..
        } = server_event(client.last().unwrap())
        else {
            panic!("not a response.done");
        };
        let usage = usage.unwrap();
        assert_eq!((usage.input_tokens, usage.output_tokens), (100, 80));
        assert_eq!(usage.cached_tokens, 30);
        assert_eq!(usage.uncached_audio_input(), 50);
        assert_eq!(usage.output_audio_tokens, 60);
        assert_eq!(transcript, "it is noon\nclock({})");
        assert_eq!(
            events[0]["response"]["id"],
            events.last().unwrap()["response"]["id"]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_response_ended_without_usage_waits_for_it_then_settles_unknown() {
        let mut responses = Responses::default();
        let mut client = Vec::new();
        responses.audio(&mut client, "AAAA".into());
        responses.end(&mut client, Ending::Completed);
        assert!(responses.deadline().is_some());
        // Final usage that comes in the grace settles it.
        responses.add_usage(
            &mut client,
            Usage {
                input_audio: 5,
                output_audio: 7,
                ..Usage::default()
            },
            Report::Final,
        );
        let ServerEvent::ResponseDone { usage, .. } = server_event(client.last().unwrap()) else {
            panic!()
        };
        assert_eq!(usage.unwrap().output_tokens, 7);
        assert!(responses.deadline().is_none());

        // None comes: it finishes without, and the session settles it
        // unknown.
        let mut client = Vec::new();
        responses.audio(&mut client, "AAAA".into());
        responses.cancel();
        responses.end(&mut client, Ending::Completed);
        responses.on_deadline(&mut client);
        assert!(!parse(&client).iter().any(|e| e["type"] == "response.done"));
        tokio::time::advance(USAGE_GRACE).await;
        responses.on_deadline(&mut client);
        let done = parse(&client).pop().unwrap();
        assert_eq!(done["type"], "response.done");
        assert_eq!(done["response"]["status"], "cancelled");
        assert!(done["response"]["usage"].is_null());
        // Cancelled, its audio was not forwarded after.
        assert_eq!(
            parse(&client)
                .iter()
                .filter(|e| e["type"] == "response.output_audio.delta")
                .count(),
            1
        );
    }

    fn usage(input: u64, output: u64) -> Usage {
        Usage {
            input_audio: input,
            output_audio: output,
            ..Usage::default()
        }
    }

    fn done(client: &[String]) -> Vec<Value> {
        parse(client)
            .into_iter()
            .filter(|e| e["type"] == "response.done")
            .collect()
    }

    #[tokio::test(start_paused = true)]
    async fn input_reported_before_a_response_is_its_and_output_after_its_end_too() {
        let mut responses = Responses::default();
        let mut client = Vec::new();
        // The user's words, counted before the answer starts.
        responses.add_usage(&mut client, usage(50, 0), Report::Running);
        assert!(client.is_empty());
        responses.audio(&mut client, "AAAA".into());
        responses.end(&mut client, Ending::Completed);
        // Output reported after the end is gathered; input then is the
        // next turn's.
        responses.add_usage(&mut client, usage(9, 30), Report::Running);
        assert!(done(&client).is_empty());
        tokio::time::advance(USAGE_GRACE).await;
        responses.on_deadline(&mut client);
        let first = done(&client).pop().unwrap();
        assert_eq!(first["response"]["usage"]["input_tokens"], 50);
        assert_eq!(first["response"]["usage"]["output_tokens"], 30);
        let mut client = Vec::new();
        responses.audio(&mut client, "AAAA".into());
        responses.end(&mut client, Ending::Completed);
        responses.add_usage(&mut client, usage(0, 4), Report::Final);
        let second = done(&client).pop().unwrap();
        assert_eq!(second["response"]["usage"]["input_tokens"], 9);
        assert_eq!(second["response"]["usage"]["output_tokens"], 4);
    }

    #[tokio::test(start_paused = true)]
    async fn a_response_settled_unknown_never_lends_its_late_usage() {
        let mut responses = Responses::default();
        let mut client = Vec::new();
        responses.audio(&mut client, "AAAA".into());
        responses.end(&mut client, Ending::Completed);
        tokio::time::advance(USAGE_GRACE).await;
        responses.on_deadline(&mut client);
        assert!(done(&client)[0]["response"]["usage"].is_null());
        // Its usage, late, with no response under way: dropped (output),
        // its input part left for the next response.
        responses.add_usage(&mut client, usage(10, 20), Report::Final);
        responses.add_usage(&mut client, usage(5, 6), Report::Running);
        assert_eq!(done(&client).len(), 1);
        // The next response's usage is its own, whatever came before.
        let mut client = Vec::new();
        responses.audio(&mut client, "AAAA".into());
        responses.end(&mut client, Ending::Completed);
        responses.add_usage(&mut client, usage(3, 4), Report::Final);
        let reported = &done(&client)[0]["response"]["usage"];
        assert_eq!(reported["input_tokens"], 8);
        assert_eq!(reported["output_tokens"], 4);
        // And after a response settled with usage, nothing is dropped.
        let mut client = Vec::new();
        responses.add_usage(&mut client, usage(1, 2), Report::Final);
        assert_eq!(done(&client)[0]["response"]["usage"]["total_tokens"], 3);
    }

    #[tokio::test(start_paused = true)]
    async fn a_response_that_overtakes_an_ended_one_never_loses_its_usage() {
        let mut responses = Responses::default();
        let mut client = Vec::new();
        // The first ends and waits for its usage; the next starts before
        // any comes (the user spoke again at once).
        responses.audio(&mut client, "AAAA".into());
        responses.end(&mut client, Ending::Completed);
        responses.start(&mut client);
        assert!(done(&client).is_empty());
        // Output reported before the new one says anything is the first's;
        // input is the new one's.
        responses.add_usage(&mut client, usage(4, 6), Report::Running);
        responses.audio(&mut client, "AAAA".into());
        responses.add_usage(&mut client, usage(0, 9), Report::Running);
        tokio::time::advance(USAGE_GRACE).await;
        responses.on_deadline(&mut client);
        let first = done(&client).pop().unwrap();
        assert_eq!(first["response"]["usage"]["output_tokens"], 6);
        assert_eq!(first["response"]["usage"]["input_tokens"], 0);
        responses.end(&mut client, Ending::Completed);
        responses.add_usage(&mut client, usage(0, 1), Report::Running);
        tokio::time::advance(USAGE_GRACE).await;
        responses.on_deadline(&mut client);
        let second = done(&client).pop().unwrap();
        assert_eq!(second["response"]["usage"]["input_tokens"], 4);
        assert_eq!(second["response"]["usage"]["output_tokens"], 10);

        // One overtaken with no usage at all settles unknown; the one that
        // overtook it still gets its own.
        let mut client = Vec::new();
        responses.audio(&mut client, "AAAA".into());
        responses.end(&mut client, Ending::Completed);
        responses.audio(&mut client, "BBBB".into());
        tokio::time::advance(USAGE_GRACE).await;
        responses.on_deadline(&mut client);
        assert!(done(&client)[0]["response"]["usage"].is_null());
        responses.end(&mut client, Ending::Completed);
        responses.add_usage(&mut client, usage(2, 3), Report::Final);
        assert_eq!(done(&client)[1]["response"]["usage"]["total_tokens"], 5);
    }

    #[test]
    fn a_response_may_not_ask_for_other_settings_than_the_sessions() {
        let session = json!({"instructions": "Be brief.", "max_output_tokens": 500,
            "audio": {"output": {"voice": "kore"}},
            "tools": [{"type": "function", "name": "clock", "parameters": {"type": "object"}}]});
        let config = SessionConfig::default()
            .apply(session.as_object().unwrap(), &abilities())
            .unwrap();
        let check =
            |response: Value| config.per_response(response.as_object().unwrap(), &abilities());
        // What equals the session's is fine; so is the cap the session
        // layer fills in, at or above the session's.
        for fine in [
            json!({}),
            json!({"instructions": "Be brief.", "conversation": "auto", "metadata": null}),
            json!({"audio": {"output": {"voice": "Kore", "format": {"type": "audio/pcm", "rate": 24000}}}}),
            json!({"output_modalities": ["audio"], "tool_choice": "auto"}),
            json!({"tools": [{"type": "function", "name": "clock", "parameters": {"type": "object"}}]}),
            json!({"max_output_tokens": 500}),
            json!({"max_output_tokens": 1000}),
            json!({"max_output_tokens": "inf"}),
        ] {
            assert!(check(fine.clone()).is_ok(), "{fine}");
        }
        for refused in [
            json!({"instructions": "Shout."}),
            json!({"audio": {"output": {"voice": "puck"}}}),
            json!({"audio": {"output": {"format": {"type": "audio/pcmu"}}}}),
            json!({"output_modalities": ["text"]}),
            json!({"tools": []}),
            json!({"tool_choice": "none"}),
            json!({"tool_choice": "required"}),
            json!({"max_output_tokens": 10}),
            json!({"conversation": "none"}),
            json!({"input": []}),
            json!({"prompt": {"id": "p"}}),
            json!({"metadata": {"k": "v"}}),
            json!({"temperature": 0.5}),
        ] {
            assert!(check(refused.clone()).is_err(), "{refused}");
        }
        // An OpenAI voice is the provider's default either way.
        let default = SessionConfig::default();
        assert!(
            default
                .per_response(
                    json!({"audio": {"output": {"voice": "alloy"}}})
                        .as_object()
                        .unwrap(),
                    &abilities()
                )
                .is_ok()
        );
    }

    #[test]
    fn input_reported_in_the_grace_settles_when_the_provider_closes() {
        let mut responses = Responses::default();
        let mut client = Vec::new();
        responses.audio(&mut client, "AAAA".into());
        responses.end(&mut client, Ending::Completed);
        // The answer's output and the next user's words, then the end.
        responses.add_usage(&mut client, usage(7, 30), Report::Running);
        responses.closed(&mut client);
        let done = done(&client);
        assert_eq!(done.len(), 2);
        assert_eq!(done[0]["response"]["usage"]["output_tokens"], 30);
        assert_eq!(done[0]["response"]["usage"]["input_tokens"], 0);
        assert_eq!(done[1]["response"]["usage"]["input_tokens"], 7);
        assert_eq!(done[1]["response"]["usage"]["output_tokens"], 0);

        // Likewise after an ended response that got no usage at all.
        let mut responses = Responses::default();
        let mut client = Vec::new();
        responses.audio(&mut client, "AAAA".into());
        responses.end(&mut client, Ending::Completed);
        responses.add_usage(&mut client, usage(5, 0), Report::Running);
        responses.closed(&mut client);
        let done = self::done(&client);
        assert!(done[0]["response"]["usage"].is_null());
        assert_eq!(done[1]["response"]["usage"]["input_tokens"], 5);
    }

    #[test]
    fn an_interim_charge_is_known_even_when_zero() {
        let mut responses = Responses::default();
        let mut client = Vec::new();
        responses.function_call(&mut client, "c1", "clock", "{}");
        responses.add_usage(&mut client, Usage::default(), Report::Interim);
        responses.end(&mut client, Ending::Completed);
        responses.start(&mut client);
        responses.closed(&mut client);
        let first = done(&client).pop().unwrap();
        assert_eq!(first["response"]["usage"]["total_tokens"], 0);
    }

    #[test]
    fn output_with_no_response_and_input_left_at_the_end_are_settled() {
        let mut responses = Responses::default();
        let mut client = Vec::new();
        // Output reported with no response: a response of its own.
        responses.add_usage(&mut client, usage(5, 6), Report::Final);
        let kinds: Vec<_> = parse(&client)
            .iter()
            .map(|e| e["type"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(kinds, ["response.created", "response.done"]);
        assert_eq!(done(&client)[0]["response"]["usage"]["total_tokens"], 11);
        // Input no response took, when the provider's session ends.
        let mut client = Vec::new();
        responses.add_usage(&mut client, usage(8, 0), Report::Running);
        assert!(client.is_empty());
        responses.closed(&mut client);
        assert_eq!(done(&client)[0]["response"]["usage"]["input_tokens"], 8);
        // An ended response finishes with what it gathered.
        let mut client = Vec::new();
        responses.audio(&mut client, "AAAA".into());
        responses.add_usage(&mut client, usage(1, 1), Report::Running);
        responses.end(&mut client, Ending::Completed);
        responses.closed(&mut client);
        assert_eq!(done(&client)[0]["response"]["usage"]["total_tokens"], 2);
    }

    /// Nova Sonic, live (2026-12-02): the running totals count the answer's
    /// first text tokens before its first content starts.
    #[test]
    fn running_output_before_a_response_starts_is_that_responses() {
        let mut responses = Responses::default();
        let mut client = Vec::new();
        responses.add_usage(&mut client, usage(612, 0), Report::Running);
        responses.add_usage(&mut client, usage(0, 36), Report::Running);
        assert!(client.is_empty(), "no response yet: {client:?}");
        responses.transcript(&mut client, "Got it.");
        responses.audio(&mut client, "AAAA".into());
        responses.add_usage(&mut client, usage(0, 20), Report::Running);
        responses.end(&mut client, Ending::Completed);
        responses.closed(&mut client);
        let events = parse(&client);
        assert_eq!(
            events
                .iter()
                .filter(|e| e["type"] == "response.created")
                .count(),
            1
        );
        let finished = done(&client);
        assert_eq!(finished.len(), 1);
        assert_eq!(finished[0]["response"]["usage"]["input_tokens"], 612);
        assert_eq!(finished[0]["response"]["usage"]["output_tokens"], 56);

        // With no response after it, it settles on its own when the
        // provider's session ends.
        let mut responses = Responses::default();
        let mut client = Vec::new();
        responses.add_usage(&mut client, usage(3, 4), Report::Running);
        assert!(client.is_empty());
        responses.closed(&mut client);
        assert_eq!(done(&client)[0]["response"]["usage"]["total_tokens"], 7);
    }

    #[test]
    fn a_new_response_overtakes_the_one_that_ended() {
        let mut responses = Responses::default();
        let mut client = Vec::new();
        responses.audio(&mut client, "AAAA".into());
        responses.end(&mut client, Ending::Interrupted);
        responses.audio(&mut client, "BBBB".into());
        // The first finishes apart, here as the provider's session ends.
        responses.closed(&mut client);
        let events = parse(&client);
        let done = events
            .iter()
            .find(|e| e["type"] == "response.done")
            .unwrap();
        assert_eq!(
            done["response"]["status_details"]["reason"],
            "turn_detected"
        );
        assert_eq!(
            events
                .iter()
                .filter(|e| e["type"] == "response.created")
                .count(),
            2
        );
    }
}
