# Changelog: QuCelerate AI Gateway client (Go)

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

- Reasoning effort (D-041): `ChatRequest.ReasoningEffort` (a `ReasoningEffort` string, left out
  when empty) says how hard a reasoning model thinks, on `Chat` and `ChatStream`; the constants
  `ReasoningEffortNone` to `ReasoningEffortMax` name the levels. Refusals come as a
  `*ProblemError` with `reasoning_effort_invalid` or `reasoning_effort_unsupported`.
- Browser apps (D-042): `Client.BrowserClientSecret(ctx, BrowserClientSecretRequest{Model,
  Origin, ExpiresIn, User})` mints a browser client secret (`POST
  /api/inference/v1/client_secrets`) that a web page at `Origin` sends as its key, with Google's
  `@google/genai` SDK against the gateway's Gemini API endpoints, to call `Model`. It returns a
  `*BrowserClientSecret` (`Value`, `ExpiresAt` in Unix seconds, `Model`, `Origin`,
  `RequestID`), which formats `Value` redacted. Call it from your server: it sends no
  `Idempotency-Key` (`WithIdempotencyKey` has no effect), is retried on the same codes as every
  call, and is refused with `browser_credential_refused` when it carries an `Origin` header. A
  bad `Origin` or `ExpiresIn` (60 to 3600) is `invalid_request_body`.
  An empty `Origin` is left out: the secret is then a server's secret (Gemini Live from Node, key
  in the URL), taken only from requests with no `Origin` header, and its `Origin` is empty.

## 2026.12.2

### Added

- Structured output (D-040): `ChatRequest.ResponseFormat` (a `*ResponseFormat`, left out when
  nil) asks for a JSON reply matching a schema, on `Chat` and `ChatStream`.
  `JSONSchemaFormat(name, description, schema, strict)` builds
  `{"type": "json_schema", "json_schema": {...}}` (`JSONSchema`: `Name`, `Description`,
  `Schema` as `json.RawMessage`, `Strict`); `ResponseFormatText` asks for no constraint. The
  reply's JSON comes back as the message's ordinary text. Refusals come as a `*ProblemError`
  with `response_format_invalid` or `structured_output_unsupported`.

## 2026.12.1

- No changes to this client; it is released with the gateway under the same version.

## 2026.12.0

### Added

- Audio (D-038): `Client.AudioTranscriptions` calls `POST /api/inference/v1/audio/transcriptions`
  with a `TranscriptionRequest` (`File`, `FileName`, `Model`, `Language`, `Prompt`,
  `Temperature`, `User`), sent as a multipart form with a random boundary and always
  `response_format=json`, and returns a `TranscriptionResponse` (`Text`, `Usage`, `RequestID`).
  `Client.AudioSpeech` calls `POST /api/inference/v1/audio/speech` with a `SpeechRequest`
  (`Model`, `Input`, `Voice`, `Instructions`, `Speed`, `ResponseFormat`, `User`;
  `SpeechFormatMP3`, `SpeechFormatOpus`, `SpeechFormatAAC`, `SpeechFormatFLAC`,
  `SpeechFormatWAV`, `SpeechFormatPCM`) and returns a `SpeechResponse` (`Audio`, `ContentType`,
  `Usage` from the `X-Gateway-Usage-*` headers, `RequestID`). Both send an `Idempotency-Key`
  and retry as embeddings do; a retried transcription resends the same form. A user message
  may carry an audio clip: `InputAudioPart`, `InputAudio`, `ContentPartInputAudio`,
  `AudioFormatWAV`, `AudioFormatMP3`. `Usage` gains `AudioInputTokens`, `AudioOutputTokens`,
  `AudioSeconds` and `Characters` (nil where not counted). Refusals include the new
  `audio_request_invalid`, `audio_options_unsupported` and `audio_input_unsupported` problem
  codes.
