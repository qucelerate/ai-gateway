# Structured output

A chat request can hold the model's answer to a JSON Schema. Send OpenAI's `response_format` with `type` `json_schema`, and the answer comes back as the assistant message's text: JSON that follows the schema.

```sh
curl "$GATEWAY_BASE_URL/api/inference/v1/chat/completions" \
  -H "Authorization: Bearer $GATEWAY_API_KEY" \
  -H "Content-Type: application/json" \
  -H "Idempotency-Key: 4c8e1f2a-9b3d-4a6e-8f1c-2d7b5e9a3c40" \
  -d '{"model":"chat-default","messages":[{"role":"user","content":"Name a primary colour and its hex code."}],
       "response_format":{"type":"json_schema","json_schema":{"name":"colour","schema":{
         "type":"object","properties":{"name":{"type":"string"},"hex":{"type":"string"}},
         "required":["name","hex"],"additionalProperties":false}}}}'
```

The response:

```json
{
  "id": "chatcmpl-01J8EXAMPLE",
  "model": "chat-default",
  "choices": [
    {
      "index": 0,
      "message": {"role": "assistant", "content": "{\"name\":\"Red\",\"hex\":\"#FF0000\"}"},
      "finish_reason": "stop",
      "tool_calls": [],
      "refusal": null,
      "safety": [],
      "annotations": []
    }
  ],
  "usage": {"input_tokens": 48, "output_tokens": 14}
}
```

Parse `choices[0].message.content` as JSON. Streaming works the same way: the text arrives in pieces, and is the whole JSON document once the stream ends.

## The format

- `json_schema.name`: 1 to 64 letters, digits, underscores or hyphens.
- `json_schema.schema`: a JSON Schema whose `type` is `object`, at most 64 KiB. For a list or a single value, wrap it in an object (`{"type":"object","properties":{"items":{"type":"array",...}}}`).
- `json_schema.description` (optional): what the answer is.
- `json_schema.strict` (optional): OpenAI's strict mode, sent to OpenAI-family providers. Anthropic, Bedrock and Gemini always hold the answer to the schema.
- `{"type":"text"}` asks for nothing, as if `response_format` were absent.

`json_object` (JSON of any shape) is refused with `422 response_format_invalid`: not every provider can hold an answer to it, and a schema says what you want. Any other malformed format is refused the same way, and `detail` says what to fix.

## Which models take it

Each chat deployment in the catalog says whether it takes structured output, and a model name takes it only if every deployment it routes to does. A request with a schema to one that does not is refused with `422 structured_output_unsupported`. The gateway never drops the schema and answers without it. Administrators set **Structured output** on a deployment's chat operation in the console's catalog; the gateway does not set it on its own, since which models take it differs by provider and model.

The gateway passes the schema in each provider's own form: OpenAI's and Azure's `response_format`, Anthropic's `output_config.format`, Bedrock Converse's `outputConfig.textFormat`, and Gemini's `responseJsonSchema`.

Providers differ in the JSON Schema they take. Anthropic and Bedrock take only objects closed to other properties, so the gateway adds `"additionalProperties": false` to any object that does not say. A schema a provider refuses anyway (OpenAI's strict mode wants every property in `required`; some providers refuse `minimum`, `maxLength` and similar constraints) fails with `422 provider_invalid_request`.

## What to check in the answer

The provider holds the answer to the schema, but an answer can still stop early. With `finish_reason` `length` (the answer reached `max_tokens`) or `content_filter`, the text may be cut off or not follow the schema: check `finish_reason` before parsing.

## What it costs

The provider bills the schema as input tokens, along with the instructions it adds to use it. The gateway reserves budget for the schema's bytes and an allowance for those instructions. It reserves this way even on a route that otherwise counts input with the provider, since the provider's count may leave the schema out. The request then settles at the tokens the provider reports.

Traces record the schema with the rest of the request where content capture is on.
