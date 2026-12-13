# Changelog: qucelerate-ai-gateway (Rust)

All notable changes to this client. Each release has a `## <version>` section,
which becomes its GitHub release notes (`clients/release/changelog.py`).
Since 2026.11.0 the client is released with the gateway, under the
calendar version (YYYY.M.PATCH, see the repository's CHANGELOG.md) of the
release that last changed it: a release that doesn't change the client has
no section here and doesn't publish it again; a
`### Breaking` heading marks a change that needs code changes. The client
implements the gateway's inference contract 1.0.0.

## 2026.12.22

No changes to this client; it is released with the gateway under the same version.

## 2026.12.21

No changes to this client; it is released with the gateway under the same version.

## 2026.12.20

No changes to this client; it is released with the gateway under the same version.

## 2026.12.19

No changes to this client; it is released with the gateway under the same version.

## 2026.12.18

No changes to this client; it is released with the gateway under the same version.

## 2026.12.17

No changes to this client; it is released with the gateway under the same version.

## Unreleased

## 2026.12.16

No changes to this client; it is released with the gateway under the same version.

## 2026.12.15

No changes to this client; it is released with the gateway under the same version.

## 2026.12.14

No changes to this client; it is released with the gateway under the same version.

## 2026.12.13

No changes to this client; it is released with the gateway under the same version.

## 2026.12.12

No changes to this client; it is released with the gateway under the same version.

## 2026.12.11

No changes to this client; it is released with the gateway under the same version.

## 2026.12.10

No changes to this client; it is released with the gateway under the same version.

## 2026.12.9

No changes to this client; it is released with the gateway under the same version.

## 2026.12.8

No changes to this client; it is released with the gateway under the same version.

## 2026.12.7

No changes to this client; it is released with the gateway under the same version.

## 2026.12.6

No changes to this client; it is released with the gateway under the same version.

## 2026.12.5

No changes to this client; it is released with the gateway under the same version.

## 2026.12.4

No changes to this client; it is released with the gateway under the same version.

## 2026.12.3

### Added

- Reasoning effort (D-041): `ChatRequest::reasoning_effort` (field `reasoning_effort`, left out
  when `None`) says how hard a reasoning model thinks, on `chat` and `chat_stream`.
  `ReasoningEffort` is `None`, `Minimal`, `Low`, `Medium`, `High`, `Xhigh` or `Max`, sent in
  lower case. A model alias whose route does not take the level refuses the request with
  `Error::Problem` and `reasoning_effort_unsupported`.
- Browser apps (D-042): `Client::browser_client_secret(model, origin, expires_in, user)` mints a
  browser client secret (`POST /api/inference/v1/client_secrets`) that a web page at `origin`
  sends as its key, with Google's `@google/genai` SDK against the gateway's Gemini API
  endpoints, to call the alias `model`. It returns
  `BrowserClientSecret { value, expires_at, model, origin, request_id }`, whose `Debug` redacts
  the value. Call it from your server: it sends no `Idempotency-Key`, is retried on the same
  codes as every call, and is refused with `browser_credential_refused` when it carries an
  `Origin` header. A bad `origin` or `expires_in` (60 to 3600) is `invalid_request_body`.
  `origin` is an `Option<&str>`: with `None` (not sent), the secret is a server's secret (Gemini
  Live from Node, key in the URL), taken only from requests with no `Origin` header, and the
  returned `origin` (`Option<String>`) is `None`.

## 2026.12.2

### Added

- Structured output (D-040): `ChatRequest::response_format` (field `response_format`, left out
  when `None`) asks for a JSON reply matching a schema, on `chat` and `chat_stream`.
  `ResponseFormat::json_schema(name, schema)` (builder methods `description` and `strict`)
  sends `{"type": "json_schema", "json_schema": {...}}` with `JsonSchema` (`name`,
  `description`, `schema` as a `serde_json::Value`, `strict`); `ResponseFormat::Text` asks for
  no constraint. The reply's JSON comes back as the message's ordinary text. Refusals come as
  `Error::Problem` with `response_format_invalid` or `structured_output_unsupported`.

## 2026.12.1

- No changes to this client; it is released with the gateway under the same version.

## 2026.12.0

### Added

- Image input (D-036): a user message may carry content parts, text and images, instead of a
  string. `Message::user_parts`, `ContentPart` (`text`, `image_url`, and `image`, which
  base64-encodes bytes into a `data:` URL; `detail` sets `ImageDetail`), `ImageUrl` and
  `image_data_url`. `Message` gains `content_parts`, sent as the content array when non-empty;
  string content is sent as before, and reading a request accepts either form. A model alias
  whose deployments do not take images refuses the request with `images_unsupported`.
- Image generation (D-037): `Client::image_generations` and `image_generations_with` call
  `POST /api/inference/v1/images/generations`, with the same idempotency keys, retries and
  errors as embeddings. `ImageGenerationRequest` (builder methods `n`, `size`, `quality`,
  `output_format`, `user`), `ImageOutputFormat`, `ImageGenerationResponse` and
  `GeneratedImage`, whose `bytes()` decodes `b64_json`. `Usage` gains `images`, the images
  returned, `None` on every other operation. A request outside the bounds is refused with
  `image_request_invalid`, one a route cannot generate with `image_options_unsupported`.
