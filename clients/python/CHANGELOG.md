# Changelog: qucelerate-ai-gateway (Python)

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

- Reasoning effort (D-041): `Client.chat` and `Client.chat_stream` (and their `AsyncClient`
  counterparts) take `reasoning_effort`, one of `"none"`, `"minimal"`, `"low"`, `"medium"`,
  `"high"`, `"xhigh"` or `"max"` (the `ReasoningEffort` type), left out when None. A model alias
  whose route does not take the level refuses the request with `reasoning_effort_unsupported`, and
  an unknown level is `reasoning_effort_invalid`, both as `ProblemError`.
- Browser apps (D-042): `Client.browser_client_secret(model, origin=None, *, expires_in=None,
  user=None, request_id=None)` and its `AsyncClient` counterpart mint a browser client secret
  (`POST /api/inference/v1/client_secrets`) that a web page at `origin` sends as its key, with
  Google's `@google/genai` SDK against the gateway's Gemini API endpoints, to call the alias
  `model`. It returns a `BrowserClientSecret` (`value`, `expires_at`, `model`, `origin`,
  `request_id`; `repr` hides `value`). Call it from your server: the call sends no
  `Idempotency-Key`, is retried on the same codes as every call, and is refused with
  `browser_credential_refused` when it carries an `Origin` header. A bad `origin` or
  `expires_in` (60 to 3600) is `invalid_request_body`. With `origin` left out (None), the
  secret is a server's secret (Gemini Live from Node, key in the URL), taken only from requests
  with no `Origin` header; its `origin` is then None.

## 2026.12.2

### Added

- Structured output (D-040): `Client.chat` and `Client.chat_stream` (and their `AsyncClient`
  counterparts) take `response_format`, a `JsonSchemaFormat(name, schema, description=None,
  strict=None)` or its wire dict, sent as `{"type": "json_schema", "json_schema": {...}}` and
  left out when None. `schema` is a JSON Schema whose `type` is `object`; `{"type": "text"}`
  asks for no constraint. The reply's JSON comes back as the message's ordinary text. A bad
  format is refused with `response_format_invalid`, and a model alias whose route does not take
  structured output with `structured_output_unsupported`, both as `ProblemError`.

## 2026.12.1

- No changes to this client; it is released with the gateway under the same version.

## 2026.12.0

### Added

- Image input (D-036): a user message's `content` may be a list of content parts, text and
  images, instead of a string: `TextContentPart`, `ImageContentPart` (a base64 `data:` URL and
  an optional `detail`; `ImageContentPart.from_bytes(data, media_type)` encodes the bytes) and
  `image_data_url`. Dict messages may carry parts as dicts or these classes. String content is
  sent as before. A model alias whose deployments do not take images refuses the request with
  `images_unsupported`.
- Image generation (D-037): `Client.image_generations(model, prompt, *, n=None, size=None,
  quality=None, output_format=None, user=None, idempotency_key=None, request_id=None)` and
  its `AsyncClient` counterpart call `POST /api/inference/v1/images/generations`, with an
  `Idempotency-Key` and the same retry rule as every other call. They return an
  `ImageGenerationResponse` (`created`, `model`, `data`, `usage`, `request_id`); each
  `GeneratedImage` has `b64_json`, an optional `revised_prompt` and `bytes()`, which decodes
  it, and `response.images` lists every image's bytes. `Usage` gains `images`, the images
  returned, set on image generation only (None and left out of `to_dict()` elsewhere).
  Refusals come as `ProblemError` with `image_request_invalid` or `image_options_unsupported`.
- Audio (D-038): `Client.audio_transcriptions(model, file, *, filename=None, language=None,
  prompt=None, temperature=None, user=None, idempotency_key=None, request_id=None)` sends
  `POST /api/inference/v1/audio/transcriptions` as a multipart form (built once, so a retry
  resends it unchanged; `response_format` is always `json`). `file` is the clip's bytes, a path,
  or a binary file object, sent as is; `filename` defaults to its base name, else `audio`. It
  returns a `TranscriptionResponse` (`text`, `usage`, `request_id`).
  `Client.audio_speech(model, input, voice, *, instructions=None, speed=None,
  response_format=None, user=None, idempotency_key=None, request_id=None)` calls
  `POST /api/inference/v1/audio/speech` and returns a `SpeechResponse`: `audio` (the body's
  bytes), `content_type`, `request_id`, and `usage` read from the `X-Gateway-Usage-*` headers
  (None when none is sent; `to_dict()` gives `audio` as base64). Both have `AsyncClient`
  counterparts, an `Idempotency-Key` and the usual retry rule.