- Realtime voice (D-039): `Client.RealtimeClientSecret` calls
  `POST /api/inference/v1/realtime/client_secrets` with a `RealtimeClientSecretRequest` (`Model`,
  `ExpiresIn`, `User`) and returns a `RealtimeClientSecret` (`Value`, `ExpiresAt`, `Model`,
  `RequestID`; `Value` formats redacted). It sends no `Idempotency-Key` (a retry only mints
  another secret) and retries on the same codes as every call. `Client.RealtimeURL` gives a
  session's WebSocket URL (`wss`/`ws`), `Client.RealtimeHeader` its bearer header, and
  `RealtimeSubprotocols` the subprotocols a browser offers with a secret (`RealtimeSubprotocol`,
  `RealtimeSecretSubprotocolPrefix`). The README shows a session with `github.com/coder/websocket`;
  the module adds no dependency. Refusals include the new `realtime_unsupported` and
  `realtime_request_invalid` problem codes.
- Image generation (D-037): `Client.ImageGenerations` calls
  `POST /api/inference/v1/images/generations` with an `ImageGenerationRequest` (`Model`, `Prompt`,
  `N`, `Size`, `Quality`, `OutputFormat`, `User`; `ImageFormatPNG`, `ImageFormatJPEG`,
  `ImageFormatWebP`) and returns an `ImageGenerationResponse` (`Created`, `Model`, `Data`, `Usage`,
  `RequestID`) of `ImageData` (`B64JSON`, `RevisedPrompt`); `ImageData.Bytes` decodes an image.
  It sends an `Idempotency-Key` and retries as embeddings do. `Usage.Images` counts the images
  returned (nil on other operations). Refusals include the new `image_request_invalid` and
  `image_options_unsupported` problem codes.
- Image input (D-036): a user message may carry content parts, text and images, instead of a
  string. `Message.ContentParts` (sent as the content array when not empty), `UserParts`,
  `ContentPart`, `ImageURL`, `TextPart`, `ImageURLPart`, `ImagePart` (base64-encodes bytes into
  a `data:` URL) and `ImageDataURL`. `Message` now reads content given as an array too. String
  content is sent as before. A model alias whose deployments do not take images refuses the
  request with `images_unsupported`.

## 2026.11.2

- No changes to this client; it is released with the gateway under the same version.

## 2026.11.1

- No changes to this client; it is released with the gateway under the same version.

## 2026.11.0

- Released with the gateway under its calendar version: one tag, `v2026.11.0`,
  releases every component, and every client carries the gateway's version. The API is
  that of 0.2.0; nothing was removed or changed.
- A Go module cannot have a major version of 2 or more without a path suffix, so the module
  version is `v0.202611.0` (the tag `clients/go/v0.202611.0`):
  `go get github.com/qucelerate/ai-gateway/clients/go@v0.202611.0`. `gateway.Version` and
  the User-Agent say `2026.11.0`.

## 0.2.0

- Renamed for public release: the module is `github.com/qucelerate/ai-gateway/clients/go`
  (was `github.com/qucelerate/gateway/clients/go`); the package name stays `gateway`. The
  Go module proxy serves it from `clients/go/v<version>` tags. The User-Agent is
  `qucelerate-ai-gateway-go/<version>`.
- Tool calling (D-032): `ChatRequest.Tools`, `ToolChoice` and `ParallelToolCalls`; `Message`
  carries `ToolCalls` and `ToolCallID`, and `MessageResponse` the model's `ToolCalls`, with
  `ToMessage()`. `RoleTool` and `Bool` are new.
- Batches (OpenAI's Batch API shape): `UploadBatchFile`, `CreateBatch`, `Batch`,
  `ListBatches`, `CancelBatch` and `FileContent`. A batch is created
  with an Idempotency-Key; its single read carries the gateway's `gateway` account
  (native or emulated jobs, cost).

## 0.1.0

The first release.

- `gateway.NewClient` for chat, streaming chat and embeddings, using only the
  standard library. Go 1.22 or later.
- Streams are read event by event. Each unfinished event is capped at 16 MiB,
  and the client timeout bounds how long a stream takes to start.
- Response bodies are capped at 64 MiB (configurable), and error bodies at 1 MiB.
- Errors carry the gateway's problem code, status, request id and `Retry-After`,
  and retryable requests are retried with backoff.
- Passes the 25 conformance cases, on 64-bit and 32-bit platforms.
