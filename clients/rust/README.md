# qucelerate-ai-gateway (Rust)

An async client for the [QuCelerate AI Gateway](https://gateway.qucelerate.com)
inference API, contract 1.0.0: chat, streaming chat, embeddings, image
generation, transcription, and speech. It is a transport wrapper;
authorization, budgets, routing, and settlement stay on the gateway.

```sh
cargo add qucelerate-ai-gateway@=2026.12.16
```

The client carries the gateway's calendar version (`YYYY.M.PATCH`). Cargo
treats every release of a year as compatible with the others, so pin the
exact version (`=`) and move it on purpose, after reading the release
notes' *Breaking* section.

```rust
use futures_util::StreamExt;
use qucelerate_ai_gateway::{ChatRequest, Client, Message, StreamEvent};

let client = Client::builder("https://gateway.example.com")
    .api_key(std::env::var("GATEWAY_API_KEY")?)
    .build()?;

let request = ChatRequest::new("chat-default", vec![Message::user("Say hello.")]);
let response = client.chat(&request).await?;
println!("{}", response.content().unwrap_or_default());

let mut stream = client.chat_stream(&request).await?;
while let Some(event) = stream.next().await {
    if let StreamEvent::ChoiceDelta(delta) = event? {
        print!("{}", delta.content_delta.unwrap_or_default());
    }
}
```

Image generation returns each image as base64; `bytes()` decodes it:

```rust
use qucelerate_ai_gateway::{ImageGenerationRequest, ImageOutputFormat};

let request = ImageGenerationRequest::new("image-default", "A lighthouse at dusk, watercolour")
    .size("1024x1024")
    .output_format(ImageOutputFormat::Png);
let response = client.image_generations(&request).await?;
std::fs::write("lighthouse.png", response.data[0].bytes()?)?;
```

Audio: transcription sends the clip's bytes as a multipart form; speech
returns the audio's bytes, its content type, and its usage; a user message
can carry a WAV or MP3 clip:

```rust
use qucelerate_ai_gateway::{
    AudioFormat, ContentPart, SpeechFormat, SpeechRequest, TranscriptionRequest,
};

let clip = std::fs::read("memo.wav")?;
let request = TranscriptionRequest::new("transcribe-default", clip.clone(), "memo.wav")
    .language("en");
println!("{}", client.audio_transcriptions(&request).await?.text);

let request = SpeechRequest::new("speech-default", "Hello, world.", "alloy")
    .response_format(SpeechFormat::Wav);
let speech = client.audio_speech(&request).await?;
std::fs::write("hello.wav", &speech.audio)?;

let message = Message::user_parts(vec![
    ContentPart::text("What does the speaker ask?"),
    ContentPart::audio(AudioFormat::Wav, &clip),
]);
```

`cargo run --example chat` runs the same against `GATEWAY_URL` with
`GATEWAY_API_KEY`.

## Realtime voice

`GET /api/inference/v1/realtime?model=<alias>` is a WebSocket that carries
OpenAI Realtime events as JSON text frames (D-039). The client does not open
the socket itself; it gives you what any WebSocket library needs:

- `client.realtime_url("voice")`: the base URL with `https` as `wss` (`http`
  as `ws`), then the realtime path and the escaped alias.
- `client.realtime_headers()`: `Authorization: Bearer <key>`, for a server.
- `client.realtime_client_secret(model, expires_in, user)`: mints a
  single-use secret for a browser, which cannot set headers on a WebSocket.
  It returns `RealtimeClientSecret { value, expires_at, model, request_id }`;
  `expires_in` is 10 to 600 seconds (60 when `None`). The call sends no
  `Idempotency-Key` (a retried mint only makes another secret).
- `realtime_subprotocols(&secret.value)`: `["realtime",
  "gateway-client-secret.<secret>"]`, the subprotocols the browser offers.

A whole session from a server with
[`tokio-tungstenite`](https://crates.io/crates/tokio-tungstenite) (add it, with
`futures-util` and `serde_json`, to your own `Cargo.toml`; this crate does not
depend on it):

```rust
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::{Message, client::IntoClientRequest};

let mut request = client.realtime_url("voice").into_client_request()?;
for (name, value) in client.realtime_headers() {
    request.headers_mut().insert(name, value.parse()?);
}
let (mut socket, _) = tokio_tungstenite::connect_async(request).await?;
for event in [
    json!({"type": "session.update",
           "session": {"type": "realtime", "instructions": "Answer in one sentence."}}),
    json!({"type": "conversation.item.create",
           "item": {"type": "message", "role": "user",
                    "content": [{"type": "input_text", "text": "What is a gateway?"}]}}),
    json!({"type": "response.create"}),
] {
    socket.send(Message::Text(event.to_string().into())).await?;
}
while let Some(frame) = socket.next().await {
    let Message::Text(text) = frame? else { continue };
    let event: Value = serde_json::from_str(&text)?;
    match event["type"].as_str() {
        Some("response.output_audio_transcript.delta") => print!("{}", event["delta"].as_str().unwrap_or("")),
        Some("error") => eprintln!("{}: {}", event["error"]["code"], event["error"]["message"]),
        Some("response.done") => {
            println!("\nusage: {}", event["response"]["usage"]);
            break;
        }
        _ => {}
    }
}
socket.close(None).await?;
```

Send audio as `input_audio_buffer.append` events (base64 PCM16 at 24 kHz) and
play `response.output_audio.delta`. For a browser, mint a secret on your
server and hand the page `secret.value`; the page opens
`new WebSocket(url, ["realtime", "gateway-client-secret." + value])`, the
list `realtime_subprotocols` returns. A secret opens one session on its
alias before `expires_at`. The session's close codes, the `error` events the
gateway sends and how each response is charged are in the gateway's realtime
quickstart.

## Browser apps

A web page can call one model alias directly through the gateway's Gemini
API endpoints (`/api/inference/gemini`) with Google's `@google/genai` SDK,
using a browser client secret your server mints in place of a key (D-042).
The page never sees your gateway key.

```rust
let secret = client
    .browser_client_secret("chat", Some("https://app.example.com"), Some(900), None)
    .await?;
// Hand secret.value and secret.expires_at to the page; mint a new one before it expires.
```

`client.browser_client_secret(model, origin, expires_in, user)` (`origin` an
`Option<&str>`) returns
`BrowserClientSecret { value, expires_at, model, origin, request_id }`, whose
`Debug` redacts the value. `origin` is the page's origin exactly as its
browser sends it (`https://app.example.com`, `http://localhost:5173`: no path
or trailing slash); the secret works only from there and only for `model`.
Pass `None` for a server's secret, such as for Gemini Live from Node, where
the key goes in the URL: the gateway takes it only from requests that carry no
`Origin` header, and the returned `origin` is `None`.
`expires_in` is 60 to 3600 seconds (600 when `None`), and `user` names the end
user, which the page cannot change. Mint from your server only: a request
carrying an `Origin` header is refused with `browser_credential_refused`. The
call sends no `Idempotency-Key`.

## Behavior

- **Idempotency.** Every inference call sends an `Idempotency-Key`: a
  generated UUID, or `RequestOptions::idempotency_key` when you set one. A
  retry of the call reuses it, so the gateway never runs or charges the call
  twice. Minting a realtime client secret takes no key.
- **Retries.** The client retries automatically only when the gateway
  refused the request before reserving anything (`rate_limit_exceeded`,
  `concurrency_limit_exceeded`, `provider_circuit_open`), at most
  `max_retries` times (default 2), waiting `Retry-After` (at most 60
  seconds). Anything that may have reached a provider is returned as an
  error, never retried. See `clients/conformance/errors.json` for every code.
- **Errors.** `Error::Problem` carries the gateway's problem: `status`,
  `code` (an open string), `request_id`, and `retry_after`. A stream that
  ends in an `error` event is `Error::Stream`; one that closes early is
  `Error::Protocol`, as is a stream event over 16 MiB. A stream exposes its
  `X-Request-Id` header as `ChatStream::request_id()`.
- **Compatibility.** Unknown response fields and stream events are ignored,
  as contract 1.x requires. Response types are `#[non_exhaustive]`.
- **Cancellation.** Drop the future or the stream to cancel and close the
  connection. Non-streaming calls time out after 120 seconds by default
  (`ClientBuilder::timeout`).
- **Secrets.** The API key is never logged; `Client`'s `Debug` redacts it.
- **Limits.** A successful non-streaming body over 64 MiB fails with
  `Error::Decode` (`ClientBuilder::max_response_bytes`); an error body is
  read up to 1 MiB; a stream event over 16 MiB ends the stream.

## Tests

`cargo test` runs the unit tests and `tests/conformance.rs`, which serves
every case of `clients/conformance` from a local server and checks the
requests this client sends and the results it returns.
