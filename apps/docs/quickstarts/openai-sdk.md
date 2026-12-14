# OpenAI SDK and coding agents

The chat endpoint speaks OpenAI's Chat Completions format, streaming included, so the OpenAI SDKs and the tools built on them work with the gateway when you change only the base URL and the API key. That covers the `openai` packages for Python and JavaScript, the AI SDK's `@ai-sdk/openai-compatible` provider, and coding agents such as opencode.

- **Base URL:** `$GATEWAY_BASE_URL/api/inference/v1`
- **API key:** a gateway API key with the `inference` scope, sent as `Authorization: Bearer`, which is what the SDKs send.
- **Model:** a model name from your organization's catalog (`GET /api/inference/v1/models` lists them).

## Streaming

With `"stream": true`, `POST /api/inference/v1/chat/completions` answers with OpenAI's server-sent events: `data:` lines, each a `chat.completion.chunk`, ending with `data: [DONE]`.

- A choice's first chunk carries `delta.role` (`assistant`). Text arrives in `delta.content`.
- Where the provider streams the model's reasoning (llama.cpp and vLLM do, as `reasoning_content`), it arrives in `delta.reasoning_content`. A client may send it back on the assistant messages of its history, as opencode does; the gateway accepts it there and drops it.
- A tool call arrives in `delta.tool_calls`. Its first delta carries `index`, `id`, `type` and `function.name`. Later deltas carry the same `index` and fragments of `function.arguments`, to concatenate in order.
- `finish_reason` is `stop`, `length`, `tool_calls` or `content_filter`.
- With `"stream_options": {"include_usage": true}`, a last chunk with empty `choices` carries `usage`: `prompt_tokens`, `completion_tokens` and `total_tokens`.
- A refusal before the stream starts, such as a budget, a rate limit or a model that cannot take the request, is an ordinary error response with a `problem+json` body, never a stream.
- A failure after the stream has started is sent as `data: {"error": {"message", "type", "code"}}`, and the stream closes without `[DONE]`.

Budgets, rate limits, traces, failover and the response cache work exactly as on the gateway's own stream, [`/chat/completions/stream`](/quickstarts/streaming.md). That stream uses the gateway's named events and says more, such as safety annotations and the usage's quality. OpenAI's format has no place for them.

```sh
curl -N "$GATEWAY_BASE_URL/api/inference/v1/chat/completions" \
  -H "Authorization: Bearer $GATEWAY_API_KEY" \
  -H "Idempotency-Key: $(uuidgen)" \
  -H "Content-Type: application/json" \
  -d '{"model":"chat-default","stream":true,"stream_options":{"include_usage":true},
       "messages":[{"role":"user","content":"Weather in Paris? Use the tool."}],
       "tools":[{"type":"function","function":{"name":"get_weather",
         "parameters":{"type":"object","properties":{"city":{"type":"string"}},"required":["city"]}}}]}'
```

```text
data: {"id":"chatcmpl-…","object":"chat.completion.chunk","created":1765324800,"model":"chat-default","choices":[{"index":0,"delta":{"role":"assistant","content":""},"finish_reason":null}]}

data: {"id":"chatcmpl-…","object":"chat.completion.chunk","created":1765324800,"model":"chat-default","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_1","type":"function","function":{"name":"get_weather","arguments":""}}]},"finish_reason":null}]}

data: {"id":"chatcmpl-…","object":"chat.completion.chunk","created":1765324800,"model":"chat-default","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"function":{"arguments":"{\"city\":\"Paris\"}"}}]},"finish_reason":null}]}

data: {"id":"chatcmpl-…","object":"chat.completion.chunk","created":1765324800,"model":"chat-default","choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]}

data: {"id":"chatcmpl-…","object":"chat.completion.chunk","created":1765324800,"model":"chat-default","choices":[],"usage":{"prompt_tokens":61,"completion_tokens":17,"total_tokens":78}}

data: [DONE]
```

## The `Idempotency-Key` header

Every inference request needs an `Idempotency-Key` header, so that a retry is never billed twice ([Authentication](/quickstarts/authentication.md)). The OpenAI SDKs never send one. Add a fresh key to every request in the client's HTTP layer:

```python
import uuid, httpx
from openai import OpenAI

client = OpenAI(
    base_url=f"{GATEWAY_BASE_URL}/api/inference/v1",
    api_key=GATEWAY_API_KEY,
    http_client=httpx.Client(event_hooks={"request": [
        lambda request: request.headers.__setitem__("Idempotency-Key", str(uuid.uuid4()))
    ]}),
)

stream = client.chat.completions.create(
    model="chat-default",
    messages=[{"role": "user", "content": "Say hello."}],
    stream=True,
    stream_options={"include_usage": True},
)
for chunk in stream:
    if chunk.choices:
        print(chunk.choices[0].delta.content or "", end="")
```

```js
import OpenAI from 'openai';

const client = new OpenAI({
  baseURL: `${process.env.GATEWAY_BASE_URL}/api/inference/v1`,
  apiKey: process.env.GATEWAY_API_KEY,
  fetch: (url, init) => {
    const headers = new Headers(init?.headers);
    headers.set('Idempotency-Key', crypto.randomUUID());
    return fetch(url, { ...init, headers });
  },
});
```

