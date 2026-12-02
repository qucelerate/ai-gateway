# Realtime voice

The gateway relays OpenAI's Realtime API at `/api/inference/v1/realtime`: a WebSocket that carries a spoken conversation both ways, with each of the model's responses held against your budgets before it starts and charged at the usage it reports. OpenAI and Azure OpenAI realtime models (`gpt-realtime`, `gpt-realtime-mini`) serve it. Events are OpenAI's, as JSON text frames, so OpenAI's Realtime clients and examples work once pointed at the gateway.

## From a server

Open the socket with an inference key, naming the model alias in `model`:

```js
import WebSocket from 'ws';

const socket = new WebSocket(
  `${process.env.GATEWAY_BASE_URL.replace(/^http/, 'ws')}/api/inference/v1/realtime?model=voice`,
  { headers: { Authorization: `Bearer ${process.env.GATEWAY_API_KEY}` } },
);
socket.on('open', () => {
  socket.send(JSON.stringify({
    type: 'session.update',
    session: { type: 'realtime', instructions: 'Answer in one sentence.' },
  }));
  socket.send(JSON.stringify({
    type: 'conversation.item.create',
    item: { type: 'message', role: 'user', content: [{ type: 'input_text', text: 'What is a gateway?' }] },
  }));
  socket.send(JSON.stringify({ type: 'response.create' }));
});
socket.on('message', data => {
  const event = JSON.parse(data);
  if (event.type === 'response.done') console.log(event.response.usage);
  if (event.type === 'error') console.error(event.error.code, event.error.message);
});
```

Send audio as OpenAI's `input_audio_buffer.append` events (base64 PCM16 at 24 kHz by default, or G.711 if the session says so) and play back `response.output_audio.delta`.

## From a browser

A browser cannot set headers on a WebSocket, and must never hold an API key. Your server mints a client secret for one session instead:

```sh
curl "$GATEWAY_BASE_URL/api/inference/v1/realtime/client_secrets" \
  -H "Authorization: Bearer $GATEWAY_API_KEY" \
  -H "Content-Type: application/json" \
  -d '{"model":"voice","expires_in":60}'
```

```json
{
  "value": "gwrt_conformance_secret_example",
  "expires_at": 1796155260,
  "model": "voice"
}
```

and hands `value` to the page, which offers it as a subprotocol beside `realtime`:

```js
const socket = new WebSocket(
  'wss://gateway.example.com/api/inference/v1/realtime?model=voice',
  ['realtime', `gateway-client-secret.${secret.value}`],
);
```

A secret opens one session, on the alias it was minted for, within `expires_in` seconds (10 to 600, 60 by default). It carries the key's budgets and limits and the end user it was minted for (`Gateway-End-User`, or `user` in the body); revoking the key invalidates it. The gateway keeps only its SHA-256.

## What the gateway enforces

- **The output cap.** The gateway sets the session's `max_output_tokens` to the route's cap as it opens, fills it in where a `session.update` or `response.create` leaves it out or asks for `"inf"`, and refuses one that asks for more.
- **Tools** only where the route takes them.
- **Events** must be JSON and at most 1 MiB.

A refused event is not sent on: you get an `error` event naming it (`error.code` `realtime_output_cap_exceeded`, `tools_unsupported`, `realtime_event_invalid` or `realtime_event_too_large`, and `error.event_id` your event's id), and the session goes on.

## What it costs

The session is one request against rate limits, however many responses it has. Each response is held before it starts, for the route's output cap and the input the conversation holds so far (counted from the text and audio you sent, 64 tokens a second of audio, no more than the route's `max_input_tokens`), at the route's dearest input and output prices. It is charged at the usage its `response.done` reports, audio tokens at their own prices, and the next response is held as soon as one settles.

When a budget or a limit cannot hold the next response, the gateway sends an `error` event with that problem code (`quota_exceeded`, say), cancels the provider's response and closes with code 1008. A response cut off by a disconnect is charged as unknown and reconciled. Traces keep transcripts and usage, never audio.

## How a session ends

| Close code | Why |
| --- | --- |
| 1000 | You or the provider closed it, or it reached the route's longest session (`max_session_seconds`, 30 minutes by default; an `error` event `realtime_session_expired` comes first). |
| 1008 | A budget or limit refused the next response; the reason is the problem code. |
| 1011 | The provider's socket failed (`error` event `provider_failure`). |

Before the socket opens, refusals are ordinary [problems](/quickstarts/errors.md): `realtime_request_invalid` (not a WebSocket upgrade, or no `model`), `realtime_secret_invalid`, `realtime_unsupported` (the alias has no realtime route) and the usual authentication, budget and rate-limit codes.

WebSockets run over HTTP/1.1 or HTTP/2, not HTTP/3: clients reach realtime through your proxy or ingress, or the gateway's TCP listener.
