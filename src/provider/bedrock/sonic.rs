//! Realtime sessions on Amazon Nova Sonic (D-039): Bedrock's
//! `InvokeModelWithBidirectionalStream`, an HTTP/2 request whose body and
//! response are AWS event streams, translated to and from OpenAI's GA
//! Realtime events.
//!
//! The request is signed with SigV4 for a streaming payload, and each event
//! the gateway sends is signed in turn, chained to the signature before it
//! (`aws::EventSigner`). Each Nova event travels as the base64 `bytes` of a
//! `chunk` event. Nova Sonic hears and speaks PCM16 at 24 kHz, as OpenAI's
//! events carry it, and takes turns itself; its session is set up once, by
//! `sessionStart` and `promptStart` (the voice, the output cap, tools) and
//! the system prompt, when the first event that needs the model arrives.
//! Bedrock answers the request only once events flow, so its refusals (a
//! role without access, a model not in the region) reach the session after
//! it opened, as an `error` event and a 1011 close, before any response.
//!
//! A response starts at the model's first assistant content (its speech or
//! a tool call) and ends at a content that ends the turn (`END_TURN` or
//! `TOOL_USE`, on its speech, its settled text or a tool call), an
//! interruption, or `completionEnd`. Nova reports usage as running session
//! totals, by speech and text in and out; what each report adds is
//! attributed by `ga::Responses`: input reported before a response starts
//! is that response's, and output reported within the grace after its end
//! is too. Running totals cannot be split by response: output reported
//! once the next response started speaking is that response's, even if
//! some of it was the last's.
//!
//! Seen live (Nova 2 Sonic, us-east-1, 2026-12-02): an answer arrives as
//! pairs of `SPECULATIVE` text and speech contents, each ending
//! `PARTIAL_TURN` but the last speech, which ends `END_TURN`; the settled
//! (`FINAL`) text follows about three seconds later, also `END_TURN`, and
//! the last usage report a few seconds after that. The running totals count
//! the answer's first text tokens before its first content starts, so
//! output reported with no response waits for the next one (`ga::Report::Running`).
//! The code ends a response on `END_TURN` or `TOOL_USE` on a speech, settled
//! text or tool content, or on `completionEnd`, whichever comes first.
//!
//! A deployment's model may be a foundation-model ARN in another region
//! (`arn:aws:bedrock:us-east-1::foundation-model/amazon.nova-2-sonic-v1:0`):
//! the session then goes to that region's runtime, so a Bedrock account
//! whose region lacks Nova Sonic can still serve it.

use std::collections::{HashMap, VecDeque};

use base64::Engine as _;
use bytes::Bytes;
use futures::{SinkExt, StreamExt};
use reqwest::{Url, header};
use serde_json::{Map, Value, json};
use tokio::time::Instant;

use super::{
    AWS_SERVICE, BedrockAdapter, PROVIDER, crc32, network_error, percent_encode_path_segment,
    protocol_error, stream_exception_error,
};
use crate::{
    aws::{EventSigner, STREAMING_EVENTS, SignedRequest},
    domain::{
        inference::{InferenceContext, ProviderError, ProviderErrorCategory},
        realtime::error_event,
    },
    provider::realtime::{
        RealtimeConnection,
        bridge::{self, Inbound, Outbox, Translator},
        ga::{
            self, Abilities, Ending, MAX_PENDING_TEXT_BYTES, Report, Responses, SessionConfig,
            Usage,
        },
        unavailable,
    },
};

/// Events the gateway has signed and the request body not yet sent.
const BODY_CHANNEL: usize = 16;
/// The largest event Bedrock may send, and the most a response buffers.
const MAX_EVENT_BYTES: usize = 16 * 1024 * 1024;
/// Audio goes in pieces of at most this many bytes (about 0.34 s).
const AUDIO_PIECE_BYTES: usize = 16 * 1024;
/// Tool calls awaiting their output, and output contents tracked, at most.
const MAX_TRACKED: usize = 64;
/// Nova Sonic's voice when the client names none of its own.
const DEFAULT_VOICE: &str = "matthew";

const VOICES: [&str; 17] = [
    "amy", "ambre", "arjun", "beatrice", "carlos", "carolina", "florian", "greta", "kiara",
    "lennart", "leo", "lorenzo", "lupe", "matthew", "olivia", "tiffany", "tina",
];

fn voice(name: &str) -> Option<&'static str> {
    VOICES
        .iter()
        .find(|voice| voice.eq_ignore_ascii_case(name))
        .copied()
}

