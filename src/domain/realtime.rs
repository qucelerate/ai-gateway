//! Realtime voice sessions (D-039): the OpenAI Realtime events the gateway
//! reads, checks and rewrites, the usage a response reports, and the bounds
//! a session is held to. No I/O.
//!
//! The gateway passes OpenAI Realtime (GA) events through unchanged, with
//! these exceptions:
//!
//! - `session.update` and `response.create` may not raise the output cap
//!   past the route's: one that omits it, or sends `"inf"`, is rewritten to
//!   the cap; one above it is refused.
//! - Function tools in either need the route's `tools` capability.
//! - A client event larger than [`MAX_CLIENT_EVENT_BYTES`], or that is not
//!   a JSON object with a `type`, is refused.
//!
//! A refused event is not forwarded; the client gets an `error` event (see
//! [`error_event`]) naming the gateway's code and the refused event's id.

use serde_json::{Map, Value, json};

/// The largest client event the gateway reads (1 MiB): about 10 s of 24 kHz
/// PCM16 audio in one `input_audio_buffer.append`. A larger one is refused
/// with `realtime_event_too_large`; the socket itself closes (1009) at
/// [`MAX_CLIENT_MESSAGE_BYTES`].
pub const MAX_CLIENT_EVENT_BYTES: usize = 1024 * 1024;

/// The largest WebSocket message the gateway accepts from a client (2 MiB),
/// above which the socket closes with 1009 (message too big).
pub const MAX_CLIENT_MESSAGE_BYTES: usize = 2 * 1024 * 1024;

/// The subprotocol a session speaks, which the gateway selects.
pub const SUBPROTOCOL: &str = "realtime";

/// The prefix of the subprotocol a browser sends its client secret in:
/// `gateway-client-secret.<secret>`.
pub const SECRET_SUBPROTOCOL_PREFIX: &str = "gateway-client-secret.";

/// The prefix of a client secret.
pub const SECRET_PREFIX: &str = "gwrt_";

/// A client secret's default and bounds of life, in seconds.
pub const SECRET_DEFAULT_SECONDS: u32 = 60;
pub const SECRET_MIN_SECONDS: u32 = 10;
pub const SECRET_MAX_SECONDS: u32 = 600;

/// Tokens held for what a response's input carries beyond what the gateway
/// counts: the provider's own framing of instructions, tools and turns.
pub const BASE_INPUT_TOKENS: u64 = 1024;

/// Input audio tokens per second the gateway holds, as for audio in chat
/// (D-038): more than OpenAI's realtime models count.
pub const AUDIO_TOKENS_PER_SECOND: u64 = crate::domain::media::AUDIO_TOKENS_PER_SECOND;

/// Close codes the gateway sends: 1000 when either side ends the session
/// or it reaches its longest duration, 1008 when a budget or rate limit
/// refuses the next response, 1011 when the provider or the gateway fails.
pub const CLOSE_NORMAL: u16 = 1000;
pub const CLOSE_POLICY: u16 = 1008;
pub const CLOSE_ERROR: u16 = 1011;

/// The error codes of the `error` events the gateway sends.
pub mod codes {
    /// The event is not a JSON object with a string `type`.
    pub const EVENT_INVALID: &str = "realtime_event_invalid";
    /// The event is larger than [`super::MAX_CLIENT_EVENT_BYTES`].
    pub const EVENT_TOO_LARGE: &str = "realtime_event_too_large";
    /// The event asks for more output tokens than the route's cap.
    pub const OUTPUT_CAP_EXCEEDED: &str = "realtime_output_cap_exceeded";
    /// The event sets tools and the route does not take them.
    pub const TOOLS_UNSUPPORTED: &str = "tools_unsupported";
    /// The session reached its longest duration.
    pub const SESSION_EXPIRED: &str = "realtime_session_expired";
    /// The provider's socket failed or closed abnormally.
    pub const PROVIDER_FAILURE: &str = "provider_failure";
    /// The event asks for something the provider's protocol has no
    /// equivalent of (Gemini Live, Amazon Nova Sonic): an audio format
    /// other than PCM16 at 24 kHz, a voice it lacks, settings changed after
    /// the conversation started, and the like.
    pub const OPTION_UNSUPPORTED: &str = "realtime_option_unsupported";
}

