# Realtime voice

The gateway relays OpenAI's Realtime API at `/api/inference/v1/realtime`: a WebSocket that carries a spoken conversation both ways, with each of the model's responses held against your budgets before it starts and charged at the usage it reports. OpenAI and Azure OpenAI realtime models (`gpt-realtime`, `gpt-realtime-mini`) serve it, and so do Gemini Live models (on Google Cloud's Agent Platform or the Gemini API) and Amazon Nova Sonic on Bedrock. Events are OpenAI's, as JSON text frames, whichever provider answers, so OpenAI's Realtime clients and examples work once pointed at the gateway.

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

## Gemini Live and Nova Sonic

Gemini Live and Nova Sonic speak their own protocols; the gateway translates OpenAI's events to them and back, so the same client code works. What they cannot do is refused with an `error` event `realtime_option_unsupported`, and nothing is sent to the provider or charged for it:

- **Audio** is PCM16 at 24 kHz both ways (the default). The gateway resamples it for the provider; G.711 or another rate is refused.
- **Voices** are the provider's (Gemini's `Kore`, `Puck`, …; Nova's `matthew`, `tiffany`, …). An OpenAI voice name such as `alloy` means the provider's default voice.
- **Settings** are fixed once the conversation starts: send one `session.update` with instructions, voice, tools and turn detection before the first audio or `response.create`. Responses are audio, with a transcript; text-only output, `speed` and prompts are refused. A `response.create` may repeat the session's settings but not change them: different instructions, voice, tools or `tool_choice`, a lower `max_output_tokens`, out-of-band responses (`conversation: "none"`), `input` and `metadata` are refused.
- **Clearing audio:** audio goes to the provider as you send it, so `input_audio_buffer.clear` is refused once you have appended audio since your last commit: the provider has heard it already.
- **Turns:** both take turns with their own voice activity detection. Gemini also takes manual turns (`turn_detection: null`, then `input_audio_buffer.commit`); Nova Sonic does not, and always lets you interrupt.
- **Sessions** are shorter: about 10 minutes on Gemini Live and 8 on Nova Sonic, after which the provider ends them and the socket closes.

Usage maps to OpenAI's `response.done` usage (audio and text tokens, cached tokens where Gemini reports them). Providers report it around the response rather than in it, so `response.done` comes when the usage does, at most about 2 seconds after the response's last audio. A response the provider reports no usage for is charged at its hold and reconciled, never free; usage reported for it later is left to that reconciliation, never charged to another response. On Gemini, a turn that calls a function is charged once: the response that called it is charged what Gemini reported before the call (often nothing), and the answer the rest of the turn. Output Gemini reports with no response to put it in is charged as a response of its own; Nova Sonic counts an answer's first tokens before the answer starts, so its output reported with no response is charged to the next response (or, if the session ends first, as a response of its own). One gap: if you disconnect after speaking but before any response starts, the input (and any of Nova's output) the provider counted for those words is not charged.

Gemini Live models are regional: on Agent Platform they answer only in a region that serves them (`gemini-live-2.5-flash-native-audio` in `us-central1`, for example), not at the `global` location many Gemini chat models need. A Gemini connection serves one location, so if yours is `global`, add a second Gemini connection whose credential names a region (`"location": "us-central1"`) and route the realtime alias to a deployment on it. A session at a location without the model closes with `provider_failure` before any response.

Nova Sonic is offered in only some AWS regions (us-east-1, us-west-2, eu-north-1 and ap-northeast-1 when this was written). If your Bedrock adapter runs elsewhere, give the deployment the model's foundation-model ARN in a region that has it (`arn:aws:bedrock:us-east-1::foundation-model/amazon.nova-2-sonic-v1:0`) and the gateway opens the session there. The role needs `bedrock:InvokeModel` on that model: AWS authorizes `InvokeModelWithBidirectionalStream` with `bedrock:InvokeModel` (there is no separate IAM action for it).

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