const ABILITIES: Abilities = Abilities {
    provider: "Nova Sonic",
    manual_turns: false,
    uninterrupted: false,
    voice,
};

/// The model id, the region and the URL a session for `model` goes to: the
/// adapter's region and runtime, or, for a foundation-model ARN naming
/// another region, that region's runtime (only where the adapter uses
/// AWS's own endpoint: an endpoint override serves its own region).
fn target(
    base_url: &Url,
    region: &str,
    model: &str,
) -> Result<(String, String, Url), ProviderError> {
    let refuse = || ProviderError::not_sent(ProviderErrorCategory::InvalidRequest);
    if model.is_empty() || model.contains(['?', '#', ' ', '\n', '\r']) {
        return Err(refuse());
    }
    let mut base = base_url.clone();
    let (id, region) = match foundation_model_arn(model) {
        Some((arn_region, id)) if arn_region != region => {
            let host = base.host_str().unwrap_or("");
            let suffix = host
                .strip_prefix(&format!("bedrock-runtime.{region}."))
                .ok_or_else(refuse)?;
            let host = format!("bedrock-runtime.{arn_region}.{suffix}");
            base.set_host(Some(&host)).map_err(|_| refuse())?;
            (id.to_owned(), arn_region.to_owned())
        }
        Some((_, id)) => (id.to_owned(), region.to_owned()),
        None => (model.to_owned(), region.to_owned()),
    };
    let url = base
        .join(&format!(
            "model/{}/invoke-with-bidirectional-stream",
            percent_encode_path_segment(&id)
        ))
        .map_err(|_| refuse())?;
    Ok((id, region, url))
}

/// The region and model id of `arn:<partition>:bedrock:<region>::foundation-model/<id>`.
fn foundation_model_arn(model: &str) -> Option<(&str, &str)> {
    let mut parts = model.splitn(6, ':');
    let (arn, _partition, service, region, _account, resource) = (
        parts.next()?,
        parts.next()?,
        parts.next()?,
        parts.next()?,
        parts.next()?,
        parts.next()?,
    );
    let id = resource.strip_prefix("foundation-model/")?;
    let region_ok = !region.is_empty()
        && region
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    (arn == "arn" && service == "bedrock" && region_ok && !id.is_empty()).then_some((region, id))
}

/// Opens a Nova Sonic session for the context's model: the signed request
/// starts on a task of its own, and Bedrock's answer is read by the bridge.
pub(super) async fn connect(
    adapter: &BedrockAdapter,
    context: &InferenceContext,
) -> Result<RealtimeConnection, ProviderError> {
    let (_, region, url) = target(
        &adapter.base_url,
        &adapter.region,
        context.deployment.model(),
    )?;
    let credentials = adapter.credentials().await?;
    let amz_date = crate::aws::amz_date_now();
    let content_type = "application/vnd.amazon.eventstream";
    let (signed, signer) = crate::aws::sign_streaming(
        &credentials,
        &region,
        AWS_SERVICE,
        &SignedRequest {
            method: "POST",
            url: &url,
            headers: &[
                ("content-type", content_type),
                ("x-amz-content-sha256", STREAMING_EVENTS),
            ],
            body: b"",
        },
        &amz_date,
    )
    .map_err(|_| ProviderError::not_sent(ProviderErrorCategory::Internal))?;
    let (body_tx, body_rx) = futures::channel::mpsc::channel::<Bytes>(BODY_CHANNEL);
    let mut request = adapter
        .bidi_client
        .post(url)
        .header(header::CONTENT_TYPE, content_type)
        .header("x-amz-content-sha256", STREAMING_EVENTS)
        .body(reqwest::Body::wrap_stream(
            body_rx.map(Ok::<_, std::io::Error>),
        ));
    for (name, value) in signed {
        request = request.header(name, value);
    }
    // Sent on a task of its own, so the body flows while the bridge writes
    // events (Bedrock answers only once they arrive); aborted with the
    // session's end however that comes.
    let response = AbortOnDrop(tokio::spawn(request.send()));
    let sink = futures::sink::unfold(
        (body_tx, Some(signer)),
        |(mut body, mut signer), event: Value| async move {
            let Some(chunk_signer) = signer.as_mut() else {
                // The stream's end was sent: nothing more goes.
                return Err(unavailable(PROVIDER));
            };
            let frame = if event.is_null() {
                // The stream's end: an empty signed event.
                let frame = sign_event(chunk_signer, &[]);
                signer = None;
                frame
            } else {
                sign_event(chunk_signer, &chunk(&event))
            };
            body.send(Bytes::from(frame))
                .await
                .map_err(|_| unavailable(PROVIDER))?;
            if signer.is_none() {
                body.close_channel();
            }
            Ok((body, signer))
        },
    );
    let max = adapter.max_response_bytes.max(MAX_EVENT_BYTES);
    let stream = async_stream::stream! {
        let mut response = response;
        let response = match (&mut response.0).await {
            Ok(Ok(response)) => response,
            Ok(Err(error)) => {
                yield Err(network_error(error).with_provider(PROVIDER));
                return;
            }
            Err(_) => {
                yield Err(unavailable(PROVIDER));
                return;
            }
        };
        if !response.status().is_success() {
            yield Err(adapter_error(response).await);
            return;
        }
        let request_id = response
            .headers()
            .get("x-amzn-requestid")
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        let mut bytes = response.bytes_stream();
        let mut pending: Vec<u8> = Vec::new();
        loop {
            match decode(&pending, request_id.as_deref()) {
                Err(error) => {
                    yield Err(error);
                    return;
                }
                Ok(Some((event, used))) => {
                    pending.drain(..used);
                    if let Some(event) = event {
                        yield Ok(Inbound::Event(event));
                    }
                    continue;
                }
                Ok(None) => {}
            }
            match bytes.next().await {
                Some(Ok(chunk)) => {
                    if pending.len() + chunk.len() > max {
                        yield Err(protocol_error().with_provider(PROVIDER));
                        return;
                    }
                    pending.extend_from_slice(&chunk);
                }
                Some(Err(error)) => {
                    yield Err(network_error(error).with_provider(PROVIDER));
                    return;
                }
                None => {
                    yield Ok(Inbound::Closed(None));
                    return;
                }
            }
        }
    };
    Ok(bridge::bridge(
        PROVIDER,
        Sonic::new(context.deployment.model()),
        Box::pin(sink),
        Box::pin(stream),
        None,
    ))
}