/// The wire dialect of the upstream: OpenAI's GA Realtime API, or the beta
/// one an Azure OpenAI preview API version speaks. Clients speak GA; the
/// gateway reads both.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Dialect {
    #[default]
    Ga,
    Beta,
}

/// What a session may do, from its route.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SessionRules {
    /// The most output tokens one response may make.
    pub output_cap: u32,
    /// Whether the route takes function tools.
    pub tools: bool,
    /// Input tokens per byte of text, the route's bound.
    pub tokens_per_byte: u32,
}

/// An event refused before it reached the provider: the gateway's code and
/// why, for the client's `error` event.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Refusal {
    pub code: &'static str,
    pub message: String,
    /// The refused event's `event_id`, where it had one.
    pub event_id: Option<String>,
}

/// What the gateway does with a client event.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ClientAction {
    /// The text to forward (rewritten where needed).
    pub text: String,
    /// Whether the event asks for a response, which needs a reservation
    /// before it is forwarded.
    pub creates_response: bool,
}

/// What the gateway knows of the conversation, to bound the next
/// response's input.
#[derive(Clone, Debug, Default)]
pub struct Conversation {
    /// The last response's input and output tokens: the conversation it
    /// leaves, which the next response reads (less what the provider
    /// truncates).
    prior: u64,
    /// Tokens added since the last response started: audio appended, items
    /// created.
    pending: u64,
    /// `pending` when the response under way started; what remains after it
    /// is the next response's.
    pending_at_start: u64,
    /// The session's instructions and tools, which every response reads.
    session: u64,
    /// Bytes per second of the input audio format.
    audio_bytes_per_second: u64,
}

impl Conversation {
    pub fn new() -> Self {
        Self {
            audio_bytes_per_second: PCM_BYTES_PER_SECOND,
            ..Self::default()
        }
    }

    /// The most input tokens the next response may read, by what the
    /// gateway has seen, before the route's per-response bound.
    pub fn input_estimate(&self) -> u64 {
        self.prior
            .saturating_add(self.pending)
            .saturating_add(self.session)
            .saturating_add(BASE_INPUT_TOKENS)
    }

    /// A response started: what was added so far is its input.
    pub fn response_started(&mut self) {
        self.pending_at_start = self.pending;
    }

    /// A response ended having read `input` and written `output` tokens.
    pub fn response_done(&mut self, input: u64, output: u64) {
        self.prior = input.saturating_add(output);
        self.pending = self.pending.saturating_sub(self.pending_at_start);
        self.pending_at_start = 0;
    }

    fn add_audio(&mut self, base64_len: usize) {
        // Decoded bytes, rounded up; then seconds of audio, rounded up.
        let bytes = (base64_len as u64).div_ceil(4).saturating_mul(3);
        let tokens = bytes
            .saturating_mul(AUDIO_TOKENS_PER_SECOND)
            .div_ceil(self.audio_bytes_per_second.max(1));
        self.pending = self.pending.saturating_add(tokens);
    }

    fn add_text(&mut self, bytes: usize, rules: &SessionRules) {
        self.pending = self
            .pending
            .saturating_add((bytes as u64).saturating_mul(u64::from(rules.tokens_per_byte)));
    }
}

/// 24 kHz 16-bit mono PCM, the default input format.
const PCM_BYTES_PER_SECOND: u64 = 48_000;
/// G.711 at 8 kHz, one byte a sample.
const G711_BYTES_PER_SECOND: u64 = 8_000;