A fresh key per request means a retry is a new request. If your client retries on its own, it can be billed for both attempts. To keep the guarantee, reuse the key when you retry a request yourself.

To skip the header altogether, use a key that generates a missing one: in the console, choose *Generate one when missing* under *Idempotency-Key* when you create the key (or `gwctl keys create … --idempotency generated`). Each request without the header is then a new request, retries included, as with a fresh key per request; this suits opencode and other clients you cannot change.

## opencode

Add the gateway as a provider in `opencode.json`, with each model you call:

```jsonc
{
  "$schema": "https://opencode.ai/config.json",
  "provider": {
    "gateway": {
      "name": "AI gateway",
      "npm": "@ai-sdk/openai-compatible",
      "options": {
        "baseURL": "https://gateway.example.com/api/inference/v1",
        "apiKey": "{env:GATEWAY_API_KEY}"
      },
      "models": {
        "qwen3-coder-30b": {
          "name": "Qwen3-Coder 30B",
          "tool_call": true,
          "reasoning": false,
          "limit": { "context": 131072, "output": 16384 }
        }
      }
    }
  },
  "model": "gateway/qwen3-coder-30b"
}
```

opencode sends no `Idempotency-Key`. A small plugin adds one to every request to the provider. This one is in opencode 2's plugin shape, saved in `~/.config/opencode/plugins/`:

```ts
export default {
  id: "gateway-idempotency-key",
  setup: async (ctx: any) => {
    const hook = await ctx.session.hook("model.request", async (event: any) => {
      if (event?.model?.providerID === "gateway" && event.headers) {
        event.headers["Idempotency-Key"] = crypto.randomUUID();
      }
    });
    return async () => hook.dispose();
  },
};
```

A coding agent needs the model to take tools. If a request with tools is refused with `tools_unsupported`, an administrator turns tools on for the model's deployments (see [Tools on self-hosted and other OpenAI-compatible models](/quickstarts/tools.md#tools-on-self-hosted-and-other-openai-compatible-models)).

## What the chat request takes

The chat request takes the fields OpenAI clients send:

- `model` and `messages`, with `system`, `developer`, `user`, `assistant` and `tool` messages. A `tool` message carries `tool_call_id`.
- `tools`, `tool_choice` and `parallel_tool_calls`. A tool's `function.strict` may be `false`, OpenAI's default, which the SDKs and opencode send; `strict: true` is refused with `chat_tools_invalid`.
- `temperature`, and the sampling options `top_p`, `top_k`, `stop` and `seed` (below).
- `max_tokens`, or `max_completion_tokens` in its place. Send one or the other, not both. Either one is a ceiling: the gateway lowers it to the deployment's output limit and to what the budget can cover.
- `response_format` and `reasoning_effort` ([Reasoning effort](/quickstarts/reasoning.md)).
- `stream`, `stream_options` and `user`.

A field the gateway does not take is refused with `422 request_body_unprocessable`, and `detail` names it (``unknown field `logit_bias` ``, for example). The gateway never drops a field and answers without it, with two exceptions: `reasoning_content` on an assistant message, the model's own reasoning from an earlier turn, is accepted and dropped, and `seed` is left out where the provider has none (below). `reasoning_effort` is refused with `reasoning_effort_unsupported` when the model does not list the level. If your client sends it to a model that does not reason, turn the setting off in the client.

### Sampling options

| Field | Takes | OpenAI, Azure OpenAI, Azure AI Foundry | OpenAI-compatible servers, Bedrock's OpenAI-compatible endpoint | Claude | Gemini | Bedrock (Converse) |
| --- | --- | --- | --- | --- | --- | --- |
| `top_p` | 0 to 1 | sent | sent | sent | sent (`topP`) | sent (`topP`) |
| `stop` | a string, or up to 4; each 1 to 256 bytes | sent | sent | sent (`stop_sequences`) | sent (`stopSequences`) | sent (`stopSequences`) |
| `top_k` | 1 to 2147483647 | refused | sent | sent | sent (`topK`) | sent to Claude (`top_k`) and Nova (`inferenceConfig.topK`); refused for other models |
| `seed` | a 64-bit whole number | sent | sent | left out | sent, its low 32 bits | left out |

A value out of bounds or of the wrong type is refused with `422 sampling_invalid`, and `detail` names the field. `top_p` and `stop` reach every provider. `top_k` changes what the model may write, so a model alias with a deployment that has no such option refuses the request with `422 sampling_unsupported` before anything is held, rather than answer as if it was not set; on Agent Platform, partner models called over OpenAI's or Mistral's chat API refuse it too. `seed` is best effort wherever it is taken (OpenAI documents it so), so it is left out for Claude and Bedrock's Converse, which have none, rather than refuse a request they can serve. An OpenAI-compatible server that does not take a field answers with its own error. Some models refuse `top_p` beside `temperature`, or either one while they reason; that refusal is the provider's, and comes back as it would without the gateway.

A request's idempotency key covers its sampling options: the same key with another `stop` or `seed` is a different request (`idempotency_conflict`). The response cache does too, so an answer cached for one `stop` is never served for another.

The non-streamed answer has OpenAI's `id`, `object` (`chat.completion`), `created`, `model` and `choices`. Its `usage` uses the gateway's names (`input_tokens`, `output_tokens` and the rest), as on every inference response.
