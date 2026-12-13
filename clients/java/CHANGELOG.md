# Changelog: QuCelerate AI Gateway client (Java)

All notable changes to this client. Each release has a `## <version>` section,
which becomes its GitHub release notes (`clients/release/changelog.py`).
Since 2026.11.0 the client is released with the gateway, under the
calendar version (YYYY.M.PATCH, see the repository's CHANGELOG.md) of the
release that last changed it: a release that doesn't change the client has
no section here and doesn't publish it again; a
`### Breaking` heading marks a change that needs code changes. The client
implements the gateway's inference contract 1.0.0.

## 2026.12.23

### Changed

- The Maven Central publish waits up to 100 minutes for Central to validate
  and publish the bundle (`waitMaxTime` 6000 seconds), up from 50. The
  client's code is unchanged.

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

No changes to this client's code; it is released with the gateway under the same version.
Its Maven Central publish now waits up to 50 minutes for Central to validate and
publish (`waitMaxTime` 3000 seconds), instead of the plugin's 30.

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

- Reasoning effort (D-041): `ChatRequest.withReasoningEffort` and a `reasoningEffort` component
  (left out when `null`) say how hard a reasoning model thinks, on `chat`, `chatStream` and their
  async variants. `ReasoningEffort` is `NONE`, `MINIMAL`, `LOW`, `MEDIUM`, `HIGH`, `XHIGH` or
  `MAX`, sent in lower case. `ChatRequest`'s eight-, seven-, four- and two-argument constructors
  stay. Refusals come as `ProblemException` with `reasoning_effort_unsupported`.
- Browser apps (D-042): `GatewayClient.browserClientSecret` and `browserClientSecretAsync`,
  each taking `(model, origin, expiresIn, user)` or a `BrowserClientSecretRequest` (`model`,
  `origin`; `withExpiresIn`, `withUser`; null fields are not sent), post to
  `/api/inference/v1/client_secrets` and return a `BrowserClientSecret` (`value`, `expiresAt`
  in Unix seconds, `model`, `origin`, `requestId`; `toString()` leaves the secret out). A web
  page at `origin` sends the secret as its key, with Google's `@google/genai` SDK against the
  gateway's Gemini API endpoints, to call `model`. Call it from your server: it sends no
  `Idempotency-Key`, is retried on the same codes as every call, and is refused with
  `browser_credential_refused` when it carries an `Origin` header. A bad `origin` or
  `expiresIn` (60 to 3600) is `invalid_request_body`. A null `origin` (not sent; or
  `new BrowserClientSecretRequest(model)`) mints a server's secret (Gemini Live from Node, key in
  the URL), taken only from requests with no `Origin` header; its `origin()` is then null.

## 2026.12.2

### Added

- Structured output (D-040): `ChatRequest.withResponseFormat` and a `responseFormat`
  component (left out when `null`) ask for a JSON reply matching a schema, on `chat`,
  `chatStream` and their async variants. `ResponseFormat.jsonSchema(name, description, schema,
  strict)` and `jsonSchema(name, schema)` send `{"type": "json_schema", "json_schema": {...}}`
  (`ResponseFormat.JsonSchema`: `name`, `description`, `schema` as a `JsonNode`, `strict`);
  `ResponseFormat.text()` asks for no constraint. `ChatRequest`'s seven-, four- and
  two-argument constructors stay. The reply's JSON comes back as the message's ordinary text.
  Refusals come as `ProblemException` with `response_format_invalid` or
  `structured_output_unsupported`.

## 2026.12.1

- No changes to this client; it is released with the gateway under the same version.

## 2026.12.0

### Added

- Image input (D-036): a user message may carry content parts, text and images, instead of a
  string. `Message.userParts`, `ContentPart` (`text`, `imageUrl`, and `image`, which
  base64-encodes bytes into a `data:` URL; `dataUrl`) and `ContentPart.ImageUrl`. `Message`
  gains a `contentParts` component, sent as the content array when not empty; its four- and
  two-argument constructors stay, and string content is sent as before. A model alias whose
  deployments do not take images refuses the request with `images_unsupported`.
- Image generation (D-037): `GatewayClient.imageGenerations` and `imageGenerationsAsync`, each
  with and without `CallOptions`, post to `/api/inference/v1/images/generations` with an
  `Idempotency-Key` and the same retry policy as every call. `ImageGenerationRequest`
  (`model`, `prompt`; `withN`, `withSize`, `withQuality`, `withOutputFormat`, `withUser`) and
  `ImageGenerationResponse` (`created`, `model`, `data`, `usage`, `requestId`) with
  `ImageGenerationResponse.Image` (`b64Json`, `revisedPrompt`, and `bytes()`, the decoded
  image). `Usage` gains an `images` component, the images returned (`null` on every other
  operation); its seven-argument constructor stays. A body outside the contract's bounds
  is refused with `image_request_invalid`, options the route cannot make with
  `image_options_unsupported`.