/// Reads a client event: checks it, rewrites what it must, and counts what
/// it adds to the conversation.
pub fn client_event(
    text: &str,
    rules: &SessionRules,
    dialect: Dialect,
    conversation: &mut Conversation,
) -> Result<ClientAction, Refusal> {
    if text.len() > MAX_CLIENT_EVENT_BYTES {
        return Err(Refusal {
            code: codes::EVENT_TOO_LARGE,
            message: format!(
                "a client event may be at most {MAX_CLIENT_EVENT_BYTES} bytes; send audio in smaller appends"
            ),
            event_id: None,
        });
    }
    let Ok(Value::Object(mut event)) = serde_json::from_str::<Value>(text) else {
        return Err(invalid(None, "the event is not a JSON object"));
    };
    let event_id = event
        .get("event_id")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let Some(kind) = event.get("type").and_then(Value::as_str).map(str::to_owned) else {
        return Err(invalid(event_id, "the event has no string `type`"));
    };
    let refuse = |code: &'static str, message: String| Refusal {
        code,
        message,
        event_id: event_id.clone(),
    };
    match kind.as_str() {
        "session.update" => {
            let Some(Value::Object(session)) = event.get_mut("session") else {
                return Err(refuse(
                    codes::EVENT_INVALID,
                    "session.update needs a `session` object".into(),
                ));
            };
            check_tools(session, rules)
                .map_err(|message| refuse(codes::TOOLS_UNSUPPORTED, message))?;
            let field = match dialect {
                Dialect::Ga if !session.contains_key("max_response_output_tokens") => {
                    "max_output_tokens"
                }
                _ => "max_response_output_tokens",
            };
            cap_output(session, field, rules.output_cap)
                .map_err(|message| refuse(codes::OUTPUT_CAP_EXCEEDED, message))?;
            if let Some(rate) = audio_input_rate(session) {
                conversation.audio_bytes_per_second = rate;
            }
            // The instructions and tools every response reads, replaced
            // where the update sets them.
            let instructions = session
                .get("instructions")
                .and_then(Value::as_str)
                .map(str::len);
            let tools = session.get("tools").map(|tools| tools.to_string().len());
            if instructions.is_some() || tools.is_some() {
                let bytes = instructions.unwrap_or(0) + tools.unwrap_or(0);
                conversation.session =
                    (bytes as u64).saturating_mul(u64::from(rules.tokens_per_byte));
            }
            Ok(ClientAction {
                text: Value::Object(event).to_string(),
                creates_response: false,
            })
        }
        "response.create" => {
            let response = event
                .entry("response")
                .or_insert_with(|| Value::Object(Map::new()));
            let Value::Object(response) = response else {
                return Err(refuse(
                    codes::EVENT_INVALID,
                    "response.create's `response` must be an object".into(),
                ));
            };
            check_tools(response, rules)
                .map_err(|message| refuse(codes::TOOLS_UNSUPPORTED, message))?;
            // Both dialects name it so on a response.
            cap_output(response, "max_output_tokens", rules.output_cap)
                .map_err(|message| refuse(codes::OUTPUT_CAP_EXCEEDED, message))?;
            // Instructions and items of this response alone are its input.
            let extra = response
                .get("instructions")
                .and_then(Value::as_str)
                .map_or(0, str::len)
                + response
                    .get("input")
                    .map_or(0, |input| input.to_string().len());
            conversation.add_text(extra, rules);
            Ok(ClientAction {
                text: Value::Object(event).to_string(),
                creates_response: true,
            })
        }
        "input_audio_buffer.append" => {
            if let Some(audio) = event.get("audio").and_then(Value::as_str) {
                conversation.add_audio(audio.len());
            }
            Ok(ClientAction {
                text: text.to_owned(),
                creates_response: false,
            })
        }
        "conversation.item.create" => {
            if let Some(item) = event.get("item") {
                let mut audio = 0;
                count_audio(item, &mut audio);
                let text_bytes = item.to_string().len().saturating_sub(audio);
                conversation.add_audio(audio);
                conversation.add_text(text_bytes, rules);
            }
            Ok(ClientAction {
                text: text.to_owned(),
                creates_response: false,
            })
        }
        _ => Ok(ClientAction {
            text: text.to_owned(),
            creates_response: false,
        }),
    }
}