/// A task aborted when its handle is dropped.
struct AbortOnDrop<T>(tokio::task::JoinHandle<T>);

impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Bedrock's refusal of the request, as its other calls read it.
async fn adapter_error(response: reqwest::Response) -> ProviderError {
    let status = response.status();
    let error_type = response
        .headers()
        .get("x-amzn-errortype")
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let request_id = response
        .headers()
        .get("x-amzn-requestid")
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let retry_after = super::retry_after(response.headers());
    let body = tokio::time::timeout(std::time::Duration::from_secs(5), response.bytes())
        .await
        .ok()
        .and_then(Result::ok)
        .filter(|body| body.len() <= super::MAX_ERROR_BODY)
        .and_then(|body| serde_json::from_slice::<Value>(&body).ok())
        .unwrap_or(Value::Null);
    super::status_error(status, &body, error_type, request_id, retry_after)
}

/// The next frame in `pending`: the Nova event it carries (`None` for a
/// frame that carries none) and the bytes it used; `None` until a whole
/// frame has arrived.
#[allow(clippy::type_complexity)]
fn decode(
    pending: &[u8],
    request_id: Option<&str>,
) -> Result<Option<(Option<Value>, usize)>, ProviderError> {
    let Some((frame, used)) = super::try_decode_event_stream_frame(pending)
        .map_err(|error| error.with_provider(PROVIDER))?
    else {
        return Ok(None);
    };
    match frame.message_type.as_str() {
        "event" if frame.event_type.as_deref() == Some("chunk") => {
            let event = serde_json::from_slice::<Value>(&frame.payload)
                .ok()
                .and_then(|chunk| {
                    let bytes = chunk.get("bytes")?.as_str()?;
                    let bytes = base64::engine::general_purpose::STANDARD
                        .decode(bytes)
                        .ok()?;
                    serde_json::from_slice::<Value>(&bytes).ok()
                })
                .ok_or_else(|| protocol_error().with_provider(PROVIDER))?;
            Ok(Some((Some(event), used)))
        }
        "event" => Ok(Some((None, used))),
        "exception" | "error" => Err(stream_exception_error(
            frame.exception_type.as_deref(),
            request_id.map(str::to_owned),
        )),
        _ => Err(protocol_error().with_provider(PROVIDER)),
    }
}

