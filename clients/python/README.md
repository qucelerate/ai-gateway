# qucelerate-ai-gateway (Python)

A client for the [QuCelerate AI Gateway](https://gateway.qucelerate.com)
inference API, contract 1.0.0: chat, streaming chat, embeddings, image
generation, transcription, speech, and realtime voice client secrets, with a
synchronous `Client` and an asyncio `AsyncClient`. Python 3.10 or later; its one
dependency is `httpx`. It is a transport wrapper: authorization, budgets,
routing, and settlement stay on the gateway.

```sh
pip install qucelerate-ai-gateway
```

```python
import os
from qucelerate_ai_gateway import Client, ChoiceDelta

with Client("https://gateway.example.com", os.environ["GATEWAY_API_KEY"]) as client:
    response = client.chat("chat-default", [{"role": "user", "content": "Say hello."}])
    print(response.content, response.usage)

    with client.chat_stream("chat-default", [{"role": "user", "content": "Say hello."}]) as stream:
        for event in stream:
            if isinstance(event, ChoiceDelta):
                print(event.content_delta or "", end="")
```

```python
from qucelerate_ai_gateway import AsyncClient

async with AsyncClient("https://gateway.example.com", api_key) as client:
    response = await client.embeddings("embedding-default", ["first", "second"])
    vectors = response.vectors
    async with await client.chat_stream("chat-default", messages) as stream:
        async for event in stream:
            ...
```

```python
with Client("https://gateway.example.com", api_key) as client:
    response = client.image_generations("image-default", "A lighthouse at dusk, watercolour",
                                        n=2, size="1024x1024", output_format="png")
    for index, image in enumerate(response.data):
        with open(f"lighthouse-{index}.png", "wb") as file:
            file.write(image.bytes())
```

```python
from qucelerate_ai_gateway import InputAudioContentPart, Message, TextContentPart

with Client("https://gateway.example.com", api_key) as client:
    # Transcription: bytes, a path, or a binary file object, sent as is.
    transcript = client.audio_transcriptions("transcribe-default", "memo.m4a", language="en")
    print(transcript.text, transcript.usage)

    # Speech: the audio bytes, their Content-Type, and usage from the headers.
    speech = client.audio_speech("speech-default", "Hello, world.", "alloy", response_format="wav")
    with open("hello.wav", "wb") as file:
        file.write(speech.audio)

    # Audio in chat: a WAV or MP3 clip in a user message.
    with open("question.wav", "rb") as file:
        clip = InputAudioContentPart.from_bytes(file.read(), "wav")
    answer = client.chat("chat-audio", [Message("user", [TextContentPart("Answer the question."), clip])])
```

`python examples/chat.py MODEL PROMPT` runs a chat and a stream against
`GATEWAY_URL` with `GATEWAY_API_KEY`.

## Realtime voice

`GET /api/inference/v1/realtime?model=<alias>` is a WebSocket that carries
OpenAI Realtime events as JSON text frames (D-039). The client does not open
the socket itself; it gives you what any WebSocket library needs:

- `client.realtime_url("voice")`: the base URL with `https` as `wss` (`http`
  as `ws`), then the realtime path and the escaped alias.
- `client.realtime_headers()`: `{"Authorization": "Bearer <key>"}`, for a
  server.
- `client.realtime_client_secret(model, *, expires_in=None, user=None,
  request_id=None)` (awaitable on `AsyncClient`): mints a single-use secret
  for a browser, which cannot set headers on a WebSocket. It returns a
  `RealtimeClientSecret` (`value`, `expires_at` in Unix seconds, `model`,
  `request_id`; its `repr` hides `value`). `expires_in` is 10 to 600 seconds
  (60 when `None`). The call sends no `Idempotency-Key`: a retried mint only
  makes another secret.
- `realtime_subprotocols(secret)` (also `Client.realtime_subprotocols`):
  `["realtime", "gateway-client-secret.<secret>"]`, the subprotocols a secret
  is offered with.

A whole session from a server with
[`websockets`](https://websockets.readthedocs.io/) 13 or later (install it
yourself; this package does not depend on it):

```python
import asyncio, json, os
from websockets.asyncio.client import connect
from qucelerate_ai_gateway import AsyncClient


async def main() -> None:
    async with AsyncClient(os.environ["GATEWAY_URL"], os.environ["GATEWAY_API_KEY"]) as client:
        async with connect(client.realtime_url("voice"),
                           additional_headers=client.realtime_headers()) as socket:
            await socket.send(json.dumps({"type": "session.update", "session": {
                "type": "realtime", "instructions": "Answer in one sentence."}}))
            await socket.send(json.dumps({"type": "conversation.item.create", "item": {
                "type": "message", "role": "user",
                "content": [{"type": "input_text", "text": "What is a gateway?"}]}}))
            await socket.send(json.dumps({"type": "response.create"}))
            async for frame in socket:
                event = json.loads(frame)
                if event["type"] == "response.output_audio_transcript.delta":
                    print(event["delta"], end="", flush=True)
                elif event["type"] == "error":
                    print(event["error"].get("code"), event["error"].get("message"))
                elif event["type"] == "response.done":
                    print("\nusage:", event["response"].get("usage"))
                    break


asyncio.run(main())
```

Send audio as `input_audio_buffer.append` events (base64 PCM16 at 24 kHz) and
play `response.output_audio.delta`. For a browser, your server mints a secret
and hands the page its `value`; the page opens
`new WebSocket(url, ["realtime", "gateway-client-secret." + value])`, the
list `realtime_subprotocols` returns. With `websockets` the same is
`connect(client.realtime_url("voice"), subprotocols=realtime_subprotocols(secret.value))`.
A secret opens one session on its alias before `expires_at`. The session's
close codes, the `error` events the gateway sends and how each response is
charged are in the gateway's realtime quickstart.

## Browser apps

A web page can call one model alias directly through the gateway's Gemini
API endpoints (`/api/inference/gemini`) with Google's `@google/genai` SDK,
using a browser client secret your server mints in place of a key (D-042).
The page never sees your gateway key.

```python
secret = client.browser_client_secret("chat", "https://app.example.com", expires_in=900)
# Hand secret.value and secret.expires_at to the page; mint a new one before it expires.
```

`client.browser_client_secret(model, origin=None, *, expires_in=None, user=None,
request_id=None)` (awaitable on `AsyncClient`) returns a `BrowserClientSecret`
(`value`, `expires_at` in Unix seconds, `model`, `origin`, `request_id`; its
`repr` hides `value`). `origin` is the page's origin exactly as its browser
sends it (`https://app.example.com`, `http://localhost:5173`: no path or
trailing slash); the secret works only from there and only for `model`.
Leave `origin` out (`None`) for a server's secret, such as for Gemini Live from
Node, where the key goes in the URL: the gateway takes it only from requests
that carry no `Origin` header, and the returned `origin` is `None`.
`expires_in` is 60 to 3600 seconds (600 when `None`), and `user` names the end
user, which the page cannot change. Mint from your server only: a request
carrying an `Origin` header is refused with `browser_credential_refused`. The
call sends no `Idempotency-Key`.

## Behavior

- **Idempotency.** Every inference call sends an `Idempotency-Key`: a
  generated UUID, or the `idempotency_key=` you pass. Its retries reuse it, so
  the gateway never runs or charges the call twice. Minting a realtime client
  secret takes no key.
- **Retries.** Only when the gateway refused the request before reserving
  anything (`rate_limit_exceeded`, `concurrency_limit_exceeded`,
  `provider_circuit_open`), at most `max_retries` times (default 2), waiting
  `Retry-After` (at most 60 seconds). Anything that may have reached a
  provider raises, never retries. `clients/conformance/errors.json` lists every
  code.
- **Errors.** All derive from `GatewayError`. `ProblemError` carries `status`,
  `code` (an open string), `request_id` and `retry_after`; `HTTPError` is an
  error response without a problem body; `StreamError` is a stream's terminal
  `error` event; `ProtocolError` is a stream that closed early or sent an
  event over 16 MiB;
  `TransportError`, `DecodeError` and `ConfigError` cover the rest. A stream
  exposes its `X-Request-Id` header as `stream.request_id`.
- **Compatibility.** Unknown response fields and stream events are ignored, as
  contract 1.x requires.
- **Cancellation and timeouts.** Close the stream (or leave its `with` block)
  to stop it; cancelling an `AsyncClient` call closes its connection.
  Non-streaming calls time out after 120 seconds by default (`timeout=`).
- **Secrets.** The API key and realtime client secrets never appear in
  `repr()`.
- **Limits.** A successful non-streaming body over 64 MiB raises
  `DecodeError` (`max_response_bytes=`); an error body is read up to 1 MiB; a
  stream event over 16 MiB raises `ProtocolError`.

## Tests

`pytest` runs `tests/test_conformance.py`, which serves every case of
`clients/conformance` from a local HTTP server to both clients and checks the
requests they send and what they return or raise.