fn invalid(event_id: Option<String>, message: &str) -> Refusal {
    Refusal {
        code: codes::EVENT_INVALID,
        message: message.to_owned(),
        event_id,
    }
}

/// Refuses function tools where the route takes none.
fn check_tools(object: &Map<String, Value>, rules: &SessionRules) -> Result<(), String> {
    let sets_tools = object
        .get("tools")
        .and_then(Value::as_array)
        .is_some_and(|tools| !tools.is_empty());
    if sets_tools && !rules.tools {
        return Err("this model alias does not take tools: not every deployment it routes to is set to take them".into());
    }
    Ok(())
}

/// Holds `object[field]` to `cap`: absent or `"inf"` becomes the cap; a
/// number above it is refused, as is anything else.
fn cap_output(object: &mut Map<String, Value>, field: &str, cap: u32) -> Result<(), String> {
    match object.get(field) {
        None | Some(Value::Null) => {}
        Some(Value::String(value)) if value == "inf" => {}
        Some(Value::Number(number)) => match number.as_u64() {
            Some(value) if value >= 1 && value <= u64::from(cap) => return Ok(()),
            _ => {
                return Err(format!(
                    "`{field}` may be at most {cap}, this model alias's output cap"
                ));
            }
        },
        Some(_) => {
            return Err(format!(
                "`{field}` must be a number of tokens up to {cap}, or \"inf\""
            ));
        }
    }
    object.insert(field.to_owned(), json!(cap));
    Ok(())
}

/// The bytes per second of the input audio format `session` sets, if any:
/// GA's `audio.input.format.type` (`audio/pcm`, `audio/pcmu`, `audio/pcma`)
/// or beta's `input_audio_format` (`pcm16`, `g711_ulaw`, `g711_alaw`).
fn audio_input_rate(session: &Map<String, Value>) -> Option<u64> {
    let format = session
        .get("audio")
        .and_then(|audio| audio.get("input"))
        .and_then(|input| input.get("format"))
        .and_then(|format| format.get("type"))
        .or_else(|| session.get("input_audio_format"))
        .and_then(Value::as_str)?;
    Some(match format {
        "audio/pcmu" | "audio/pcma" | "g711_ulaw" | "g711_alaw" => G711_BYTES_PER_SECOND,
        _ => PCM_BYTES_PER_SECOND,
    })
}

/// Adds the length of every `audio` string under `value` to `total`.
fn count_audio(value: &Value, total: &mut usize) {
    match value {
        Value::Object(object) => {
            for (key, value) in object {
                match value {
                    Value::String(audio) if key == "audio" => *total += audio.len(),
                    other => count_audio(other, total),
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                count_audio(item, total);
            }
        }
        _ => {}
    }
}

/// The session update the gateway sends first, so the route's output cap
/// holds before any client event.
pub fn initial_session_update(dialect: Dialect, output_cap: u32) -> String {
    match dialect {
        Dialect::Ga => json!({
            "type": "session.update",
            "event_id": "gateway_output_cap",
            "session": {"type": "realtime", "max_output_tokens": output_cap},
        }),
        Dialect::Beta => json!({
            "type": "session.update",
            "event_id": "gateway_output_cap",
            "session": {"max_response_output_tokens": output_cap},
        }),
    }
    .to_string()
}

/// An OpenAI-shaped `error` event the gateway sends a client.
pub fn error_event(code: &str, message: &str, event_id: Option<&str>) -> String {
    json!({
        "type": "error",
        "event_id": format!("event_gateway_{}", uuid::Uuid::new_v4().simple()),
        "error": {
            "type": "invalid_request_error",
            "code": code,
            "message": message,
            "param": null,
            "event_id": event_id,
        },
    })
    .to_string()
}

/// The events of the provider the gateway acts on.
#[derive(Clone, Debug, PartialEq)]
pub enum ServerEvent {
    /// A response started.
    ResponseCreated { response_id: Option<String> },
    /// A response ended, with its usage where it reported one, its status
    /// and the text it said (its transcript, for audio).
    ResponseDone {
        response_id: Option<String>,
        status: Option<String>,
        usage: Option<RealtimeUsage>,
        transcript: String,
    },
    /// The user's speech, transcribed.
    InputTranscript(String),
    /// Anything else, forwarded as it is.
    Other,
}

/// A response's usage, as `response.done` reports it.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RealtimeUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cached_tokens: u64,
    pub input_audio_tokens: u64,
    pub cached_audio_tokens: u64,
    pub output_audio_tokens: u64,
}

