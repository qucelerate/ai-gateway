# QuCelerate AI Gateway client (Java)

A client for the [QuCelerate AI Gateway](https://gateway.qucelerate.com)
inference API, contract 1.0.0: chat, streaming chat, embeddings, image
generation, transcription, speech, and realtime client secrets, each with a blocking and a `CompletableFuture` form. It is a transport wrapper;
authorization, budgets, routing, and settlement stay on the gateway. It
needs Java 17 or later and depends only on `java.net.http` and Jackson.

```xml
<dependency>
  <groupId>com.qucelerate</groupId>
  <artifactId>qucelerate-ai-gateway</artifactId>
  <version>2026.12.11</version>
</dependency>
```

The classes are in `com.qucelerate.aigateway` (automatic module name
`com.qucelerate.aigateway`).

```java
GatewayClient client = GatewayClient.builder("https://gateway.example.com")
        .apiKey(System.getenv("GATEWAY_API_KEY"))
        .build();
ChatRequest request = new ChatRequest("chat-default", List.of(Message.user("Say hello.")));

ChatResponse response = client.chat(request);
System.out.println(response.content());

try (ChatStream stream = client.chatStream(request)) {
    for (StreamEvent event : stream) {
        if (event instanceof StreamEvent.ChoiceDelta delta && delta.contentDelta() != null) {
            System.out.print(delta.contentDelta());
        }
    }
}

client.chatAsync(request).thenAccept(answer -> System.out.println(answer.content()));
```

Image generation returns base64; `Image.bytes()` decodes it:

```java
ImageGenerationResponse images = client.imageGenerations(
        new ImageGenerationRequest("image-default", "A lighthouse at dusk, watercolour")
                .withSize("1024x1024").withOutputFormat("png"));
Files.write(Path.of("lighthouse.png"), images.data().get(0).bytes());
```

Transcription sends the clip's bytes (FLAC, MP3, M4A, Ogg, WAV or WebM, at
most 25 MB) as a multipart form; speech returns the audio bytes, their
`contentType()`, and `usage()` read from the response headers (`null` when
the gateway counted nothing). A chat message takes a WAV or MP3 clip as a
part:

```java
TranscriptionResponse transcript = client.audioTranscriptions(
        new TranscriptionRequest("transcribe-default", Files.readAllBytes(Path.of("memo.wav")), "memo.wav")
                .withLanguage("en"));
System.out.println(transcript.text());

SpeechResponse speech = client.audioSpeech(
        new SpeechRequest("speech-default", "Hello, world.", "alloy").withResponseFormat("mp3"));
Files.write(Path.of("hello.mp3"), speech.audio());

ChatRequest question = new ChatRequest("chat-audio", List.of(Message.userParts(
        ContentPart.text("What does the speaker ask?"),
        ContentPart.audio(Files.readAllBytes(Path.of("memo.wav")), "wav"))));
```

For reactive code, `stream.publisher(executor)` adapts a stream to a
`java.util.concurrent.Flow.Publisher<StreamEvent>` that reads on the
executor as its subscriber requests events and sends exactly one terminal
signal; Reactor and RxJava wrap a `Flow.Publisher`
directly (`JdkFlowAdapter`, `FlowAdapters`).

`examples/Chat.java` sends one chat call and one streamed call:

```sh
mvn -q package
mvn -q dependency:build-classpath -Dmdep.includeScope=runtime -Dmdep.outputFile=classpath.txt
javac -d target/examples -cp "target/classes:$(cat classpath.txt)" examples/Chat.java
GATEWAY_URL=https://gateway.example.com GATEWAY_API_KEY=gw_... \
  java -cp "target/examples:target/classes:$(cat classpath.txt)" Chat chat-default "Say hello."
```

## Realtime voice

The gateway relays OpenAI's Realtime API as a WebSocket at
`/api/inference/v1/realtime` (D-039). The client does not hold the session;
it gives you the URI and the credentials, and any WebSocket library speaks
the events (OpenAI Realtime events as JSON text frames). With the JDK's
`java.net.http.WebSocket` and a server-side key:

