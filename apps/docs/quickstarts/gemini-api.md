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
| `models/{alias}:generateContent` | Text, images and audio in, text and function calls out. |
| `models/{alias}:streamGenerateContent` | Server-sent events (`alt=sse`, which the SDKs ask for): text as it comes, each function call whole, usage in the last event. |
| `models/{alias}:embedContent`, `:batchEmbedContents` | Text only. |

Anything else (`countTokens`, model listing, files, caches, tuned models, Live) answers with an error.

## What a request may hold

- **Contents** of `user` and `model` turns, with `systemInstruction`. Parts are `text`, `inlineData` (images as PNG, JPEG, GIF or WebP; audio as WAV or MP3, at most 20 images and 4 clips a request), and `functionCall` / `functionResponse`. `fileData` (a file URI) is refused: send the bytes inline.
- **Function calling:** `tools` with `functionDeclarations` (`parameters` in Gemini's schema, or `parametersJsonSchema`), and `toolConfig.functionCallingConfig` with mode `AUTO`, `ANY` (with at most one allowed function name) or `NONE`. A response's `functionCall` carries an `id`, and on Gemini 3 a `thoughtSignature`: send the model's turn back as it came, as the SDK's chats do, and answer each call with a `functionResponse` (by `id`, or by name in order).
- **`generationConfig`:** `temperature`, `maxOutputTokens`, `candidateCount` 1, `responseModalities` `["TEXT"]`, and `responseMimeType` `text/plain` or `application/json`.
- **Structured output:** `responseMimeType: application/json` with `responseSchema` (Gemini's schema) or `responseJsonSchema` (JSON Schema). The schema's type must be `OBJECT`: wrap a list or a single value in an object. The alias must take [structured output](/quickstarts/structured-output.md), whatever provider it routes to; one that does not answers `structured_output_unsupported`. JSON without a schema is refused: say what you want in a schema.

Everything else is refused with `400 INVALID_ARGUMENT` and the field named, before anything is held or sent, rather than ignored: `thinkingConfig`, other sampling options (`topP`, `topK`, `stopSequences`, `seed`, penalties), `safetySettings`, `cachedContent`, Google Search, code execution and URL context tools, image or speech output (use the gateway's [image generation](/quickstarts/image-generation.md) and [audio](/quickstarts/audio.md) APIs), and embedding options (`taskType`, `title`, `outputDimensionality`).

## Responses, usage and errors

Responses are `GenerateContentResponse`s: `candidates`, `usageMetadata` (`promptTokenCount`, `candidatesTokenCount`, `thoughtsTokenCount`, `cachedContentTokenCount`, `totalTokenCount`), `modelVersion` (the alias) and `responseId` (the gateway's request id, also in `X-Request-Id`). Finish reasons are Gemini's (`STOP`, `MAX_TOKENS`, `SAFETY`, …).

Errors are Google's: `{"error": {"code", "message", "status", "details"}}`, with the HTTP status the gateway would send on its own API (`429 RESOURCE_EXHAUSTED` for a budget or rate limit, with `Retry-After` where it applies). The gateway's [problem code](/quickstarts/errors.md) and request id are in the `google.rpc.ErrorInfo` detail (`reason`, `metadata.problem_code`, `metadata.request_id`), so the SDK raises its usual `ApiError` with them.

Two reasons are the Gemini API's own: `gemini_request_unsupported` (400, a field or part the gateway cannot pass on; the message names it) and `gemini_method_unsupported` (404 for a method the gateway does not serve, 501 for `countTokens`).

The SDKs send no `Idempotency-Key`, so each call, retries included, is a new request; send the header yourself to make a retry replay the first answer.