impl RealtimeUsage {
    /// Audio input tokens not read from the cache, which the audio input
    /// price charges.
    pub fn uncached_audio_input(&self) -> u64 {
        self.input_audio_tokens
            .saturating_sub(self.cached_audio_tokens)
    }
}

/// Reads an event of the provider; an event the gateway cannot read is
/// `Other`.
pub fn server_event(text: &str) -> ServerEvent {
    let Ok(event) = serde_json::from_str::<Value>(text) else {
        return ServerEvent::Other;
    };
    let id = |response: Option<&Value>| {
        response
            .and_then(|response| response.get("id"))
            .and_then(Value::as_str)
            .map(str::to_owned)
    };
    match event.get("type").and_then(Value::as_str) {
        Some("response.created") => ServerEvent::ResponseCreated {
            response_id: id(event.get("response")),
        },
        Some("response.done") => {
            let response = event.get("response");
            ServerEvent::ResponseDone {
                response_id: id(response),
                status: response
                    .and_then(|response| response.get("status"))
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                usage: response
                    .and_then(|response| response.get("usage"))
                    .and_then(usage),
                transcript: response.map(transcript).unwrap_or_default(),
            }
        }
        Some("conversation.item.input_audio_transcription.completed") => {
            ServerEvent::InputTranscript(
                event
                    .get("transcript")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
            )
        }
        _ => ServerEvent::Other,
    }
}

/// `usage` of a `response.done`, or `None` where it lacks the totals or its
/// parts exceed them.
fn usage(value: &Value) -> Option<RealtimeUsage> {
    let number = |value: Option<&Value>, key: &str| {
        value
            .and_then(|value| value.get(key))
            .and_then(Value::as_u64)
    };
    let input_details = value.get("input_token_details");
    let cached_details = input_details.and_then(|details| details.get("cached_tokens_details"));
    let output_details = value.get("output_token_details");
    let usage = RealtimeUsage {
        input_tokens: number(Some(value), "input_tokens")?,
        output_tokens: number(Some(value), "output_tokens")?,
        cached_tokens: number(input_details, "cached_tokens").unwrap_or(0),
        input_audio_tokens: number(input_details, "audio_tokens").unwrap_or(0),
        cached_audio_tokens: number(cached_details, "audio_tokens").unwrap_or(0),
        output_audio_tokens: number(output_details, "audio_tokens").unwrap_or(0),
    };
    let consistent = usage.cached_tokens <= usage.input_tokens
        && usage.input_audio_tokens <= usage.input_tokens
        && usage.cached_audio_tokens <= usage.cached_tokens.min(usage.input_audio_tokens)
        && usage.output_audio_tokens <= usage.output_tokens;
    consistent.then_some(usage)
}