/// An event-stream header's value.
enum HeaderValue<'a> {
    Bytes(&'a [u8]),
    String(&'a str),
    Timestamp(i64),
}

fn encode_headers(headers: &[(&str, HeaderValue<'_>)]) -> Vec<u8> {
    let mut out = Vec::new();
    for (name, value) in headers {
        out.push(name.len() as u8);
        out.extend_from_slice(name.as_bytes());
        match value {
            HeaderValue::Bytes(bytes) => {
                out.push(6);
                out.extend_from_slice(&(bytes.len() as u16).to_be_bytes());
                out.extend_from_slice(bytes);
            }
            HeaderValue::String(text) => {
                out.push(7);
                out.extend_from_slice(&(text.len() as u16).to_be_bytes());
                out.extend_from_slice(text.as_bytes());
            }
            HeaderValue::Timestamp(millis) => {
                out.push(8);
                out.extend_from_slice(&millis.to_be_bytes());
            }
        }
    }
    out
}

/// One event-stream message: its prelude, headers, payload and CRCs.
fn encode_message(headers: &[u8], payload: &[u8]) -> Vec<u8> {
    let total = 12 + headers.len() + payload.len() + 4;
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(&(total as u32).to_be_bytes());
    out.extend_from_slice(&(headers.len() as u32).to_be_bytes());
    let prelude = crc32(&out);
    out.extend_from_slice(&prelude.to_be_bytes());
    out.extend_from_slice(headers);
    out.extend_from_slice(payload);
    let crc = crc32(&out);
    out.extend_from_slice(&crc.to_be_bytes());
    out
}

/// A Nova event as the `chunk` event that carries it.
fn chunk(event: &Value) -> Vec<u8> {
    let bytes = base64::engine::general_purpose::STANDARD.encode(event.to_string());
    let payload = json!({"bytes": bytes}).to_string();
    encode_message(
        &encode_headers(&[
            (":event-type", HeaderValue::String("chunk")),
            (":content-type", HeaderValue::String("application/json")),
            (":message-type", HeaderValue::String("event")),
        ]),
        payload.as_bytes(),
    )
}

/// `message` (an encoded event, or nothing for the stream's end) signed and
/// wrapped as the request body sends it.
fn sign_event(signer: &mut EventSigner, message: &[u8]) -> Vec<u8> {
    sign_event_at(signer, chrono::Utc::now().timestamp(), message)
}

fn sign_event_at(signer: &mut EventSigner, seconds: i64, message: &[u8]) -> Vec<u8> {
    let millis = seconds.saturating_mul(1000);
    let date = encode_headers(&[(":date", HeaderValue::Timestamp(millis))]);
    let signature = signer.sign(seconds, &date, message);
    encode_message(
        &encode_headers(&[
            (":chunk-signature", HeaderValue::Bytes(&signature)),
            (":date", HeaderValue::Timestamp(millis)),
        ]),
        message,
    )
}

/// What an output content is.
#[derive(Clone, Debug)]
struct Content {
    role: String,
    kind: String,
    /// `FINAL` text: what was said, not what was planned.
    settled: bool,
    text: String,
}

/// One Nova Sonic session's translation.
pub(super) struct Sonic {
    model: String,
    session_id: String,
    prompt: String,
    config: SessionConfig,
    started: bool,
    /// The open audio input content's name.
    audio: Option<String>,
    responses: Responses,
    /// User text not yet sent, and its bytes.
    texts: Vec<String>,
    text_bytes: usize,
    answer_expected: bool,
    calls: VecDeque<(String, String)>,
    contents: HashMap<String, Content>,
    /// Nova's running totals at the last usage event.
    totals: Usage,
    user_item: Option<String>,
    /// Audio was appended since the last commit: already forwarded, as
    /// the provider hears it, so it cannot be cleared.
    buffered: bool,
}

impl Sonic {
    fn new(model: &str) -> Self {
        Self {
            model: model.to_owned(),
            session_id: ga::id("sess"),
            prompt: uuid::Uuid::new_v4().to_string(),
            config: SessionConfig::default(),
            started: false,
            audio: None,
            responses: Responses::default(),
            texts: Vec::new(),
            text_bytes: 0,
            answer_expected: false,
            calls: VecDeque::new(),
            contents: HashMap::new(),
            totals: Usage::default(),
            user_item: None,
            buffered: false,
        }
    }

    fn event(name: &str, body: Value) -> Value {
        json!({"event": {name: body}})
    }

    /// A whole content: its start, `body`'s event, its end.
    fn content(&self, out: &mut Outbox, start: Value, name: &str, body: Value) {
        let content = uuid::Uuid::new_v4().to_string();
        let mut start = start;
        start["promptName"] = json!(self.prompt);
        start["contentName"] = json!(content);
        let mut body = body;
        body["promptName"] = json!(self.prompt);
        body["contentName"] = json!(content);
        out.upstream.push(Self::event("contentStart", start));
        out.upstream.push(Self::event(name, body));
        out.upstream.push(Self::event(
            "contentEnd",
            json!({"promptName": self.prompt, "contentName": content}),
        ));
    }

    fn text_content(&self, out: &mut Outbox, role: &str, interactive: bool, text: &str) {
        self.content(
            out,
            json!({"type": "TEXT", "role": role, "interactive": interactive,
                   "textInputConfiguration": {"mediaType": "text/plain"}}),
            "textInput",
            json!({"content": text}),
        );
    }

    /// Starts the session and its prompt if they were not; `false` (with
    /// the failure) when they cannot be.
    fn ensure_started(&mut self, out: &mut Outbox) -> bool {
        if self.started {
            return true;
        }
        // The session always caps output first (D-039); uncapped, nothing
        // starts.
        let Some(cap) = self.config.max_output_tokens else {
            out.failure = Some(ProviderError::not_sent(ProviderErrorCategory::Internal));
            return false;
        };
        self.started = true;
        out.upstream.push(Self::event(
            "sessionStart",
            json!({"inferenceConfiguration": {"maxTokens": cap, "topP": 0.9, "temperature": 0.7}}),
        ));
        let voice = self
            .config
            .voice
            .as_ref()
            .and_then(|(_, voice)| *voice)
            .unwrap_or(DEFAULT_VOICE);
        let mut prompt = json!({
            "promptName": self.prompt,
            "textOutputConfiguration": {"mediaType": "text/plain"},
            "audioOutputConfiguration": {"mediaType": "audio/lpcm", "sampleRateHertz": ga::RATE,
                "sampleSizeBits": 16, "channelCount": 1, "voiceId": voice,
                "encoding": "base64", "audioType": "SPEECH"},
        });
        if !self.config.tools.is_empty() {
            let tools: Vec<Value> = self
                .config
                .tools
                .iter()
                .map(|tool| {
                    let schema = tool
                        .parameters
                        .clone()
                        .unwrap_or_else(|| json!({"type": "object", "properties": {}}));
                    json!({"toolSpec": {"name": tool.name,
                        "description": tool.description.clone().unwrap_or_default(),
                        "inputSchema": {"json": schema.to_string()}}})
                })
                .collect();
            prompt["toolUseOutputConfiguration"] = json!({"mediaType": "application/json"});
            prompt["toolConfiguration"] = json!({"tools": tools});
        }
        out.upstream.push(Self::event("promptStart", prompt));
        if let Some(instructions) = self.config.instructions.clone() {
            self.text_content(out, "SYSTEM", false, &instructions);
        }
        true
    }

    fn session_updated(&self, out: &mut Outbox) {
        out.client.push(ga::event(
            "session.updated",
            json!({"session": self.config.session_object(&self.session_id, &self.model)}),
        ));
    }

    fn session_update(&mut self, event: &Map<String, Value>, id: Option<&str>, out: &mut Outbox) {
        let Some(Value::Object(session)) = event.get("session") else {
            return out
                .client
                .push(ga::invalid("session.update needs a `session` object", id));
        };
        let next = match self.config.apply(session, &ABILITIES) {
            Ok(next) => next,
            Err(message) => return out.client.push(ga::unsupported(&message, id)),
        };
        if self.started && next != self.config {
            return out.client.push(ga::unsupported(
                "Nova Sonic takes a session's settings once, before the conversation starts: open a new session to change them",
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
        if bytes.is_empty() || !self.ensure_started(out) {
            return;
        }
        self.buffered = true;
        let content = match &self.audio {
            Some(content) => content.clone(),
            None => {
                let content = uuid::Uuid::new_v4().to_string();
                out.upstream.push(Self::event(
                    "contentStart",
                    json!({"promptName": self.prompt, "contentName": content,
                           "type": "AUDIO", "interactive": true, "role": "USER",
                           "audioInputConfiguration": {"mediaType": "audio/lpcm",
                               "sampleRateHertz": ga::RATE, "sampleSizeBits": 16,
                               "channelCount": 1, "audioType": "SPEECH",
                               "encoding": "base64"}}),
                ));
                self.audio = Some(content.clone());
                content
            }
        };
        for piece in bytes.chunks(AUDIO_PIECE_BYTES) {
            out.upstream.push(Self::event(
                "audioInput",
                json!({"promptName": self.prompt, "contentName": content,
                       "content": base64::engine::general_purpose::STANDARD.encode(piece)}),
            ));
        }
    }

    fn item_create(&mut self, event: &Map<String, Value>, id: Option<&str>, out: &mut Outbox) {
        let Some(Value::Object(item)) = event.get("item") else {
            return out
                .client
                .push(ga::invalid("conversation.item.create needs an `item`", id));
        };
        match item.get("type").and_then(Value::as_str) {
            Some("message") | None => {
                let role = item.get("role").and_then(Value::as_str).unwrap_or("");
                let mut text = String::new();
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
                        (Some("input_text" | "text" | "output_text"), Some(part)) => {
                            text.push_str(part)
                        }
                        _ => {
                            return out.client.push(ga::unsupported(
                                "through Nova Sonic, items carry text; send audio with input_audio_buffer.append",
                                id,
                            ));
                        }
                    }
                }
                if text.is_empty() {
                    return out.client.push(ga::invalid("the message has no text", id));
                }
                match role {
                    "user" => {
                        if self.text_bytes + text.len() > MAX_PENDING_TEXT_BYTES {
                            return out.client.push(ga::unsupported(
                                "too much text waits for a response: send response.create first",
                                id,
                            ));
                        }
                        if !self.ensure_started(out) {
                            return;
                        }
                        self.text_bytes += text.len();
                        self.texts.push(text);
                    }
                    // What the assistant said before is history, which Nova
                    // takes only before the user's audio starts.
                    "assistant" if self.audio.is_none() => {
                        if !self.ensure_started(out) {
                            return;
                        }
                        self.text_content(out, "ASSISTANT", false, &text);
                    }
                    _ => {
                        return out.client.push(ga::unsupported(
                            "Nova Sonic takes user messages, and assistant messages before the user's audio starts; set instructions with session.update",
                            id,
                        ));
                    }
                }
                item_created(out, item.clone());
            }
            Some("function_call_output") => {
                let call_id = item.get("call_id").and_then(Value::as_str).unwrap_or("");
                let Some(position) = self.calls.iter().position(|(id, _)| id == call_id) else {
                    return out.client.push(ga::unsupported(
                        "no function call with this `call_id` waits for its output",
                        id,
                    ));
                };
                if !self.ensure_started(out) {
                    return;
                }
                let (call_id, _) = self.calls.remove(position).expect("found above");
                let output = item.get("output").and_then(Value::as_str).unwrap_or("");
                self.answer_expected = true;
                self.content(
                    out,
                    json!({"type": "TOOL", "role": "TOOL", "interactive": false,
                           "toolResultInputConfiguration": {"toolUseId": call_id, "type": "TEXT",
                               "textInputConfiguration": {"mediaType": "text/plain"}}}),
                    "toolResult",
                    json!({"content": output}),
                );
                item_created(out, item.clone());
            }
            Some(kind) => out.client.push(ga::unsupported(
                &format!("Nova Sonic takes no `{kind}` items"),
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
        if self.responses.active() {
            return out.client.push(error_event(
                "conversation_already_has_active_response",
                "a response is under way: wait for its response.done",
                id,
            ));
        }
        if self.texts.is_empty() {
            // Nova answers the user's speech, and a function's output, by
            // itself; it has no way to be asked to speak unprompted.
            self.answer_expected = false;
            return;
        }
        if !self.ensure_started(out) {
            return;
        }
        let text = std::mem::take(&mut self.texts).join("\n");
        self.text_bytes = 0;
        self.text_content(out, "USER", true, &text);
    }

    fn content_start(&mut self, body: &Value, out: &mut Outbox) {
        let Some(id) = body.get("contentId").and_then(Value::as_str) else {
            return;
        };
        let role = body.get("role").and_then(Value::as_str).unwrap_or("");
        let kind = body.get("type").and_then(Value::as_str).unwrap_or("");
        // `additionalModelFields` is JSON in a string.
        let settled = body
            .get("additionalModelFields")
            .and_then(Value::as_str)
            .and_then(|fields| serde_json::from_str::<Value>(fields).ok())
            .and_then(|fields| {
                fields
                    .get("generationStage")
                    .and_then(Value::as_str)
                    .map(|stage| stage == "FINAL")
            })
            .unwrap_or(false);
        if role == "ASSISTANT" && !(kind == "TEXT" && settled) {
            self.answer_expected = false;
            self.responses.start(&mut out.client);
        }
        if role == "USER" && kind == "TEXT" {
            self.user_item.get_or_insert_with(|| ga::id("item"));
        }
        if self.contents.len() >= MAX_TRACKED {
            self.contents.clear();
        }
        self.contents.insert(
            id.to_owned(),
            Content {
                role: role.to_owned(),
                kind: kind.to_owned(),
                settled,
                text: String::new(),
            },
        );
    }

    fn text_output(&mut self, body: &Value, out: &mut Outbox) {
        let text = body.get("content").and_then(Value::as_str).unwrap_or("");
        // Barge-in, as some models say it: `{ "interrupted" : true }`.
        if serde_json::from_str::<Value>(text)
            .ok()
            .and_then(|value| value.get("interrupted").and_then(Value::as_bool))
            == Some(true)
        {
            self.interrupted(out);
            return;
        }
        let Some(content) = body
            .get("contentId")
            .and_then(Value::as_str)
            .and_then(|id| self.contents.get_mut(id))
        else {
            return;
        };
        content.text.push_str(text);
        match content.role.as_str() {
            "USER" if self.config.transcribe_input => {
                let item_id = self.user_item.get_or_insert_with(|| ga::id("item")).clone();
                out.client.push(ga::event(
                    "conversation.item.input_audio_transcription.delta",
                    json!({"item_id": item_id, "content_index": 0, "delta": text}),
                ));
            }
            "ASSISTANT" if !content.settled => self.responses.transcript(&mut out.client, text),
            _ => {}
        }
    }

    fn content_end(&mut self, body: &Value, out: &mut Outbox) {
        let Some(content) = body
            .get("contentId")
            .and_then(Value::as_str)
            .and_then(|id| self.contents.remove(id))
        else {
            return;
        };
        let stop = body.get("stopReason").and_then(Value::as_str).unwrap_or("");
        match content.role.as_str() {
            "USER" if content.kind == "TEXT" => {
                if let Some(item_id) = self.user_item.take() {
                    if self.config.transcribe_input && !content.text.is_empty() {
                        out.client.push(ga::event(
                            "conversation.item.input_audio_transcription.completed",
                            json!({"item_id": item_id, "content_index": 0,
                                   "transcript": content.text}),
                        ));
                    }
                }
            }
            "ASSISTANT" => {
                if content.kind == "TEXT" && content.settled && !content.text.is_empty() {
                    self.responses.final_transcript(content.text);
                }
                match stop {
                    "INTERRUPTED" => self.interrupted(out),
                    // The first content that ends the turn ends the
                    // response; ending it again changes nothing.
                    "END_TURN" | "TOOL_USE" => {
                        self.responses.end(&mut out.client, Ending::Completed);
                    }
                    _ => {}
                }
            }
            "TOOL" if stop == "TOOL_USE" => {
                self.responses.end(&mut out.client, Ending::Completed);
            }
            _ => {}
        }
    }

    fn interrupted(&mut self, out: &mut Outbox) {
        if self.responses.active() {
            let item_id = self.user_item.get_or_insert_with(|| ga::id("item")).clone();
            out.client.push(ga::event(
                "input_audio_buffer.speech_started",
                json!({"audio_start_ms": 0, "item_id": item_id}),
            ));
        }
        self.responses.end(&mut out.client, Ending::Interrupted);
    }

    fn tool_use(&mut self, body: &Value, out: &mut Outbox) {
        let (Some(call_id), Some(name)) = (
            body.get("toolUseId").and_then(Value::as_str),
            body.get("toolName").and_then(Value::as_str),
        ) else {
            return;
        };
        let arguments = body.get("content").and_then(Value::as_str).unwrap_or("{}");
        self.answer_expected = false;
        self.responses
            .function_call(&mut out.client, call_id, name, arguments);
        if self.calls.len() >= MAX_TRACKED {
            self.calls.pop_front();
        }
        self.calls.push_back((call_id.to_owned(), name.to_owned()));
    }

    /// A usage event's running totals: what they add since the last,
    /// attributed by `ga::Responses`.
    fn usage(&mut self, body: &Value, out: &mut Outbox) {
        let Some(total) = body.get("details").and_then(|details| details.get("total")) else {
            return;
        };
        let count = |side: &str, kind: &str| {
            total
                .get(side)
                .and_then(|side| side.get(kind))
                .and_then(Value::as_u64)
                .unwrap_or(0)
        };
        let totals = Usage {
            input_text: count("input", "textTokens"),
            input_audio: count("input", "speechTokens"),
            cached_text: 0,
            cached_audio: 0,
            output_text: count("output", "textTokens"),
            output_audio: count("output", "speechTokens"),
        };
        let added = Usage {
            input_text: totals.input_text.saturating_sub(self.totals.input_text),
            input_audio: totals.input_audio.saturating_sub(self.totals.input_audio),
            cached_text: 0,
            cached_audio: 0,
            output_text: totals.output_text.saturating_sub(self.totals.output_text),
            output_audio: totals.output_audio.saturating_sub(self.totals.output_audio),
        };
        // Totals only grow; one that went back is not counted twice.
        self.totals = Usage {
            input_text: totals.input_text.max(self.totals.input_text),
            input_audio: totals.input_audio.max(self.totals.input_audio),
            cached_text: 0,
            cached_audio: 0,
            output_text: totals.output_text.max(self.totals.output_text),
            output_audio: totals.output_audio.max(self.totals.output_audio),
        };
        if added != Usage::default() {
            self.responses
                .add_usage(&mut out.client, added, Report::Running);
        }
    }
}

fn item_created(out: &mut Outbox, mut item: Map<String, Value>) {
    item.entry("id").or_insert_with(|| json!(ga::id("item")));
    item.insert("object".into(), json!("realtime.item"));
    item.insert("status".into(), json!("completed"));
    let item = Value::Object(item);
    for kind in ["conversation.item.added", "conversation.item.done"] {
        out.client.push(ga::event(
            kind,
            json!({"previous_item_id": null, "item": item}),
        ));
    }
}

impl Translator for Sonic {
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
            // Nova takes turns itself: what was heard is the turn.
            "input_audio_buffer.commit" => {
                self.buffered = false;
                let item_id = self.user_item.get_or_insert_with(|| ga::id("item")).clone();
                out.client.push(ga::event(
                    "input_audio_buffer.committed",
                    json!({"previous_item_id": null, "item_id": item_id}),
                ));
            }
            "input_audio_buffer.clear" => {
                // Audio is forwarded as it comes: what was appended since
                // the last commit was heard already and cannot be taken
                // back. Only an empty buffer is cleared.
                if self.buffered {
                    out.client.push(ga::unsupported(
                        "Nova Sonic has heard the audio already: it cannot be cleared",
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
            "output_audio_buffer.clear" => {}
            kind => out.client.push(ga::unsupported(
                &format!("Nova Sonic has no equivalent of `{kind}`"),
                id,
            )),
        }
    }

    fn upstream_event(&mut self, event: Value, out: &mut Outbox) {
        let Some(Value::Object(event)) = event.get("event") else {
            return;
        };
        for (name, body) in event {
            match name.as_str() {
                "contentStart" => self.content_start(body, out),
                "textOutput" => self.text_output(body, out),
                "audioOutput" => {
                    if let Some(audio) = body.get("content").and_then(Value::as_str) {
                        self.answer_expected = false;
                        self.responses.audio(&mut out.client, audio.to_owned());
                    }
                }
                "toolUse" => self.tool_use(body, out),
                "contentEnd" => self.content_end(body, out),
                "usageEvent" => self.usage(body, out),
                "completionEnd" => self.responses.end(&mut out.client, Ending::Completed),
                _ => {}
            }
        }
    }

    fn deadline(&self) -> Option<Instant> {
        self.responses.deadline()
    }

    fn on_deadline(&mut self, out: &mut Outbox) {
        self.responses.on_deadline(&mut out.client);
    }

    fn closing(&mut self, out: &mut Outbox) {
        if self.started {
            if let Some(content) = self.audio.take() {
                out.upstream.push(Self::event(
                    "contentEnd",
                    json!({"promptName": self.prompt, "contentName": content}),
                ));
            }
            out.upstream
                .push(Self::event("promptEnd", json!({"promptName": self.prompt})));
            out.upstream.push(Self::event("sessionEnd", json!({})));
        }
        // The request body's end.
        out.upstream.push(Value::Null);
    }

    fn upstream_closed(&mut self, out: &mut Outbox) {
        self.responses.closed(&mut out.client);
    }
}

#[cfg(test)]
mod tests;