```java
GatewayClient client = GatewayClient.builder("https://gateway.example.com")
        .apiKey(System.getenv("GATEWAY_API_KEY"))
        .build();
CompletableFuture<JsonNode> done = new CompletableFuture<>();
ObjectMapper json = new ObjectMapper();

WebSocket.Builder builder = HttpClient.newHttpClient().newWebSocketBuilder();
client.realtimeHeaders().forEach(builder::header);       // Authorization: Bearer gw_...
WebSocket socket = builder.buildAsync(client.realtimeUri("voice"), new WebSocket.Listener() {
    private final StringBuilder text = new StringBuilder();

    @Override
    public CompletionStage<?> onText(WebSocket webSocket, CharSequence data, boolean last) {
        text.append(data);
        if (last) {
            try {
                JsonNode event = json.readTree(text.toString());
                switch (event.path("type").asText()) {
                    case "response.output_text.delta", "response.output_audio_transcript.delta" ->
                            System.out.print(event.path("delta").asText());
                    case "response.done" -> done.complete(event.path("response").path("usage"));
                    case "error" -> done.completeExceptionally(new IllegalStateException(
                            event.path("error").path("code").asText() + ": "
                                    + event.path("error").path("message").asText()));
                    default -> { }
                }
            } catch (IOException error) {
                done.completeExceptionally(error);
            }
            text.setLength(0);
        }
        webSocket.request(1);
        return null;
    }

    @Override
    public void onError(WebSocket webSocket, Throwable error) {
        done.completeExceptionally(error);
    }
}).join();

socket.sendText("""
        {"type":"session.update","session":{"type":"realtime","instructions":"Answer in one sentence."}}""", true).join();
socket.sendText("""
        {"type":"conversation.item.create","item":{"type":"message","role":"user",\
        "content":[{"type":"input_text","text":"What is a gateway?"}]}}""", true).join();
socket.sendText("{\"type\":\"response.create\"}", true).join();
System.out.println("\nusage: " + done.join());
socket.sendClose(WebSocket.NORMAL_CLOSURE, "done").join();
```

Send audio as `input_audio_buffer.append` events (base64 PCM16 at 24 kHz by
default) and play back `response.output_audio.delta`.

A browser cannot set headers on a WebSocket and must never hold an API key.
Your server mints a single-use client secret instead and hands `value` to the
page. No `Idempotency-Key` is sent: a retried mint only makes another secret,
and an unused one expires.

```java
RealtimeClientSecret secret = client.realtimeClientSecret("voice", 120, "user-42");
// secret.value() (gwrt_...), secret.expiresAt() (Unix seconds), secret.model()
```

The page offers it as subprotocols beside `realtime`, in JavaScript
`new WebSocket(url, ['realtime', 'gateway-client-secret.' + value])`.
`GatewayClient.realtimeSubprotocols(secret.value())` returns that list, for
example to try a secret from Java:

```java
List<String> protocols = GatewayClient.realtimeSubprotocols(secret.value());
WebSocket browserLike = HttpClient.newHttpClient().newWebSocketBuilder()
        .subprotocols(protocols.get(0), protocols.subList(1, protocols.size()).toArray(String[]::new))
        .buildAsync(client.realtimeUri("voice"), listener)
        .join();
```

A secret opens one session, on the alias it was minted for, within
`expiresIn` seconds (10 to 600, 60 by default). An alias with no realtime
route is refused with `realtime_unsupported`; see the gateway's realtime
quickstart for close codes and what the gateway enforces.

## Browser apps

A web page can call one model alias directly through the gateway's Gemini
API endpoints (`/api/inference/gemini`) with Google's `@google/genai` SDK,
using a browser client secret your server mints in place of a key (D-042).
The page never sees your gateway key.

```java
BrowserClientSecret secret = client.browserClientSecret("chat", "https://app.example.com", 900, "user-42");
// secret.value() (gwbs_...), secret.expiresAt() (Unix seconds), secret.model(), secret.origin()
```