- Audio input in chat (D-038): `InputAudioContentPart` (`data` in base64, `format` `wav` or
  `mp3`; `InputAudioContentPart.from_bytes(data, format)` encodes the bytes), sent as an
  `input_audio` part. A model alias whose deployments do not take audio refuses it with
  `audio_input_unsupported`.
- `Usage` gains `audio_input_tokens`, `audio_output_tokens`, `audio_seconds` and `characters`,
  each None and left out of `to_dict()` where not counted. `Usage.quality` and
  `Usage.completeness` are typed `Optional[str]`: a speech call's usage has them None when the
  gateway sent no such header. Audio refusals come as `ProblemError` with
  `audio_request_invalid` or `audio_options_unsupported`.
- Realtime voice (D-039): `Client.realtime_client_secret(model, *, expires_in=None, user=None,
  request_id=None)` and its `AsyncClient` counterpart mint a single-use client secret
  (`POST /api/inference/v1/realtime/client_secrets`) for a browser session, returning a
  `RealtimeClientSecret` (`value`, `expires_at`, `model`, `request_id`; `repr` hides `value`).
  The call sends no `Idempotency-Key` and is retried on the same codes as every call.
  `realtime_url(model)` gives the session's `wss://` (or `ws://`) URL, `realtime_headers()` the
  bearer header for a server, and `realtime_subprotocols(secret)` (a function, and a static
  method on both clients) the subprotocols a secret is offered with. The client does not open
  the WebSocket; the README shows a session with `websockets`. An alias with no realtime route
  is refused with `realtime_unsupported`.

## 2026.11.2

- No changes to this client; it is released with the gateway under the same version.

## 2026.11.1

- No changes to this client; it is released with the gateway under the same version.

## 2026.11.0

### Breaking

- Python 3.10 or later (`requires-python = ">=3.10"`): Python 3.9 reached its end of life
  in October 2025. Tested on 3.10 and 3.13.

### Changed

- Released with the gateway under its calendar version: one tag, `v2026.11.0`,
  releases every component, and every client carries the gateway's version. The API is
  that of 0.2.0; nothing was removed or changed.
- Supersedes 0.2.0 on PyPI: 2026.11.0 sorts after it, so `pip install --upgrade
  qucelerate-ai-gateway` moves to it, and `qucelerate-ai-gateway>=0.2` accepts it.

## 0.2.0

- Renamed for public release: the distribution is `qucelerate-ai-gateway` (was
  `gateway-client`) and the import package `qucelerate_ai_gateway` (was `gateway_client`);
  it is published to PyPI. The User-Agent is `qucelerate-ai-gateway-python/<version>`.
- Tool calling (D-032): `chat` and `chat_stream` take `tools` (`Tool` or dicts), `tool_choice` and
  `parallel_tool_calls`; `Message` carries `tool_calls` and `tool_call_id`, and `MessageResponse`
  the model's `tool_calls` (`ToolCall`), with `to_message()` to continue the conversation.
- Batches (OpenAI's Batch API shape): `upload_batch_file`, `create_batch`, `batch`,
  `list_batches`, `cancel_batch` and `file_content`, sync and async. A batch is created
  with an Idempotency-Key; its single read carries the gateway's `gateway` account
  (native or emulated jobs, cost).

## 0.1.0

The first release.

- A synchronous `Client` and an asyncio `AsyncClient` for chat, streaming chat
  and embeddings. Python 3.9 or later; the only dependency is `httpx`.
- Streams yield typed events. Each unfinished event is capped at 16 MiB, and
  the client timeout bounds how long a stream takes to start.
- Response bodies are capped at 64 MiB (configurable), and error bodies at 1 MiB.
- Errors carry the gateway's problem code, status, request id and `Retry-After`,
  and retryable requests are retried with backoff.
- Passes the 25 conformance cases.
