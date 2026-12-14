# Gemini API apps

The gateway also speaks the Gemini API's own shape, so an app written for it (one built in Google AI Studio, or any app on Google's `@google/genai` SDK) runs through the gateway with only its base URL and key changed. Requests go through the same routing, budgets, rate limits, end users and traces as the OpenAI-shaped API, and the model name is a gateway alias: an alias that routes to OpenAI, Anthropic or Bedrock answers in Gemini's shape too.

## Point the SDK at the gateway

Give the SDK a gateway inference key (it sends it as `x-goog-api-key`) and the gateway's Gemini base URL:

```js
import { GoogleGenAI } from '@google/genai';

const ai = new GoogleGenAI({
  apiKey: process.env.GATEWAY_API_KEY,
  httpOptions: { baseUrl: `${process.env.GATEWAY_BASE_URL}/api/inference/gemini` },
});

const response = await ai.models.generateContent({
  model: 'flash', // a gateway alias
  contents: 'What is a gateway?',
  config: { systemInstruction: 'Answer in one sentence.' },
});
console.log(response.text);
```

In Python, `genai.Client(api_key=..., http_options={"base_url": f"{base}/api/inference/gemini"})` does the same. The key must be the gateway's, never a Google key: the gateway calls Google (or another provider) with its own connection's credentials. It is read from `x-goog-api-key` or `Authorization: Bearer`; a key in the URL (`?key=`) is not taken, since proxies log URLs.

Embeddings need a key with the `embeddings` scope, as on the OpenAI-shaped API.

