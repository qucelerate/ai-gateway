import { randomUUID } from 'node:crypto';
import { expect, test } from '@playwright/test';
import OpenAI from 'openai';
import { ALIAS, MODEL, provisionAwsTenant } from '../support/aws-tenant.js';
import { fakeRequests, resetFakes } from '../support/fakes.js';
import { seedOwner, signIn } from '../support/seed.js';

// A coding agent's path (Phase 20, D-049): the official OpenAI SDK, pointed
// at the gateway with only its base URL and an API key changed, streams a
// chat with a tool, gets the tool call back in OpenAI's chunks, sends the
// tool's result and streams the answer. The model is the faked Bedrock
// Claude, with Tool calling turned on when it is added. The SDK sends no
// Idempotency-Key, so its fetch adds a fresh one per request, as an agent's
// plugin does.

const weather = {
  type: 'function' as const,
  function: {
    name: 'get_weather',
    description: 'Current weather in a city',
    parameters: { type: 'object', properties: { city: { type: 'string' } }, required: ['city'] },
  },
};

test('the OpenAI SDK streams a tool call round trip through the gateway', async ({ page, context, baseURL }) => {
  test.setTimeout(120_000);
  await resetFakes();
  const owner = await seedOwner('openai-sdk');
  await signIn(context, owner, baseURL!);
  const secret = await provisionAwsTenant(page, owner, 'functional-openai-sdk', { tools: true });

  const client = new OpenAI({
    baseURL: `${baseURL}/api/inference/v1`,
    apiKey: secret,
    maxRetries: 0,
    fetch: (url, init) => {
      const headers = new Headers(init?.headers);
      headers.set('Idempotency-Key', randomUUID());
      return fetch(url, { ...init, headers });
    },
  });
  const messages: OpenAI.Chat.ChatCompletionMessageParam[] = [
    { role: 'user', content: 'What is the weather in Paris?' },
  ];

  const call = await test.step('stream a request with a tool and read the call', async () => {
    const stream = await client.chat.completions.create({
      model: ALIAS,
      messages,
      tools: [weather],
      stream: true,
      stream_options: { include_usage: true },
      max_completion_tokens: 64,
    });
    let id = '';
    let name = '';
    let args = '';
    let finish: string | null = null;
    let usage: OpenAI.CompletionUsage | null | undefined;
    for await (const chunk of stream) {
      expect(chunk.object).toBe('chat.completion.chunk');
      for (const choice of chunk.choices) {
        for (const delta of choice.delta.tool_calls ?? []) {
          id ||= delta.id ?? '';
          name ||= delta.function?.name ?? '';
          args += delta.function?.arguments ?? '';
        }
        finish = choice.finish_reason ?? finish;
      }
      usage = chunk.usage ?? usage;
    }
    expect(finish).toBe('tool_calls');
    expect(name).toBe('get_weather');
    expect(id).not.toBe('');
    expect(JSON.parse(args)).toEqual({ city: 'Paris' });
    expect(usage).toMatchObject({ prompt_tokens: 12, completion_tokens: 7, total_tokens: 19 });
    return { id, name, args };
  });

  await test.step('send the result back and stream the answer', async () => {
    messages.push(
      { role: 'assistant', content: null, tool_calls: [{ id: call.id, type: 'function', function: { name: call.name, arguments: call.args } }] },
      { role: 'tool', tool_call_id: call.id, content: '18C and sunny' },
    );
    const stream = await client.chat.completions.create({ model: ALIAS, messages, tools: [weather], stream: true });
    let text = '';
    let finish: string | null = null;
    for await (const chunk of stream) {
      text += chunk.choices[0]?.delta.content ?? '';
      finish = chunk.choices[0]?.finish_reason ?? finish;
    }
    expect(text).toBe(`fake ${MODEL} heard: tool result 18C and sunny`);
    expect(finish).toBe('stop');
    const streamed = (await fakeRequests()).filter(item => item.model && item.stream);
    expect(streamed).toHaveLength(2);
  });

  await test.step('the unary answer reads as OpenAI\'s', async () => {
    const completion = await client.chat.completions.create({
      model: ALIAS,
      messages: [{ role: 'user', content: 'ping' }],
      max_tokens: 64,
    });
    expect(completion.object).toBe('chat.completion');
    expect(completion.choices[0].message.content).toBe(`fake ${MODEL} heard: ping`);
  });
});