- Audio (D-038): `Client::audio_transcriptions` and `audio_transcriptions_with` call
  `POST /api/inference/v1/audio/transcriptions` with a multipart form (a random boundary
  absent from the clip, the file name escaped as browsers do, `response_format=json`), built
  once and resent unchanged on a retry. `TranscriptionRequest::new(model, file, file_name)`
  (builder methods `language`, `prompt`, `temperature`, `user`) and `TranscriptionResponse`.
  `Client::audio_speech` and `audio_speech_with` call `POST /api/inference/v1/audio/speech`:
  `SpeechRequest::new(model, input, voice)` (builder methods `instructions`, `speed`,
  `response_format`, `user`), `SpeechFormat`, and `SpeechResponse` with the audio bytes, their
  `content_type`, the request id and `usage` read from the `X-Gateway-Usage-*` headers (`None`
  when none is sent). Chat takes audio clips in user messages: `ContentPart::audio(format,
  bytes)` base64-encodes a clip, `ContentPart::input_audio` takes base64, with `InputAudio`
  and `AudioFormat` (`Wav`, `Mp3`). `Usage` gains `audio_input_tokens`, `audio_output_tokens`,
  `audio_seconds` and `characters`, each `None` where not counted. New problem codes:
  `audio_request_invalid`, `audio_options_unsupported`, `audio_input_unsupported`.
- Realtime voice (D-039): `Client::realtime_client_secret(model, expires_in, user)` mints a
  single-use client secret (`POST /api/inference/v1/realtime/client_secrets`) for a browser
  session and returns `RealtimeClientSecret { value, expires_at, model, request_id }`, whose
  `Debug` redacts the value. It sends no `Idempotency-Key` and is retried on the same codes as
  every call. `Client::realtime_url(model)` gives the session's `wss://` (or `ws://`) URL,
  `Client::realtime_headers()` the bearer header for a server, and
  `realtime_subprotocols(secret)` the subprotocols a secret is offered with
  (`REALTIME_SUBPROTOCOL`, `CLIENT_SECRET_SUBPROTOCOL_PREFIX`). The client does not open the
  WebSocket; the README shows a session with `tokio-tungstenite`. An alias with no realtime
  route is refused with `realtime_unsupported`.

### Breaking

- Only for code that builds `Message` with a struct literal or destructures it without `..`:
  it now has a `content_parts` field. Code using the constructors (`Message::user`,
  `Message::tool`, ...) is unaffected.

## 2026.11.2

### Security

- Update `url` 2.5.8 to 2.5.9 in the locked dependencies (RUSTSEC-2026-0592).

## 2026.11.1

- No changes to this client; it is released with the gateway under the same version.

## 2026.11.0

- Released with the gateway under its calendar version: one tag, `v2026.11.0`,
  releases every component, and every client carries the gateway's version. The API is
  that of 0.2.0; nothing was removed or changed.
- Cargo treats every 2026.x version as compatible with 2026.11.0, so a caret
  requirement (`"2026.11"`) would accept any later 2026 release: pin the exact version,
  `qucelerate-ai-gateway = "=2026.11.0"`, and move it on purpose.
- bytes 1.12.2.

## 0.2.0

- Renamed for public release: the crate is `qucelerate-ai-gateway` (was `gateway-client`),
  imported as `qucelerate_ai_gateway`, and is published to crates.io. The User-Agent is
  `qucelerate-ai-gateway-rust/<version>`.
- Tool calling (D-032): `ChatRequest::tools`, `tool_choice` and `parallel_tool_calls`; `Message`
  carries `tool_calls` and `tool_call_id` (`Message::tool`, `Message::assistant_tool_calls`), and
  `MessageResponse` the model's `tool_calls`, with `to_message()`. `Role` gains `Tool` and
  `Message` two fields: code that matches `Role` exhaustively or builds `Message` literally
  needs a change.
- Batches (OpenAI's Batch API shape): `upload_batch_file`, `create_batch`, `batch`,
  `list_batches`, `cancel_batch` and `file_content`. A batch is created
  with an Idempotency-Key; its single read carries the gateway's `gateway` account
  (native or emulated jobs, cost).

## 0.1.0

The first release.

- An async client (`Client`, built with `Client::builder`) for chat, streaming
  chat and embeddings, on reqwest with rustls.
- Streams are a `Stream` of typed events. Each unfinished event is capped at
  16 MiB, and the client timeout bounds how long a stream takes to start.
- Response bodies are capped at 64 MiB (configurable), and error bodies at 1 MiB.
- Errors carry the gateway's problem code, status, request id and `Retry-After`,
  and retryable requests are retried with backoff.
- Passes the 25 conformance cases. Minimum supported Rust version: 1.85.