- Audio (D-038): `GatewayClient.audioTranscriptions` and `audioTranscriptionsAsync` post a
  multipart form to `/api/inference/v1/audio/transcriptions`: `TranscriptionRequest` (`model`,
  `file` bytes sent as given, `fileName`, `audio` when `null`; `withFileName`, `withLanguage`,
  `withPrompt`, `withTemperature`, `withUser`), always asking for JSON, returning
  `TranscriptionResponse` (`text`, `usage`, `requestId`). The form is built once under a
  random boundary, so a retry resends the same bytes. `GatewayClient.audioSpeech` and
  `audioSpeechAsync` post `SpeechRequest` (`model`, `input`, `voice`; `withInstructions`,
  `withSpeed`, `withResponseFormat`, `withUser`) to `/api/inference/v1/audio/speech` and
  return `SpeechResponse` (`audio` bytes, `contentType`, `usage` read from the
  `X-Gateway-Usage-*` headers, `null` when none is sent, and `requestId`). Each call comes
  with and without `CallOptions`, with an `Idempotency-Key` and the same retry policy as
  every call. `TranscriptionRequest` and `SpeechResponse` compare their bytes in `equals`.
  `ContentPart.audio` (bytes and `wav` or `mp3`, base64-encoded) and `ContentPart.inputAudio`
  make an `input_audio` part, `ContentPart.InputAudio` its clip (a new `inputAudio`
  component of `ContentPart`). `Usage` gains
  `audioInputTokens`, `audioOutputTokens`, `audioSeconds` and `characters` (`null` where not
  counted); its seven- and eight-argument constructors stay. New problem codes:
  `audio_request_invalid`, `audio_options_unsupported`, `audio_input_unsupported`.
- Realtime voice (D-039): `GatewayClient.realtimeClientSecret` and
  `realtimeClientSecretAsync`, each taking `(model, expiresIn, user)` or a
  `RealtimeClientSecretRequest` (`model`; `withExpiresIn`, `withUser`; null fields are not
  sent), post to `/api/inference/v1/realtime/client_secrets` and return a
  `RealtimeClientSecret` (`value`, `expiresAt` in Unix seconds, `model`, `requestId`;
  `toString()` redacts the value). A mint sends no `Idempotency-Key` (a retried mint only
  makes another secret) and is retried on the same codes as every call. `realtimeUri(model)`
  gives the session's `wss://` (or `ws://`) URI, `realtimeHeaders()` the bearer header for a
  server, and the static `realtimeSubprotocols(secret)` the subprotocols a browser offers
  (`realtime`, `gateway-client-secret.<secret>`). The README shows a whole session with
  `java.net.http.WebSocket`; the client holds no WebSocket session itself.

### Breaking

- Only for record patterns that list every component (`case Usage(var a, ...)`,
  `case Message(...)`): `Usage` has new `images`, `audioInputTokens`, `audioOutputTokens`,
  `audioSeconds` and `characters` components and `Message` a new `contentParts` component.
  The released constructors (`Usage`'s seven-argument one, `Message`'s four- and
  two-argument ones) and every accessor are unaffected.

## 2026.11.2

- No changes to this client; it is released with the gateway under the same version.

## 2026.11.1

- No changes to this client; it is released with the gateway under the same version.

## 2026.11.0

- Released with the gateway under its calendar version: one tag, `v2026.11.0`,
  releases every component, and every client carries the gateway's version. The API is
  that of 0.2.0; nothing was removed or changed.
- `com.qucelerate:qucelerate-ai-gateway:2026.11.0`.
- jackson-databind 2.23.0.

## 0.2.0

- Renamed for public release: the artifact is `com.qucelerate:qucelerate-ai-gateway` (was
  `dev.qucelerate:gateway-client`) and the package `com.qucelerate.aigateway` (was
  `dev.qucelerate.gateway.client`; the automatic module name follows). It is published to
  Maven Central with sources and javadoc jars. The User-Agent is
  `qucelerate-ai-gateway-java/<version>`.
- Tool calling (D-032): `ChatRequest.withTools`, `withToolChoice` and `withParallelToolCalls`;
  `Message` carries `toolCalls` and `toolCallId` (`Message.tool`, `Message.assistant(content, calls)`),
  and `MessageResponse` the model's `toolCalls`, with `toMessage()`. The records gain components;
  their old constructors remain.
- Batches (OpenAI's Batch API shape): `uploadBatchFile`, `createBatch`, `batch`,
  `listBatches`, `cancelBatch` and `fileContent`, blocking and async. A batch is created
  with an Idempotency-Key; its single read carries the gateway's `gateway` account
  (native or emulated jobs, cost).

## 0.1.0

The first release, published as `dev.qucelerate:gateway-client:0.1.0`.

- `GatewayClient` for chat, streaming chat and embeddings, each with a
  blocking form and a `CompletableFuture` form. Streams are also available
  as a `Flow.Publisher`.
- Java 17 or later. It depends only on `java.net.http` and Jackson.
- Errors carry the gateway's problem code, status, request id and `Retry-After`.
  Retryable requests are retried with backoff, and cancelling a call stops its retries.
- Passes the 25 conformance cases, both synchronous and asynchronous.