Call the gateway from your server, never from a web page: a page would have to hold the key, and the gateway grants no cross-origin requests. Apps that AI Studio builds to run in the browser call Gemini from the page, so move that call to a small server route first (AI Studio's own advice for a production key).

## What is served

Under `/api/inference/gemini/v1beta` (and `/v1`):

| Method | Notes |
| --- | --- |
| `models/{alias}:generateContent` | Text, images and audio in, text and function calls out. Asking for images (`responseModalities` with `IMAGE`) makes images instead: see [Image output](#image-output). |
| `models/{alias}:streamGenerateContent` | Server-sent events (`alt=sse`, which the SDKs ask for): text as it comes, each function call whole, usage in the last event. |
| `models/{alias}:embedContent`, `:batchEmbedContents` | Text only. |
| `models/{alias}:countTokens` | `contents`, or a whole request in `generateContentRequest`. Answers `totalTokens`, counted as the gateway would reserve the request: exactly, by the provider, where the alias's route counts that way, otherwise the route's upper bound (more than the provider will count). A prompt over the route's input cap is refused as the request would be. Nothing is held or charged. |
| `GET models`, `GET models/{alias}` | The aliases the key may call that serve chat, image generation or embeddings, with `supportedGenerationMethods` and the chat route's `outputTokenLimit`, all in one page. |
| `BidiGenerateContent` (WebSocket) | Gemini Live, as `ai.live.connect` opens it, on any alias with a realtime route: see [Live](#live). |

Anything else (files, caches, tuned models) answers with an error.

## What a request may hold

- **Contents** of `user` and `model` turns, with `systemInstruction`. Parts are `text`, `inlineData` (images as PNG, JPEG, GIF or WebP; audio as WAV or MP3, at most 20 images and 4 clips a request), and `functionCall` / `functionResponse`. `fileData` (a file URI) is refused: send the bytes inline.
- **Function calling:** `tools` with `functionDeclarations` (`parameters` in Gemini's schema, or `parametersJsonSchema`), and `toolConfig.functionCallingConfig` with mode `AUTO`, `ANY` (with at most one allowed function name) or `NONE`. A response's `functionCall` carries an `id`, and on Gemini 3 a `thoughtSignature`: send the model's turn back as it came, as the SDK's chats do, and answer each call with a `functionResponse` (by `id`, or by name in order).
- **`generationConfig`:** `temperature`, `maxOutputTokens`, `candidateCount` 1, `responseModalities` `["TEXT"]`, and `responseMimeType` `text/plain` or `application/json`.
- **Sampling:** `topP`, `topK`, `stopSequences` and `seed` in `generationConfig` become the gateway's `top_p`, `top_k`, `stop` and `seed`, with their bounds and reach whatever provider the alias routes to ([sampling options](/quickstarts/openai-sdk.md#sampling-options)). An alias with a deployment that has no `topK` answers `sampling_unsupported`.
- **Structured output:** `responseMimeType: application/json` with `responseSchema` (Gemini's schema) or `responseJsonSchema` (JSON Schema). The schema's type must be `OBJECT`: wrap a list or a single value in an object. The alias must take [structured output](/quickstarts/structured-output.md), whatever provider it routes to; one that does not answers `structured_output_unsupported`. JSON without a schema is refused: say what you want in a schema.
- **Thinking:** `thinkingConfig.thinkingLevel` (`MINIMAL`, `LOW`, `MEDIUM`, `HIGH` or `XHIGH`, in either case) becomes the gateway's [reasoning effort](/quickstarts/reasoning.md), whatever provider the alias routes to. The alias must take that level; one that does not answers `reasoning_effort_unsupported`. `thinkingBudget` is refused: use `thinkingLevel`. `includeThoughts: true` is refused: the gateway does not return thoughts.

Everything else is refused with `400 INVALID_ARGUMENT` and the field named, before anything is held or sent, rather than ignored: `thinkingConfig.thinkingBudget` and `includeThoughts`, other sampling options (penalties, `responseLogprobs`), `safetySettings`, `cachedContent`, Google Search, code execution and URL context tools, speech output (use the gateway's [audio](/quickstarts/audio.md) API), and embedding options (`taskType`, `title`, `outputDimensionality`).

## Image output

A `generateContent` (or `streamGenerateContent`) request whose `generationConfig.responseModalities` includes `IMAGE` is served by the alias's [image generation](/quickstarts/image-generation.md) route, as Gemini image models are asked:

```ts
const response = await ai.models.generateContent({
  model: "images",
  contents: "A lighthouse at dusk, watercolour",
  config: { responseModalities: ["IMAGE"], imageConfig: { aspectRatio: "16:9" } },
});
const image = response.candidates[0].content.parts[0].inlineData; // { mimeType, data }
```

- **The prompt** is one `user` turn of text. A conversation, an image to edit, `systemInstruction`, tools and sampling options are refused by name.
- **`imageConfig.aspectRatio`** picks the route's first size option of that ratio, whether the option is written as that ratio (`16:9`) or in pixels of it (`1536x1024` is `3:2`). **`imageConfig.imageSize`** (`1K`, `2K`, `4K`) picks the quality option of that name. Either left out takes the route's default; an option the route does not have answers `image_options_unsupported`.
- **`candidateCount`** is the number of images, 1 to 4, each in its own candidate. Gemini image models make one per request.
- **The answer** holds images only, each as an `inlineData` part; `TEXT` in `responseModalities` is allowed but returns no text. A stream sends the whole answer in one event once the images are made.
- The alias needs an `image_generation` route, priced and held as image generation; the key needs the `inference` scope.

## Browser apps

Apps built in AI Studio's Build tab call Gemini from the page. A page must never hold a gateway key, so its server mints a short-lived **browser client secret** for one alias and the page's origin, and the page sends that as its key:

```ts
// On your server, with the gateway key (never sent to the page):
const response = await fetch(`${process.env.GATEWAY_BASE_URL}/api/inference/v1/client_secrets`, {
  method: "POST",
  headers: { Authorization: `Bearer ${process.env.GATEWAY_API_KEY}`, "Content-Type": "application/json" },
  body: JSON.stringify({ model: "chat", origin: "https://app.example.com", user: signedInUserId }),
});
const { value, expires_at } = await response.json(); // hand these to the page

// In the page:
const ai = new GoogleGenAI({
  apiKey: value,
  httpOptions: { baseUrl: "https://gateway.example.com/api/inference/gemini" },
});
```

- **One alias, one origin.** The secret works only for the alias it names, and only from the origin it names, exactly as the browser sends it in `Origin` (`https://app.example.com`, or `http://localhost:5173` while developing). Anything else answers `403 browser_credential_refused`.
- **Until it expires.** It is taken on every call for `expires_in` seconds (60 to 3,600, 600 by default); have the page fetch a fresh one from your server before `expires_at`. Revoking the key that minted it ends it at once.
- **The key's limits.** Calls count against the minting key's budgets and rate limits, for the end user named when it was minted (`user` or `Gateway-End-User`); the page cannot name another.
- **CORS.** The endpoints under `/api/inference/gemini` answer browsers' preflights, and let the page read the answers to its own calls. A request from a page (one carrying `Origin`) with a gateway key is refused, so a key pasted into a page fails at once rather than leaking quietly. Model listing is not open to secrets.
- **Client libraries** mint secrets too: `browser_client_secret` in Python and Rust, `browserClientSecret` in Java, `BrowserClientSecret` in Go, and `gw_browser_client_secret` in C.
- **Servers are unchanged.** A server sends no `Origin` and uses its key as before; minting is refused from a page.
- **A server's secret.** Leave `origin` out to mint a secret for a server whose SDK puts its key in the URL, as Gemini Live does from Node (see [Live](#live)). Such a secret is taken only from a request that carries no `Origin`, so a page cannot use it; one minted with an origin is taken only from that origin.

## Live

`ai.live.connect` opens Gemini Live (`BidiGenerateContent`) on the gateway: a WebSocket at `/api/inference/gemini/ws/google.ai.generativelanguage.{v1beta|v1alpha|v1}.GenerativeService.BidiGenerateContent`, which the SDK builds from its base URL (give the base URL with no trailing slash: the SDK keeps one, and `…/gemini//ws/…` is not found). The model is a gateway alias with a [realtime](/quickstarts/realtime.md) route, whatever provider that reaches (OpenAI, Azure OpenAI, Gemini Live itself, Nova Sonic): the session behind it is the gateway's realtime session, held and charged per response and traced the same way.

The SDK sends its key in the URL (`?key=`), and URLs are logged, so the key there must be a [browser client secret](#browser-apps) for the alias, never the gateway key, which is refused (`403 browser_credential_refused`). From a server, mint one without an origin:

```ts
import { GoogleGenAI, Modality } from "@google/genai";

// On your server: a secret with no origin, for a caller with no Origin header.
const minted = await fetch(`${process.env.GATEWAY_BASE_URL}/api/inference/v1/client_secrets`, {
  method: "POST",
  headers: { Authorization: `Bearer ${process.env.GATEWAY_API_KEY}`, "Content-Type": "application/json" },
  body: JSON.stringify({ model: "voice", expires_in: 3600 }),
}).then((response) => response.json());

const ai = new GoogleGenAI({
  apiKey: minted.value,
  httpOptions: { baseUrl: `${process.env.GATEWAY_BASE_URL}/api/inference/gemini` },
});
const session = await ai.live.connect({
  model: "voice", // the alias the secret is for
  config: {
    responseModalities: [Modality.AUDIO],
    systemInstruction: "Be brief.",
    outputAudioTranscription: {},
  },
  callbacks: {
    onmessage: (message) => { /* serverContent, toolCall, usageMetadata */ },
    onclose: (event) => console.log(event.code, event.reason),
  },
});
session.sendRealtimeInput({ audio: { data: pcm16kBase64, mimeType: "audio/pcm;rate=16000" } });
```

In a page, mint the secret for the page's origin (as in [Browser apps](#browser-apps)) and pass it the same way; the browser sends `Origin`, and the secret is taken only from that origin. A secret lives up to an hour and is checked when the socket opens; a session opened with it runs to its own end. A server with a gateway key can also send it in `x-goog-api-key` or `Authorization` (not the SDK's way, but a raw WebSocket client's), from no page.

What a session takes:

- **`setup`:** `model` (the alias, which must be the secret's), `systemInstruction`, `tools` with `functionDeclarations`, `generationConfig` with `responseModalities` (`AUDIO` or `TEXT`), `maxOutputTokens` (at most the route's cap) and `speechConfig.voiceConfig.prebuiltVoiceConfig.voiceName` (a voice of the provider the alias reaches), `realtimeInputConfig` (`automaticActivityDetection` with `disabled`, `silenceDurationMs` and `prefixPaddingMs`; `activityHandling`), and `inputAudioTranscription` / `outputAudioTranscription`. `setupComplete` comes once the session has taken them.
- **`realtimeInput`:** `audio` (or `mediaChunks`) as PCM16 (`audio/pcm;rate=16000`; any rate from 8 to 192 kHz is resampled to the 24 kHz the session hears), `text`, `activityStart` / `activityEnd` with automatic activity detection disabled, and `audioStreamEnd`.
- **`clientContent`:** `turns` of text (`user` and `model`), answered when `turnComplete` is true.
- **`toolResponse`:** `functionResponses`, each by the `id` of the call it answers.

What comes back: `serverContent` with `modelTurn` parts (audio as `audio/pcm;rate=24000` `inlineData`, or text), `inputTranscription` and `outputTranscription` where asked for, `interrupted` when the user talks over the model or sends something new, `generationComplete` and `turnComplete`; `toolCall` with each call's `id`; `usageMetadata` (prompt, response and cached tokens, by modality) with each turn's end or tool call; and `goAway` ten seconds before the session reaches the route's longest duration.

Refused, by closing the socket with code 1007 and a reason that names the field (never ignored): sampling options (`temperature`, `topP`, `topK`, `seed`, penalties), `thinkingConfig`, `speechConfig.languageCode` and several speakers, speech sensitivities and `turnCoverage`, `sessionResumption`, `contextWindowCompression`, `proactivity`, images and video in `realtimeInput`, non-text parts in `clientContent`, Google Search, code execution and other non-function tools, and non-blocking function responses. Google's ephemeral tokens (`auth_tokens/…`, `BidiGenerateContentConstrained`) are refused: mint a gateway secret instead.

Every other refusal after the socket opens also closes it, with Google's codes and the gateway's [problem code](/quickstarts/errors.md) first in the reason (`code: why`): 1008 for a secret for another alias, a budget or rate limit that refuses the next response; 1007 for an option the provider cannot honour; 1011 when the provider fails; 1000 when the session ends. The SDK passes them to `onclose` as `code` and `reason`.

## Responses, usage and errors

Responses are `GenerateContentResponse`s: `candidates`, `usageMetadata` (`promptTokenCount`, `candidatesTokenCount`, `thoughtsTokenCount`, `cachedContentTokenCount`, `totalTokenCount`), `modelVersion` (the alias) and `responseId` (the gateway's request id, also in `X-Request-Id`). Finish reasons are Gemini's (`STOP`, `MAX_TOKENS`, `SAFETY`, …).

Errors are Google's: `{"error": {"code", "message", "status", "details"}}`, with the HTTP status the gateway would send on its own API (`429 RESOURCE_EXHAUSTED` for a budget or rate limit, with `Retry-After` where it applies). The gateway's [problem code](/quickstarts/errors.md) and request id are in the `google.rpc.ErrorInfo` detail (`reason`, `metadata.problem_code`, `metadata.request_id`), so the SDK raises its usual `ApiError` with them.

Two reasons are the Gemini API's own: `gemini_request_unsupported` (400, a field or part the gateway cannot pass on; the message names it) and `gemini_method_unsupported` (404 for a method the gateway does not serve).

The SDKs send no `Idempotency-Key`, so each call, retries included, is a new request; send the header yourself to make a retry replay the first answer.
