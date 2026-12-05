# Reasoning effort

A chat request can say how hard a reasoning model thinks before it answers. Send `reasoning_effort` with one of `none`, `minimal`, `low`, `medium`, `high`, `xhigh` or `max`:

```sh
curl "$GATEWAY_BASE_URL/api/inference/v1/chat/completions" \
  -H "Authorization: Bearer $GATEWAY_API_KEY" \
  -H "Content-Type: application/json" \
  -H "Idempotency-Key: 7d2a9c4e-1f3b-4e8a-9c6d-5b0e2f7a1d38" \
  -d '{"model":"chat-default","messages":[{"role":"user","content":"Plan a three-stop train trip from Lisbon to Vienna."}],
       "reasoning_effort":"low"}'
```

The response is an ordinary chat response. Leave `reasoning_effort` out and the provider's default applies: the gateway sends nothing. Streaming and batch lines take it the same way.

A value that is not one of the levels, in lower case, is refused with `422 reasoning_effort_invalid`.

## Which models take which levels

Providers name different levels, and models of one provider differ too: OpenAI's reasoning models take `none` or `minimal` to `high` (`xhigh` on some), Claude takes `low` to `max` (`xhigh` on newer models), Gemini 3 and later take `minimal` to `high` (`xhigh` on some), and Amazon Nova 2 takes `low` and `medium` through the gateway (Nova's `high` requires an uncapped output, which the gateway never sends, since every request is held to its output cap).

Each chat deployment in the catalog lists the levels it takes, and a model name takes a level only if every deployment it routes to lists it. A request for a level that one of them does not list is refused with `422 reasoning_effort_unsupported`, before anything is reserved. The gateway never drops the setting and answers without it. Administrators check the levels under **Reasoning effort** on a deployment's chat operation in the console's catalog; the gateway does not set them on its own, since which levels a model takes is no simple rule.

The gateway passes the level in each provider's own form: OpenAI's and Azure's `reasoning_effort`, Anthropic's `output_config.effort` (on Anthropic, Azure AI Foundry, Agent Platform and Bedrock), Gemini's `thinkingConfig.thinkingLevel`, and Amazon Nova's `reasoningConfig.maxReasoningEffort` on Bedrock.

## What it costs

The provider bills reasoning tokens, and the gateway settles them as it does without the setting, at the usage the provider reports. A higher level can use more of them, up to the request's output bound; the reservation already covers that bound, so asking for a level reserves nothing more.

The level is part of the request's idempotency fingerprint, and traces record it with the rest of the request where content capture is on.
