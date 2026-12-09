# HTTP endpoints

## Shared headers

Every documented endpoint requires `Authorization: Bearer <key>` and `Idempotency-Key: <opaque-id>`. `X-Request-Id` is optional. Send `Content-Type: application/json` for JSON requests.

## Observe an inference key's identity

`GET /api/inference/v1/identity` uses the actual inference API key, with
`inference` scope. It returns verified organization, service-account and API-key
UUIDs, sorted scopes and the independently configured deployment issuer. It
accepts no query/account selector and returns `Cache-Control: no-store`.

Set `GATEWAY_IDENTITY_ISSUER` to a stable, deployment-specific value matching
`[a-z][a-z0-9-]{0,63}`. There is no hostname/Host fallback; when unset, this
endpoint returns 503 after authentication while existing inference stays enabled.
Admin/browser credentials are not substitutes. No provider, reservation or
inference trace is created; existing throttled key last-used telemetry remains.

This is a point-in-time observation, not admission permission. Probe and dispatch
must use the same resolved bearer/base URL; compare the actual key/account and
deployment IDs. Rotation changes key ID without automatically revoking the old
key, and must not reset the service-account idempotency namespace. Never store
or return the bearer in application intent or control metadata.

## Chat

`POST /api/inference/v1/chat/completions` accepts `model` and `messages` and returns JSON. Use the stream variant when you need incremental output. A request may also define `tools` the model can call, with `tool_choice` and `parallel_tool_calls`; see [tool calling](/quickstarts/tools.md).

Where the organization caches the alias, the response carries `Gateway-Cache: hit` or `miss`, and a hit's body a `cache` object with zero `usage`; send `Gateway-Cache: off` to keep a request out of the cache. See [response caching](/architecture/caching.md).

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

## Models

`GET /api/inference/v1/models` lists the aliases the key may call, in OpenAI's list shape (`{"object": "list", "data": [{"id", "object": "model", "created": 0, "owned_by": "gateway", "operations", "max_output_tokens"}]}`), sorted by id: those the active catalog release routes to a deployment the organization's routing policy permits, for operations the key's scopes cover. `GET /api/inference/v1/models/<alias>` returns one, or `404 model_unavailable`. Neither takes an `Idempotency-Key` or holds anything.

## Realtime voice

`GET /api/inference/v1/realtime?model=<alias>` upgrades to a WebSocket (HTTP/1.1, or an extended CONNECT over HTTP/2; not HTTP/3) carrying OpenAI Realtime events as JSON text frames. It takes no `Idempotency-Key`. Authenticate with `Authorization: Bearer <key>`, or from a browser with a client secret offered as the subprotocol `gateway-client-secret.<secret>` beside `realtime`. Each response is held before it starts and charged at its reported usage; a refusal after the upgrade is an `error` event, and a close with code 1008 when a budget or limit ends the session.

`POST /api/inference/v1/realtime/client_secrets` takes `model`, and optional `expires_in` (10–600 seconds, 60 by default) and `user`, and returns `{"value", "expires_at", "model"}`: a single-use secret for one session on that alias. It takes no `Idempotency-Key`. See [Realtime voice](/quickstarts/realtime.md).

## Gemini API shape

`POST /api/inference/gemini/v1beta/models/<alias>:generateContent`, `:streamGenerateContent`, `:countTokens`, `:embedContent` and `:batchEmbedContents`, and `GET .../models` and `.../models/<alias>` (also under `/v1`) take and return Google's Gemini API shapes, for apps on Google's SDKs. They take the gateway key in `x-goog-api-key` or `Authorization`, and an optional `Idempotency-Key`; errors are Google's error shape with the problem code in an `ErrorInfo` detail. They are not in the OpenAPI artifact, which describes the gateway's own API. See [Gemini API apps](/quickstarts/gemini-api.md).

`GET /api/inference/gemini/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent` (also `v1alpha` and `v1`) upgrades to a WebSocket speaking Gemini Live, as `@google/genai`'s `ai.live.connect` opens it. The key in `?key=` must be a browser client secret (a gateway key there is refused with `403 browser_credential_refused`); a server may send a gateway key in `x-goog-api-key` or `Authorization` instead. The session opens on the alias the client's `setup` names (a secret's own alias only) and is a realtime session on its route, held and charged per response. Refusals before the upgrade are Google's error shape; after it, a close with code 1007 (a field the gateway cannot take, named), 1008 (a credential, budget or limit), 1011 (a provider failure) or 1000, the problem code first in the reason. See [Gemini API apps](/quickstarts/gemini-api.md#live).

## Browser apps

`POST /api/inference/v1/client_secrets` takes `model`, and optional `origin` (the page's origin exactly as its browser sends it, such as `https://app.example.com`), `expires_in` (60–3,600 seconds, 600 by default) and `user`, and returns `{"value", "expires_at", "model", "origin"}`: a browser client secret (`gwbs_...`) the page sends in place of a key, on every call, until it expires. Without `origin` (null in the answer) it is a server's secret, taken only from requests that carry no `Origin`: for Gemini Live, whose SDK sends its key in the URL. Mint it on your server with an `inference` key, for an alias the key may call for chat, image generation, embeddings or realtime; it takes no `Idempotency-Key`, and a request carrying an `Origin` header is refused. The Gemini API shape's endpoints answer browsers' CORS preflights, and take a request with an `Origin` header only with a secret minted for that origin and the alias in its path (else `403 browser_credential_refused`). Revoking the minting key ends its secrets at once. See [Gemini API apps](/quickstarts/gemini-api.md#browser-apps).

## MCP servers

`POST /api/mcp/v1/<server>` speaks MCP's streamable HTTP transport (`2025-06-18`, and `2025-03-26`'s subset) to the organization's MCP server of that name, with a key holding the `mcp` scope. Each POST carries one JSON-RPC message as `application/json` (a batch is refused with a JSON-RPC error); the answer is JSON or `text/event-stream`. `initialize` returns the gateway's `Mcp-Session-Id`, which every later request sends; it is bound to the key. `MCP-Protocol-Version` and `Gateway-End-User` are honoured. `DELETE` with the session id ends the session (`204`); `GET` answers `405`. `tools/list` shows only approved tools the server's policy permits, and a `tools/call` for any other tool, over the policy's limits or over budget gets a JSON-RPC error and is never sent; an admitted call is reserved and settled at its tool's price. Errors before a session exists are problem documents (`mcp_server_not_found`, `mcp_server_not_permitted`, `mcp_session_required`, `mcp_session_not_found`, `mcp_request_invalid`, `mcp_server_unavailable`, `mcp_server_timeout`). These routes are not in the OpenAPI artifact, which describes the inference API. See [MCP servers](/quickstarts/mcp.md).

For exact schemas, response fields, and status references, use the [OpenAPI JSON artifact](/openapi/inference-v1.json).
