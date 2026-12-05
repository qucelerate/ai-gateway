# QuCelerate AI Gateway client (C and C++)

A client for the [QuCelerate AI Gateway](https://gateway.qucelerate.com) inference API, contract 1.0.0: chat, streaming
chat, embeddings, image generation, audio (transcription and speech), and batch files and batches. It is a transport wrapper; authorization, budgets,
routing, and settlement stay on the gateway.

- `libqucelerate-ai-gateway` is a C11 library with a small, ABI-stable C API
  (`include/gateway/gateway.h`). Every object is opaque and created and
  freed through the API, so later versions can change their layout without
  breaking callers. The shared library exports only `gw_*` functions and is
  versioned `libqucelerate-ai-gateway.so.0`.
- `include/gateway/gateway.hpp` is a header-only C++17 wrapper. It copies
  results into standard types (`std::string`, `std::optional`,
  `std::variant`) and throws on failure, so no C++ type crosses the library
  boundary and the wrapper works with any compiler that can call the C API.

It needs libcurl 7.85 or later. JSON is parsed by a vendored copy of
[yyjson](third_party/yyjson/README.md), compiled in with hidden symbols.

```cpp
#include <gateway/gateway.hpp>

gateway::Client client({"https://gateway.example.com", std::getenv("GATEWAY_API_KEY")});
gateway::ChatRequest request{"chat-default", {gateway::Message::user("Say hello.")}};

auto response = client.chat(request);
std::cout << response.content() << "\n";

auto stream = client.chat_stream(request);
while (auto event = stream.next()) {
    if (auto *delta = std::get_if<gateway::ChoiceDelta>(&*event); delta && delta->content_delta) {
        std::cout << *delta->content_delta;
    }
}
```

The same in C:

```c
#include <gateway/gateway.h>

gw_global_init(NULL);
gw_client_options *options = gw_client_options_new();
gw_client_options_set_base_url(options, "https://gateway.example.com");
gw_client_options_set_api_key(options, getenv("GATEWAY_API_KEY"));
gw_client *client = NULL;
gw_error *error = NULL;
if (gw_client_new(options, &client, &error) != GW_OK) { /* gw_error_message(error) */ }
gw_client_options_free(options);

gw_chat_request *request = gw_chat_request_new("chat-default");
gw_chat_request_add_message(request, "user", "Say hello.");

gw_chat_response *response = NULL;
if (gw_chat(client, request, NULL, &response, &error) == GW_OK) {
    const char *content = gw_chat_response_choice_content(response, 0, NULL);
    puts(content ? content : "");
    gw_chat_response_free(response);
} else {
    fprintf(stderr, "%s (request %s)\n", gw_error_message(error), gw_error_request_id(error));
    gw_error_free(error);
}

gw_stream *stream = NULL;
if (gw_chat_stream_open(client, request, NULL, &stream, &error) == GW_OK) {
    const gw_event *event;
    gw_status status;
    while ((status = gw_stream_next(stream, &event, &error)) == GW_OK) {
        size_t length;
        const char *delta = gw_event_content_delta(event, &length);
        if (gw_event_get_type(event) == GW_EVENT_CHOICE_DELTA && delta) {
            fwrite(delta, 1, length, stdout);
        }
    }
    if (status != GW_DONE) { /* the stream failed: error is set */ }
    gw_stream_free(stream);
}
gw_error_free(error);
gw_chat_request_free(request);
gw_client_free(client);
gw_global_cleanup();
```

`examples/chat.cpp` (built as `gateway_chat`) runs a call and a stream
against `GATEWAY_URL` with `GATEWAY_API_KEY`.

### Image generation

Images come back as base64 only, never URLs; the client also decodes them.
`size` and `quality` are in the provider's terms and must be ones the
alias's route lists.

```cpp
auto images = client.image_generations({"image-default", "A lighthouse at dusk, watercolour", 1, "1024x1024"});
std::ofstream("lighthouse.png", std::ios::binary) << images.data[0].bytes;
```

In C: `gw_image_request_new(model, prompt)` with `gw_image_request_set_n`
(1 to 4), `_set_size`, `_set_quality`, `_set_output_format` (`png`, `jpeg`
or `webp`) and `_set_user`, then `gw_image_generations`. A
`gw_image_response` gives `gw_image_response_count` images, each as
`gw_image_response_b64_json` and decoded `gw_image_response_bytes`, with
`gw_image_response_revised_prompt` where the model rewrote the prompt;
`gw_usage_get(usage, GW_USAGE_IMAGES, &n)` counts the images billed.
`GW_HAS_IMAGES` is defined by headers that declare these calls.

```c
gw_image_request *image = gw_image_request_new("image-default", "A lighthouse at dusk, watercolour");
gw_image_request_set_size(image, "1024x1024");
gw_image_response *images = NULL;
if (gw_image_generations(client, image, NULL, &images, &error) == GW_OK) {
    size_t length;
    const unsigned char *png = gw_image_response_bytes(images, 0, &length);
    fwrite(png, 1, length, file);
    gw_image_response_free(images);
}
gw_image_request_free(image);
```

### Audio

Transcription takes a clip (FLAC, MP3, MP4/M4A, Ogg, WAV or WebM, at most
25 MB) and sends it as multipart form data, its bytes exactly as given;
speech returns the audio itself, with its usage read from the response's
`X-Gateway-Usage-*` headers. A user message can also carry a WAV or MP3
clip as an `input_audio` part for a model alias whose deployments all take
audio.

```cpp
std::string clip = read_file("memo.wav");
auto transcript = client.audio_transcriptions({"transcribe-default", clip, "memo.wav"});
std::cout << transcript.text << "\n";

auto speech = client.audio_speech({"speech-default", "Hello, world.", "alloy"});
std::ofstream("hello.mp3", std::ios::binary) << speech.audio; // speech.content_type: audio/mpeg

client.chat({"chat-audio", {gateway::Message::user_audio("What does the speaker ask?", clip, "wav")}});
```

In C: `gw_transcription_request_new(model, data, length)` copies the clip;
`gw_transcription_request_set_filename` (default `audio`), `_set_language`,
`_set_prompt`, `_set_temperature` (0 to 1) and `_set_user` set the form's
other fields, and `gw_audio_transcriptions` returns a
`gw_transcription_response` with `gw_transcription_response_text`. A retry
resends the same form. `gw_speech_request_new(model, input, voice)` with
`gw_speech_request_set_instructions`, `_set_speed` (0.25 to 4),
`_set_response_format` (`mp3`, `opus`, `aac`, `flac`, `wav` or `pcm`) and
`_set_user`, then `gw_audio_speech`, gives a `gw_speech_response`:
`gw_speech_response_audio` (bytes and length), `_content_type`,
`_request_id` and `_usage`, NULL when the gateway sent no usage headers.
An error response is always a failure, never audio.
`gw_chat_request_add_audio_part(request, data, length, "wav")` appends a
clip, base64-encoded, to the last (user) message. `GW_USAGE_AUDIO_SECONDS`,
`GW_USAGE_AUDIO_INPUT_TOKENS`, `GW_USAGE_AUDIO_OUTPUT_TOKENS` and
`GW_USAGE_CHARACTERS` count the audio billed. `GW_HAS_AUDIO` is defined by
headers that declare these calls.

```c
gw_transcription_request *transcription = gw_transcription_request_new("transcribe-default", clip, clip_length);
gw_transcription_request_set_language(transcription, "en");
gw_transcription_response *transcript = NULL;
if (gw_audio_transcriptions(client, transcription, NULL, &transcript, &error) == GW_OK) {
    puts(gw_transcription_response_text(transcript, NULL));
    gw_transcription_response_free(transcript);
}
gw_transcription_request_free(transcription);

gw_speech_request *speech = gw_speech_request_new("speech-default", "Hello, world.", "alloy");
gw_speech_response *audio = NULL;
if (gw_audio_speech(client, speech, NULL, &audio, &error) == GW_OK) {
    size_t length;
    const unsigned char *bytes = gw_speech_response_audio(audio, &length);
    fwrite(bytes, 1, length, file);
    gw_speech_response_free(audio);
}
gw_speech_request_free(speech);
```

### Batches

A batch (OpenAI's Batch API shape) is a JSONL file of requests, one per
line, each `{"custom_id", "method": "POST", "url", "body"}`, run within 24
hours at the batch price. Every line is validated and reserved against
budgets when the batch is created; each is then accounted as a request of
its own.

```cpp
auto file = client.upload_file("questions.jsonl", jsonl);
auto batch = client.create_batch({file.id, "/v1/chat/completions", {{"name", "nightly"}}});
// later
batch = client.batch(batch.id);
if (batch.output_file_id) {
    std::string results = client.file_content(*batch.output_file_id); // JSONL, by custom_id
}
```

In C: `gw_file_upload` (multipart, at most 64 MiB), `gw_batch_request_new`
with `gw_batch_request_set_metadata`, then `gw_batch_create`,
`gw_batch_retrieve`, `gw_batch_cancel` and `gw_batches_list` (pages of
borrowed `gw_batch`es with `gw_batch_page_has_more` and
`gw_batch_page_last_id`), and `gw_file_download` (at most 256 MiB) for the
output and error files. A `gw_batch` gives its status, files, moments
(`gw_batch_time_get`), line counts (`gw_batch_count_get`), metadata, and its
raw JSON (`gw_batch_json`), which includes the gateway's account of its jobs
and cost on a single read. `GW_HAS_BATCHES` is defined by headers that
declare these calls.

### Realtime voice

`GET /api/inference/v1/realtime?model=<alias>` is a WebSocket carrying
OpenAI Realtime events as JSON text frames (D-039; see
`apps/docs/quickstarts/realtime.md`). This library speaks HTTP only: it
mints client secrets and builds the URL and subprotocols, and you open the
session with any WebSocket library. Nothing here adds a dependency.

A server authenticates with its API key as `Authorization: Bearer <key>`
(the key you gave the client; the library never hands it back). A browser or
other untrusted device must never hold the key: your server mints a
single-use secret for one session and hands over its value, which the device
offers as the subprotocols `realtime` and `gateway-client-secret.<secret>`.

```cpp
auto secret = client.realtime_client_secret("voice", 120);       // expires_in 10..600, default 60
std::string url = client.realtime_url("voice");                   // wss://gateway.example.com/api/inference/v1/realtime?model=voice
auto protocols = gateway::Client::realtime_subprotocols(secret.value); // {"realtime", "gateway-client-secret.gwrt_..."}
```

In C: `gw_realtime_client_secret(client, model, expires_in, user, options,
&secret, &error)` (`expires_in` 0 and `user` NULL send neither) gives a
`gw_realtime_secret` with `gw_realtime_secret_value`, `_expires_at` (Unix
seconds), `_model` and `_request_id`; free it with
`gw_realtime_secret_free`, which wipes the value. A mint sends no
`Idempotency-Key`: a retried mint just makes another secret, and an unused
one expires. `gw_realtime_url(client, model)` and
`gw_realtime_subprotocols(secret)` (`"realtime,
gateway-client-secret.<secret>"`) return strings to free with
`gw_string_free`. `GW_HAS_REALTIME` is defined by headers that declare
these calls.

A whole session from a server with [libwebsockets](https://libwebsockets.org)
(4.x), with the key as a bearer header:

```c
#include <gateway/gateway.h>
#include <libwebsockets.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static const char *api_key;
static const char *events[] = {
    "{\"type\":\"session.update\",\"session\":{\"type\":\"realtime\",\"instructions\":\"Answer in one sentence.\"}}",
    "{\"type\":\"conversation.item.create\",\"item\":{\"type\":\"message\",\"role\":\"user\","
    "\"content\":[{\"type\":\"input_text\",\"text\":\"What is a gateway?\"}]}}",
    "{\"type\":\"response.create\"}",
};
static size_t sent;
static int done;

static int on_event(struct lws *wsi, enum lws_callback_reasons reason, void *user, void *in, size_t len) {
    (void)user;
    switch (reason) {
    case LWS_CALLBACK_CLIENT_APPEND_HANDSHAKE_HEADER: { /* the bearer header */
        unsigned char **p = in, *end = *p + len;
        char value[512];
        snprintf(value, sizeof value, "Bearer %s", api_key);
        return lws_add_http_header_by_token(wsi, WSI_TOKEN_HTTP_AUTHORIZATION, (unsigned char *)value,
                                            (int)strlen(value), p, end) ? -1 : 0;
    }
    case LWS_CALLBACK_CLIENT_ESTABLISHED:
    case LWS_CALLBACK_CLIENT_WRITEABLE:
        if (sent < sizeof events / sizeof *events) {
            unsigned char frame[LWS_PRE + 1024];
            size_t n = strlen(events[sent]);
            memcpy(frame + LWS_PRE, events[sent++], n);
            lws_write(wsi, frame + LWS_PRE, n, LWS_WRITE_TEXT);
            lws_callback_on_writable(wsi);
        }
        break;
    case LWS_CALLBACK_CLIENT_RECEIVE: /* one JSON event per text frame (may arrive in fragments) */
    {
        static char text[1 << 16];
        snprintf(text, sizeof text, "%.*s", (int)len, (const char *)in);
        printf("%s\n", text);
        if (strstr(text, "\"type\":\"response.done\"")) {
            return -1; /* close after the first response */
        }
        break;
    }
    case LWS_CALLBACK_CLIENT_CONNECTION_ERROR:
    case LWS_CALLBACK_CLIENT_CLOSED:
        done = 1;
        break;
    default:
        break;
    }
    return 0;
}

int main(void) {
    api_key = getenv("GATEWAY_API_KEY");
    gw_global_init(NULL);
    gw_client_options *options = gw_client_options_new();
    gw_client_options_set_base_url(options, getenv("GATEWAY_BASE_URL"));
    gw_client_options_set_api_key(options, api_key);
    gw_client *client = NULL;
    if (gw_client_new(options, &client, NULL) != GW_OK) {
        return 1;
    }
    char *url = gw_realtime_url(client, "voice"); /* wss://host/api/inference/v1/realtime?model=voice */

    static const struct lws_protocols protocols[] = {{"realtime", on_event, 0, 1 << 16, 0, NULL, 0}, LWS_PROTOCOL_LIST_TERM};
    struct lws_context_creation_info info = {0};
    info.port = CONTEXT_PORT_NO_LISTEN;
    info.protocols = protocols;
    info.options = LWS_SERVER_OPTION_DO_SSL_GLOBAL_INIT;
    struct lws_context *context = lws_create_context(&info);

    const char *scheme, *host, *path;
    int port;
    char parsed[1024], with_slash[1024];
    snprintf(parsed, sizeof parsed, "%s", url);
    lws_parse_uri(parsed, &scheme, &host, &port, &path); /* path comes back without its '/' */
    snprintf(with_slash, sizeof with_slash, "/%s", path);
    struct lws_client_connect_info connect = {0};
    connect.context = context;
    connect.address = host;
    connect.host = host;
    connect.origin = host;
    connect.port = port;
    connect.path = with_slash;
    connect.protocol = "realtime";
    connect.ssl_connection = strcmp(scheme, "wss") == 0 ? LCCSCF_USE_SSL : 0;
    lws_client_connect_via_info(&connect);
    while (!done && lws_service(context, 0) >= 0) {
    }
    lws_context_destroy(context);
    gw_string_free(url);
    gw_client_free(client);
    gw_global_cleanup();
    return 0;
}
```

From a device that holds a client secret instead of the key, drop the
`APPEND_HANDSHAKE_HEADER` case and offer the secret as a subprotocol:
`connect.protocol = gw_realtime_subprotocols(secret)`, i.e. `"realtime,
gateway-client-secret.gwrt_..."` (free it after the session). The gateway
selects `realtime`. Send audio as `input_audio_buffer.append` events (base64
PCM16 at 24 kHz) and play back `response.output_audio.delta`. A budget that
cannot hold the next response closes with code 1008 after an `error` event;
the route's longest session closes with 1000.

In C++ the same session with Boost.Beast takes the URL from
`client.realtime_url(...)` and either header:

```cpp
websocket::stream<beast::ssl_stream<beast::tcp_stream>> ws{io, tls};
ws.set_option(websocket::stream_base::decorator([&](websocket::request_type &request) {
    request.set(http::field::authorization, "Bearer " + api_key); // from a server
    // or, with a client secret:
    // request.set(http::field::sec_websocket_protocol, "realtime, gateway-client-secret." + secret.value);
}));
ws.handshake(host, "/api/inference/v1/realtime?model=voice"); // the path and query of client.realtime_url("voice")
ws.write(net::buffer(std::string(R"({"type":"response.create"})")));
```

### Browser apps

A web page can call one model alias directly through the gateway's Gemini
API endpoints (`/api/inference/gemini`) with Google's `@google/genai` SDK,
using a browser client secret your server mints in place of a key (D-042).
The page never sees your gateway key.

```cpp
auto secret = client.browser_client_secret("chat", "https://app.example.com", 900); // expires_in 60..3600, default 600
// Hand secret.value and secret.expires_at to the page; mint a new one before it expires.
```

In C: `gw_browser_client_secret(client, model, origin, expires_in, user,
options, &secret, &error)` (`expires_in` 0 and `user` NULL send neither)
gives a `gw_browser_secret` with `gw_browser_secret_value`, `_expires_at`
(Unix seconds), `_model`, `_origin` and `_request_id`; free it with
`gw_browser_secret_free`, which wipes the value. `origin` is the page's
origin exactly as its browser sends it (`https://app.example.com`,
`http://localhost:5173`: no path or trailing slash); the secret works only
from there and only for `model`. A NULL `origin` (in C++, `std::nullopt`)
sends none and mints a server's secret, such as for Gemini Live from Node,
where the key goes in the URL: the gateway takes it only from requests that
carry no `Origin` header, and `gw_browser_secret_origin` returns NULL (the C++
`origin` is unset). `user` names the end user, which the page
cannot change. Mint from your server only: a request carrying an `Origin`
header is refused with `browser_credential_refused`. A mint sends no
`Idempotency-Key`. `GW_HAS_BROWSER_SECRETS` is defined by headers that
declare these calls.

## Building

```sh
cmake -S clients/c -B build -DCMAKE_BUILD_TYPE=Release
cmake --build build
ctest --test-dir build --output-on-failure
cmake --install build --prefix /usr/local
```

The install holds `libqucelerate-ai-gateway.so.0`, the headers
(`<gateway/gateway.h>`, `<gateway/gateway.hpp>`), a CMake package and
`qucelerate-ai-gateway.pc`, so a project finds the library either way:

```cmake
find_package(qucelerate-ai-gateway REQUIRED)   # CMAKE_PREFIX_PATH names the prefix
target_link_libraries(app PRIVATE qucelerate::ai-gateway)
```

```sh
cc app.c $(pkg-config --cflags --libs qucelerate-ai-gateway)
```

`-DGATEWAY_BUILD_TESTS=OFF` skips the tests (a release source archive
builds without them). `-DGATEWAY_SANITIZE=ON` builds with AddressSanitizer
and UndefinedBehaviorSanitizer, and `-DGATEWAY_WERROR=ON` turns this
library's warnings into errors, as CI does.

## Behavior

- **Idempotency.** Chat, streams, embeddings, image generation, audio and `gw_batch_create` send an
  `Idempotency-Key`: a generated UUID, or the key set with
  `gw_call_options_set_idempotency_key`. A retry of the call reuses it, so
  the gateway never runs or charges the call twice. File uploads, batch
  reads, lists, cancels and downloads, and realtime and browser client
  secrets, send none.
- **Retries.** The client retries automatically only when the gateway
  refused the request before reserving anything (`rate_limit_exceeded`,
  `concurrency_limit_exceeded`, `provider_circuit_open`), at most
  `gw_client_options_set_max_retries` times (default 2), waiting
  `Retry-After` (at most 60 seconds, 1 second when absent). Anything that
  may have reached a provider is returned as an error, never retried. See
  `clients/conformance/errors.json` for every code.
- **Errors.** Every call returns a `gw_status` and, on failure, an optional
  `gw_error` to free. `GW_E_PROBLEM` carries the gateway's problem:
  `gw_error_http_status`, `gw_error_code` (an open string),
  `gw_error_request_id`, and `gw_error_retry_after` (-1 when absent).
  `GW_E_HTTP` is an error response without a problem body. A stream that
  ends in an `error` event fails with `GW_E_STREAM`, after the events
  before it; one that closes early or sends an event over 16 MiB fails with
  `GW_E_PROTOCOL`; a body that does not match the contract is
  `GW_E_DECODE`. The C++ wrapper throws `gateway::ProblemError`,
  `HttpError`, `StreamError` and so on, all derived from `gateway::Error`.
- **Compatibility.** Unknown response fields and stream events are ignored,
  as contract 1.x requires. Finish reasons and codes are open strings.
  `gw_chat_response_json` and `gw_event_json` give the raw JSON for fields
  this version does not model. Known events missing a field the contract
  requires fail the stream with `GW_E_DECODE`.
- **Text.** Strings are NUL-terminated UTF-8. Model text (content, refusals,
  deltas, tool arguments) may also contain NUL bytes, so its accessors take
  an optional `size_t *length`; `gw_chat_request_add_message_n` and
  `gw_embedding_request_add_input_n` send such text. The C++ wrapper always
  keeps the full length.
- **Cancellation and timeouts.** A `gw_cancel` flag, set with
  `gw_call_options_set_cancel`, cancels a call, its retry wait, or a stream
  from any thread (`GW_E_CANCELLED`). Each attempt of a non-streaming call
  times out after 120 seconds by default
  (`gw_client_options_set_timeout_ms`, `GW_E_TIMEOUT`). A stream's response
  must start within the same limit; after that there is no limit between
  events.
- **Limits.** A successful body over 64 MiB (256 MiB for a file download) fails the call with
  `GW_E_DECODE`, and an error body is read only to its first 1 MiB, so a
  misbehaving peer cannot grow the client's memory without bound.
- **Request IDs.** `gw_chat_response_request_id`,
  `gw_embedding_response_request_id`, `gw_image_response_request_id`,
  `gw_transcription_response_request_id`, `gw_speech_response_request_id`,
  `gw_realtime_secret_request_id`, `gw_browser_secret_request_id` and
  `gw_stream_request_id` give the
  `X-Request-Id` response header; quote it when reporting a problem.
  `gw_call_options_set_request_id` sends your own.
- **Transport.** Only `http` and `https` are allowed, redirects are not
  followed, and TLS verification is always on; trust a private CA with
  `gw_client_options_set_ca_file` or `gw_client_options_set_ca_path`. Header
  values with control characters are rejected (`GW_E_CONFIG`).
- **Threads.** Call `gw_global_init` once before other threads use the
  library. A `gw_client` may be used by several threads at once; every
  other object is used by one thread at a time. `gw_global_init` can take a
  `gw_allocator` for the library's own memory (libcurl keeps its own).
- **Secrets.** The API key is sent only in the `Authorization` header and
  is never logged. A realtime client secret is wiped when freed; hand it
  only to the one client that opens its session. A browser client secret is
  wiped when freed too.

## Tests

`ctest` runs `test_c`, unit tests of the C API (the stream parser, argument
checks, limits, timeouts, cancellation, and the files and batches requests
as a local server receives them, the realtime mint, URL and
subprotocols, and the browser client secret mint) on a counting allocator that fails
any test that leaks, and `conformance`, which serves every case of
`clients/conformance` from a local server through the C++ wrapper and
checks the requests this client sends and the results it returns. The
conformance cases cover chat, streams, embeddings, image generation, audio, and realtime and
browser client secrets; files and batches
have none yet in any client.

This library is not published; build it from this directory.