/// The text a response said: its text parts and its audio's transcripts,
/// never the audio.
fn transcript(response: &Value) -> String {
    let mut parts = Vec::new();
    for item in response
        .get("output")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        for part in item
            .get("content")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let text = match part.get("type").and_then(Value::as_str) {
                Some("output_text" | "text") => part.get("text"),
                Some("output_audio" | "audio") => part.get("transcript"),
                _ => None,
            };
            if let Some(text) = text.and_then(Value::as_str) {
                parts.push(text.to_owned());
            }
        }
        if item.get("type").and_then(Value::as_str) == Some("function_call") {
            if let (Some(name), Some(arguments)) = (
                item.get("name").and_then(Value::as_str),
                item.get("arguments").and_then(Value::as_str),
            ) {
                parts.push(format!("{name}({arguments})"));
            }
        }
    }
    parts.join("\n")
}

/// The `expires_in` a client secret asks for, in seconds: the default when
/// absent, else within the bounds.
pub fn secret_lifetime(expires_in: Option<u32>) -> Option<u32> {
    match expires_in {
        None => Some(SECRET_DEFAULT_SECONDS),
        Some(seconds) if (SECRET_MIN_SECONDS..=SECRET_MAX_SECONDS).contains(&seconds) => {
            Some(seconds)
        }
        Some(_) => None,
    }
}