`browserClientSecret` and `browserClientSecretAsync` take `(model, origin,
expiresIn, user)` or a `BrowserClientSecretRequest` (`withExpiresIn`,
`withUser`); `null` fields are not sent. `origin` is the page's origin
exactly as its browser sends it (`https://app.example.com`,
`http://localhost:5173`: no path or trailing slash); the secret works only
from there and only for `model`. A `null` origin (or
`new BrowserClientSecretRequest(model)`) mints a server's secret, such as for
Gemini Live from Node, where the key goes in the URL: the gateway takes it only
from requests that carry no `Origin` header, and the returned `origin()` is
`null`. `expiresIn` is 60 to 3600 seconds (600 by
default). `toString()` leaves the secret out. Mint from your server only: a
request carrying an `Origin` header is refused with
`browser_credential_refused`. No `Idempotency-Key` is sent.

## Behavior

- **Idempotency.** Every inference call sends an `Idempotency-Key`: a generated UUID,
  or `CallOptions.idempotencyKey(...)` when you set one. A retry of the call
  reuses it, so the gateway never runs or charges the call twice. A realtime
  or browser client secret mint sends none; it is retried on the same codes.
- **Retries.** The client retries automatically only when the gateway
  refused the request before reserving anything (`rate_limit_exceeded`,
  `concurrency_limit_exceeded`, `provider_circuit_open`), at most
  `maxRetries` times (default 2), waiting `Retry-After` (at most 60 seconds,
  1 second when absent). Anything that may have reached a provider is
  thrown, never retried. See `clients/conformance/errors.json` for every
  code.
- **Errors.** Every exception extends the unchecked `GatewayException`.
  `ProblemException` carries the gateway's problem: `status()`, `code()` (an
  open string), `requestId()` and `retryAfter()`. `HttpStatusException` is an
  error response without a problem body. A stream that ends in an `error`
  event throws `StreamException`; one that closes early or sends an event
  over 16 MiB throws `ProtocolException`; a malformed body or event is
  `DecodeException`; network failures and timeouts are `TransportException`
  (`timedOut()` tells them apart); `ConfigException` is an invalid option.
  Async calls complete exceptionally with the same exceptions.
- **Compatibility.** Unknown response fields and stream events are ignored,
  as contract 1.x requires. `finishReason()` and `code()` are open strings.
- **Cancellation and timeouts.** Each attempt of a non-streaming call times
  out after 120 seconds by default (`Builder.timeout`). A stream's response
  must start within the same limit; after that there is no limit between
  events. Close a stream (or leave its try-with-resources block) to cancel
  it, from any thread. Cancelling an async call's future, or interrupting a
  blocking call, aborts its request or its wait before a retry; a stream
  that arrives afterwards is closed.
- **Limits.** A successful non-streaming body over 64 MiB fails with
  `DecodeException` (`Builder.maxResponseBytes`); an error body is read up
  to 1 MiB.
- **Request IDs.** `ChatResponse.requestId()`, `EmbeddingResponse.requestId()`,
  `ImageGenerationResponse.requestId()`, `TranscriptionResponse.requestId()`,
  `SpeechResponse.requestId()`, `RealtimeClientSecret.requestId()`, `BrowserClientSecret.requestId()`
  and `ChatStream.requestId()` hold the `X-Request-Id` response header; quote
  it when reporting a problem. `CallOptions.withRequestId` sends your own.
- **Secrets.** The API key is never logged; `GatewayClient.toString()`
  redacts it, as `RealtimeClientSecret.toString()` and `BrowserClientSecret.toString()` do
  their secrets.

## Tests

`mvn verify` compiles with every lint warning as an error and runs the unit
tests and `ConformanceTest`, which serves every case of `clients/conformance`
from a local server and checks the requests this client sends and the
results it returns, through both the blocking and the asynchronous API.

A plain `mvn deploy` publishes nothing (`maven.deploy.skip`): releases go
to Maven Central from the public repository's release workflow, with the
`release` profile (sources and javadoc jars, GPG signatures and the Central
Portal plugin). `mvn install` installs a local build.
