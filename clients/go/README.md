# QuCelerate AI Gateway client (Go)

A client for the [QuCelerate AI Gateway](https://gateway.qucelerate.com)
inference API, contract 1.0.0: chat, streaming chat, embeddings, image
generation, transcription, speech, and realtime voice client secrets. It is a transport wrapper; authorization, budgets, routing, and settlement stay on
the gateway. It uses only the standard library and needs Go 1.22 or later.

```sh
go get github.com/qucelerate/ai-gateway/clients/go@v0.202612.10
```

The client is released with the gateway, whose versions are calendar
versions (`YYYY.M.PATCH`). A Go module version of 2 or more needs a path
suffix, so the module's versions are `v0.YYYYMM.PATCH`: release
2026.11.0 is `v0.202611.0`, and `gateway.Version` reports `2026.11.0`.

The package is named `gateway`:

```go
import gateway "github.com/qucelerate/ai-gateway/clients/go"
```

```go
client, err := gateway.NewClient("https://gateway.example.com", os.Getenv("GATEWAY_API_KEY"))
if err != nil {
	return err
}
request := gateway.ChatRequest{
	Model:    "chat-default",
	Messages: []gateway.Message{{Role: gateway.RoleUser, Content: "Say hello."}},
}
response, err := client.Chat(ctx, request)
if err != nil {
	return err
}
fmt.Println(response.Content())

stream, err := client.ChatStream(ctx, request)
if err != nil {
	return err
}
defer stream.Close()
for stream.Next() {
	if delta, ok := stream.Event().(gateway.ChoiceDelta); ok && delta.ContentDelta != nil {
		fmt.Print(*delta.ContentDelta)
	}
}
if err := stream.Err(); err != nil {
	return err
}
```

Image generation returns each image as base64; `Bytes` decodes it:

```go
images, err := client.ImageGenerations(ctx, gateway.ImageGenerationRequest{
	Model:  "image-default",
	Prompt: "A lighthouse at dusk, watercolour",
	Size:   "1024x1024",
})
if err != nil {
	return err
}
png, err := images.Data[0].Bytes()
if err != nil {
	return err
}
err = os.WriteFile("lighthouse.png", png, 0o644)
```

Transcription sends the clip (FLAC, MP3, MP4/M4A, Ogg, WAV or WebM, at most
25 MB) as a multipart form, its bytes exactly as given; speech returns the
audio's bytes and their `ContentType`, with `Usage` read from the
`X-Gateway-Usage-*` response headers (nil when the gateway sent none):

```go
clip, err := os.ReadFile("memo.wav")
if err != nil {
	return err
}
transcript, err := client.AudioTranscriptions(ctx, gateway.TranscriptionRequest{
	File:     clip,
	FileName: "memo.wav",
	Model:    "transcribe-default",
	Language: "en",
})
if err != nil {
	return err
}
fmt.Println(transcript.Text)

speech, err := client.AudioSpeech(ctx, gateway.SpeechRequest{
	Model:          "speech-default",
	Input:          "Hello, world.",
	Voice:          "alloy",
	ResponseFormat: gateway.SpeechFormatWAV,
})
if err != nil {
	return err
}
err = os.WriteFile("hello.wav", speech.Audio, 0o644)
```

A user message can carry an audio clip (WAV or MP3) for a model alias that
takes audio; `InputAudioPart` base64-encodes it:

```go
request := gateway.ChatRequest{
	Model: "chat-audio",
	Messages: []gateway.Message{gateway.UserParts(
		gateway.TextPart("What does the speaker ask?"),
		gateway.InputAudioPart(clip, gateway.AudioFormatWAV),
	)},
}
```

### Realtime voice

Realtime sessions (D-039) are WebSockets carrying OpenAI Realtime events as
JSON text frames. The client builds the connection; any WebSocket library
speaks the events. With [`github.com/coder/websocket`](https://github.com/coder/websocket)
(not a dependency of this module), a server-side session dials with the API
key:

```go
import (
	"github.com/coder/websocket"
	"github.com/coder/websocket/wsjson"
)

conn, _, err := websocket.Dial(ctx, client.RealtimeURL("voice"), &websocket.DialOptions{
	HTTPHeader:   client.RealtimeHeader(),
	Subprotocols: []string{gateway.RealtimeSubprotocol},
})
if err != nil {
	return err // a refusal before the upgrade, such as realtime_unsupported
}
defer conn.CloseNow()
conn.SetReadLimit(4 << 20) // audio deltas outgrow the 32 KiB default

for _, event := range []map[string]any{
	{"type": "session.update", "session": map[string]any{"type": "realtime", "instructions": "Answer in one sentence."}},
	{"type": "conversation.item.create", "item": map[string]any{
		"type": "message", "role": "user",
		"content": []any{map[string]any{"type": "input_text", "text": "What is a gateway?"}},
	}},
	{"type": "response.create"},
} {
	if err := wsjson.Write(ctx, conn, event); err != nil {
		return err
	}
}
for {
	var event map[string]any
	if err := wsjson.Read(ctx, conn, &event); err != nil {
		return err // the close code says why: 1008 a budget, 1011 the provider
	}
	switch event["type"] {
	case "response.output_audio.delta":
		// event["delta"] is base64 PCM16 at 24 kHz: play it.
	case "error":
		log.Println("refused:", event["error"])
	case "response.done":
		fmt.Println(event["response"].(map[string]any)["usage"])
		return conn.Close(websocket.StatusNormalClosure, "")
	}
}
```

Send audio as `input_audio_buffer.append` events. A browser cannot set
headers and must never hold the key: your server mints a single-use client
secret and hands its `Value` to the page.

```go
secret, err := client.RealtimeClientSecret(ctx, gateway.RealtimeClientSecretRequest{
	Model:     "voice",
	ExpiresIn: 60, // seconds, 10 to 600; 0 leaves the gateway's 60
	User:      "user-42",
})
if err != nil {
	return err
}
// The page opens:
//   new WebSocket(url, ["realtime", "gateway-client-secret." + secret.Value])
// with url = client.RealtimeURL("voice") and the protocols from
// gateway.RealtimeSubprotocols(secret.Value).
```

The mint sends no `Idempotency-Key`: a retry only mints another secret, and
an unused one expires at `ExpiresAt` (Unix seconds). A `RealtimeClientSecret`
formats its `Value` redacted.

### Browser apps

A web page can call one model alias directly through the gateway's Gemini
API endpoints (`/api/inference/gemini`) with Google's `@google/genai` SDK,
using a browser client secret your server mints in place of a key (D-042).
The page never sees your gateway key.

```go
secret, err := client.BrowserClientSecret(ctx, gateway.BrowserClientSecretRequest{
	Model:     "chat",
	Origin:    "https://app.example.com", // exactly as the browser sends it
	ExpiresIn: 900,                       // seconds, 60 to 3600; 0 leaves the gateway's 600
	User:      "user-42",
})
if err != nil {
	return err
}
// Hand secret.Value and secret.ExpiresAt to the page; mint a new one before it expires.
```

`Origin` has no path or trailing slash (`http://localhost:5173` for a dev
server); the secret works only from there and only for `Model`. Leave
`Origin` empty for a server's secret, such as for Gemini Live from Node, where
the key goes in the URL: the gateway takes it only from requests that carry no
`Origin` header, and the returned `Origin` is empty. `User` names
the end user, which the page cannot change. Mint from your server only: a
request carrying an `Origin` header fails with `browser_credential_refused`.
The mint sends no `Idempotency-Key`, and a `BrowserClientSecret` formats its
`Value` redacted.

`go run ./examples/chat` runs the chat example against `GATEWAY_URL` with
`GATEWAY_API_KEY`.

## Behavior

- **Idempotency.** Every call sends an `Idempotency-Key`: a generated UUID,
  or the key you pass with `WithIdempotencyKey`. A retry of the call reuses
  it, so the gateway never runs or charges the call twice. The realtime
  and browser client secret mints are the exception: they take no key.
- **Retries.** The client retries automatically only when the gateway
  refused the request before reserving anything (`rate_limit_exceeded`,
  `concurrency_limit_exceeded`, `provider_circuit_open`), at most
  `WithMaxRetries` times (default 2), waiting `Retry-After` (at most 60
  seconds, 1 second when absent). Anything that may have reached a provider
  is returned as an error, never retried. See
  `clients/conformance/errors.json` for every code.
- **Errors.** Match them with `errors.As` and `errors.Is`. `*ProblemError`
  carries the gateway's problem: `Status`, `Code` (an open string),
  `RequestID`, and `RetryAfter` (-1 when absent). `*HTTPError` is an error
  response without a problem body. A stream that ends in an `error` event
  fails with `*StreamError`; one that closes early or sends an event over
  16 MiB fails with `ErrProtocol`; a malformed body is `*DecodeError`.
  Network errors come from `net/http` unchanged.
- **Compatibility.** Unknown response fields and stream events are ignored,
  as contract 1.x requires. `FinishReason` and `Code` are open strings.
- **Cancellation and timeouts.** Cancel the context to cancel a call or
  close a stream. Each attempt of a non-streaming call times out after 120
  seconds by default (`WithTimeout`). A stream's response must start within
  the same limit (`ErrTimeout`); after that there is no limit between events.
  With `WithHTTPClient`, leave the `http.Client`'s `Timeout` at zero, or
  streams are cut off.
- **Request IDs.** `ChatResponse.RequestID`, `EmbeddingResponse.RequestID`,
  `ImageGenerationResponse.RequestID`, `TranscriptionResponse.RequestID`,
  `SpeechResponse.RequestID`, `RealtimeClientSecret.RequestID`,
  `BrowserClientSecret.RequestID` and `Stream.RequestID` hold the `X-Request-Id` response header; quote it
  when reporting a problem. `WithRequestID` sends your own.
- **Secrets.** The API key is never logged; `Client` formats with it
  redacted.
- **Limits.** A successful non-streaming body over 64 MiB fails with a
  `*DecodeError` (`WithMaxResponseBytes`); an error body is read up to 1 MiB;
  a stream event over 16 MiB fails with `ErrProtocol`.

## Tests

`go test ./...` runs the unit tests and `conformance_test.go`, which serves
every case of `clients/conformance` from a local server and checks the
requests this client sends and the results it returns.

This module is not published; vendor it or use a `replace` directive.