/// The client secret a `Sec-WebSocket-Protocol` header offers, if any, and
/// whether it offers [`SUBPROTOCOL`].
pub fn offered_secret(protocols: &str) -> (Option<&str>, bool) {
    let mut secret = None;
    let mut realtime = false;
    for protocol in protocols.split(',').map(str::trim) {
        if protocol == SUBPROTOCOL {
            realtime = true;
        } else if let Some(value) = protocol.strip_prefix(SECRET_SUBPROTOCOL_PREFIX) {
            secret = Some(value);
        }
    }
    (secret, realtime)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rules(tools: bool) -> SessionRules {
        SessionRules {
            output_cap: 1000,
            tools,
            tokens_per_byte: 1,
        }
    }

    fn event(action: &ClientAction) -> Value {
        serde_json::from_str(&action.text).unwrap()
    }

    #[test]
    fn session_updates_are_held_to_the_cap() {
        let mut conversation = Conversation::new();
        let omitted = client_event(
            r#"{"type":"session.update","session":{"type":"realtime","instructions":"hi"}}"#,
            &rules(false),
            Dialect::Ga,
            &mut conversation,
        )
        .unwrap();
        assert_eq!(event(&omitted)["session"]["max_output_tokens"], 1000);
        assert!(!omitted.creates_response);
        let inf = client_event(
            r#"{"type":"session.update","session":{"max_output_tokens":"inf"}}"#,
            &rules(false),
            Dialect::Ga,
            &mut conversation,
        )
        .unwrap();
        assert_eq!(event(&inf)["session"]["max_output_tokens"], 1000);
        let under = client_event(
            r#"{"type":"session.update","session":{"max_output_tokens":10}}"#,
            &rules(false),
            Dialect::Ga,
            &mut conversation,
        )
        .unwrap();
        assert_eq!(event(&under)["session"]["max_output_tokens"], 10);
        let over = client_event(
            r#"{"type":"session.update","event_id":"e1","session":{"max_output_tokens":1001}}"#,
            &rules(false),
            Dialect::Ga,
            &mut conversation,
        )
        .unwrap_err();
        assert_eq!(over.code, codes::OUTPUT_CAP_EXCEEDED);
        assert_eq!(over.event_id.as_deref(), Some("e1"));
        let beta = client_event(
            r#"{"type":"session.update","session":{}}"#,
            &rules(false),
            Dialect::Beta,
            &mut conversation,
        )
        .unwrap();
        assert_eq!(event(&beta)["session"]["max_response_output_tokens"], 1000);
    }

    #[test]
    fn tools_need_the_capability() {
        let mut conversation = Conversation::new();
        let update =
            r#"{"type":"session.update","session":{"tools":[{"type":"function","name":"f"}]}}"#;
        assert_eq!(
            client_event(update, &rules(false), Dialect::Ga, &mut conversation)
                .unwrap_err()
                .code,
            codes::TOOLS_UNSUPPORTED
        );
        assert!(client_event(update, &rules(true), Dialect::Ga, &mut conversation).is_ok());
        let create =
            r#"{"type":"response.create","response":{"tools":[{"type":"function","name":"f"}]}}"#;
        assert_eq!(
            client_event(create, &rules(false), Dialect::Ga, &mut conversation)
                .unwrap_err()
                .code,
            codes::TOOLS_UNSUPPORTED
        );
        // An empty list sets none.
        assert!(
            client_event(
                r#"{"type":"session.update","session":{"tools":[]}}"#,
                &rules(false),
                Dialect::Ga,
                &mut conversation
            )
            .is_ok()
        );
    }

    #[test]
    fn response_create_is_capped_and_asks_for_a_response() {
        let mut conversation = Conversation::new();
        let bare = client_event(
            r#"{"type":"response.create"}"#,
            &rules(false),
            Dialect::Ga,
            &mut conversation,
        )
        .unwrap();
        assert!(bare.creates_response);
        assert_eq!(event(&bare)["response"]["max_output_tokens"], 1000);
        assert_eq!(
            client_event(
                r#"{"type":"response.create","response":{"max_output_tokens":5000}}"#,
                &rules(false),
                Dialect::Ga,
                &mut conversation
            )
            .unwrap_err()
            .code,
            codes::OUTPUT_CAP_EXCEEDED
        );
    }

    #[test]
    fn malformed_and_oversized_events_are_refused() {
        let mut conversation = Conversation::new();
        for text in ["[]", "{}", "not json", r#"{"type":3}"#] {
            assert_eq!(
                client_event(text, &rules(false), Dialect::Ga, &mut conversation)
                    .unwrap_err()
                    .code,
                codes::EVENT_INVALID
            );
        }
        let huge = format!(
            r#"{{"type":"input_audio_buffer.append","audio":"{}"}}"#,
            "A".repeat(MAX_CLIENT_EVENT_BYTES)
        );
        assert_eq!(
            client_event(&huge, &rules(false), Dialect::Ga, &mut conversation)
                .unwrap_err()
                .code,
            codes::EVENT_TOO_LARGE
        );
        // Other events pass unchanged.
        let other = r#"{"type":"input_audio_buffer.commit","event_id":"x"}"#;
        assert_eq!(
            client_event(other, &rules(false), Dialect::Ga, &mut conversation)
                .unwrap()
                .text,
            other
        );
    }

    #[test]
    fn the_estimate_grows_with_audio_and_resets_to_what_a_response_read() {
        let mut conversation = Conversation::new();
        assert_eq!(conversation.input_estimate(), BASE_INPUT_TOKENS);
        // One second of 24 kHz PCM16: 48000 bytes, 64000 base64 characters.
        let append = format!(
            r#"{{"type":"input_audio_buffer.append","audio":"{}"}}"#,
            "A".repeat(64_000)
        );
        client_event(&append, &rules(false), Dialect::Ga, &mut conversation).unwrap();
        assert_eq!(
            conversation.input_estimate(),
            BASE_INPUT_TOKENS + AUDIO_TOKENS_PER_SECOND
        );
        conversation.response_started();
        client_event(&append, &rules(false), Dialect::Ga, &mut conversation).unwrap();
        conversation.response_done(100, 50);
        // The audio appended while it ran is the next response's.
        assert_eq!(
            conversation.input_estimate(),
            150 + AUDIO_TOKENS_PER_SECOND + BASE_INPUT_TOKENS
        );
        // G.711 carries a second in 8000 bytes (7998 here, which rounds up).
        client_event(
            r#"{"type":"session.update","session":{"audio":{"input":{"format":{"type":"audio/pcmu"}}}}}"#,
            &rules(false),
            Dialect::Ga,
            &mut conversation,
        )
        .unwrap();
        conversation.response_started();
        conversation.response_done(0, 0);
        let g711 = format!(
            r#"{{"type":"input_audio_buffer.append","audio":"{}"}}"#,
            "A".repeat(10_664)
        );
        client_event(&g711, &rules(false), Dialect::Ga, &mut conversation).unwrap();
        assert_eq!(
            conversation.input_estimate(),
            AUDIO_TOKENS_PER_SECOND + BASE_INPUT_TOKENS
        );
    }

    #[test]
    fn response_done_reports_usage_and_transcript() {
        let done = r#"{"type":"response.done","response":{"id":"resp_1","status":"completed",
            "output":[{"type":"message","content":[{"type":"output_audio","transcript":"hello"},{"type":"output_text","text":"there"}]}],
            "usage":{"total_tokens":180,"input_tokens":100,"output_tokens":80,
              "input_token_details":{"text_tokens":40,"audio_tokens":60,"cached_tokens":30,
                "cached_tokens_details":{"text_tokens":20,"audio_tokens":10}},
              "output_token_details":{"text_tokens":20,"audio_tokens":60}}}}"#;
        let ServerEvent::ResponseDone {
            response_id,
            status,
            usage,
            transcript,
        } = server_event(done)
        else {
            panic!("not a response.done");
        };
        assert_eq!(response_id.as_deref(), Some("resp_1"));
        assert_eq!(status.as_deref(), Some("completed"));
        let usage = usage.unwrap();
        assert_eq!(usage.input_tokens, 100);
        assert_eq!(usage.cached_tokens, 30);
        assert_eq!(usage.uncached_audio_input(), 50);
        assert_eq!(usage.output_audio_tokens, 60);
        assert_eq!(transcript, "hello\nthere");
        // Without usage, or with parts over their totals, there is none.
        let ServerEvent::ResponseDone { usage, .. } =
            server_event(r#"{"type":"response.done","response":{"id":"r"}}"#)
        else {
            panic!()
        };
        assert!(usage.is_none());
        let ServerEvent::ResponseDone { usage, .. } = server_event(
            r#"{"type":"response.done","response":{"usage":{"input_tokens":1,"output_tokens":1,"output_token_details":{"audio_tokens":5}}}}"#,
        ) else {
            panic!()
        };
        assert!(usage.is_none());
        assert_eq!(
            server_event(r#"{"type":"response.created","response":{"id":"r2"}}"#),
            ServerEvent::ResponseCreated {
                response_id: Some("r2".into())
            }
        );
        assert_eq!(server_event("nonsense"), ServerEvent::Other);
    }

    #[test]
    fn subprotocols_carry_the_secret() {
        assert_eq!(
            offered_secret("realtime, gateway-client-secret.gwrt_abc"),
            (Some("gwrt_abc"), true)
        );
        assert_eq!(offered_secret("realtime"), (None, true));
        assert_eq!(offered_secret("other"), (None, false));
    }

    #[test]
    fn secret_lifetimes_are_bounded() {
        assert_eq!(secret_lifetime(None), Some(60));
        assert_eq!(secret_lifetime(Some(10)), Some(10));
        assert_eq!(secret_lifetime(Some(600)), Some(600));
        assert_eq!(secret_lifetime(Some(9)), None);
        assert_eq!(secret_lifetime(Some(601)), None);
    }

    #[test]
    fn error_events_are_openai_shaped() {
        let value: Value =
            serde_json::from_str(&error_event("quota_exceeded", "no", Some("e"))).unwrap();
        assert_eq!(value["type"], "error");
        assert_eq!(value["error"]["code"], "quota_exceeded");
        assert_eq!(value["error"]["event_id"], "e");
    }
}
