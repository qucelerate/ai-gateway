# HTTP endpoints

## Shared headers

Every documented endpoint requires `Authorization: Bearer <key>` and `Idempotency-Key: <opaque-id>`. `X-Request-Id` is optional. Send `Content-Type: application/json` for JSON requests.

## Chat

`POST /api/inference/v1/chat/completions` accepts `model` and `messages` and returns JSON. Use the stream variant when you need incremental output. A request may also define `tools` the model can call, with `tool_choice` and `parallel_tool_calls`; see [tool calling](/quickstarts/tools.md).

## Streaming chat

`POST /api/inference/v1/chat/completions/stream` returns `text/event-stream`, `Cache-Control: no-store`, and named events. It is not resumable. `response.completed` and `error` are terminal.

## Embeddings

`POST /api/inference/v1/embeddings` accepts a model name up to 128 characters and an `input` array of 1–128 strings. Each input string may contain 1–131,072 characters. It returns a list response.

## Image generation

`POST /api/inference/v1/images/generations` accepts a model name, a `prompt` of 1–32,000 characters, `n` from 1 to 4, and optional `size`, `quality` (one of the combinations the model name offers) and `output_format` (`png`, `jpeg` or `webp`). It returns the images base64-encoded in `data[].b64_json`, never as links. See [Image generation](/quickstarts/image-generation.md).

## Audio

`POST /api/inference/v1/audio/transcriptions` takes a `multipart/form-data` form: `file` (FLAC, MP3, MP4, Ogg, WAV or WebM, at most 25 MB), `model`, and optional `language`, `prompt`, `temperature` (0–1) and `response_format` (`json` or `text`). It returns `{"text", "usage"}`, or the transcript as `text/plain`.

`POST /api/inference/v1/audio/speech` accepts a model name, `input` of 1–4,096 characters, `voice`, and optional `instructions`, `speed` (0.25–4) and `response_format` (`mp3`, `opus`, `aac`, `flac`, `wav` or `pcm`). It returns the audio, not streamed, with its usage in `X-Gateway-Usage-*` headers.

Chat messages may carry `input_audio` parts (base64 WAV or MP3). See [Audio](/quickstarts/audio.md).

## Realtime voice

`GET /api/inference/v1/realtime?model=<alias>` upgrades to a WebSocket (HTTP/1.1, or an extended CONNECT over HTTP/2; not HTTP/3) carrying OpenAI Realtime events as JSON text frames. It takes no `Idempotency-Key`. Authenticate with `Authorization: Bearer <key>`, or from a browser with a client secret offered as the subprotocol `gateway-client-secret.<secret>` beside `realtime`. Each response is held before it starts and charged at its reported usage; a refusal after the upgrade is an `error` event, and a close with code 1008 when a budget or limit ends the session.

`POST /api/inference/v1/realtime/client_secrets` takes `model`, and optional `expires_in` (10–600 seconds, 60 by default) and `user`, and returns `{"value", "expires_at", "model"}`: a single-use secret for one session on that alias. It takes no `Idempotency-Key`. See [Realtime voice](/quickstarts/realtime.md).

## Gemini API shape

`POST /api/inference/gemini/v1beta/models/<alias>:generateContent`, `:streamGenerateContent`, `:embedContent` and `:batchEmbedContents` (also under `/v1`) take and return Google's Gemini API shapes, for apps on Google's SDKs. They take the gateway key in `x-goog-api-key` or `Authorization`, and an optional `Idempotency-Key`; errors are Google's error shape with the problem code in an `ErrorInfo` detail. They are not in the OpenAPI artifact, which describes the gateway's own API. See [Gemini API apps](/quickstarts/gemini-api.md).

For exact schemas, response fields, and status references, use the [OpenAPI JSON artifact](/openapi/inference-v1.json).
