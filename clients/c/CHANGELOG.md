# Changelog: QuCelerate AI Gateway client (C and C++)

All notable changes to this client. Each release has a `## <version>` section,
which becomes its GitHub release notes (`clients/release/changelog.py`).
Since 2026.11.0 the client is released with the gateway, under the
calendar version (YYYY.M.PATCH, see the repository's CHANGELOG.md) of the
release that last changed it: a release that doesn't change the client has
no section here and doesn't publish it again; a
`### Breaking` heading marks a change that needs code changes. The client
implements the gateway's inference contract 1.0.0.

## 2026.12.22

No changes to this client; it is released with the gateway under the same version.

## 2026.12.21

No changes to this client; it is released with the gateway under the same version.

## 2026.12.20

No changes to this client; it is released with the gateway under the same version.

## 2026.12.19

No changes to this client; it is released with the gateway under the same version.

## 2026.12.18

No changes to this client; it is released with the gateway under the same version.

## 2026.12.17

No changes to this client; it is released with the gateway under the same version.

## Unreleased

## 2026.12.16

No changes to this client; it is released with the gateway under the same version.

## 2026.12.15

No changes to this client; it is released with the gateway under the same version.

## 2026.12.14

No changes to this client; it is released with the gateway under the same version.

## 2026.12.13

No changes to this client; it is released with the gateway under the same version.

## 2026.12.12

No changes to this client; it is released with the gateway under the same version.

## 2026.12.11

No changes to this client; it is released with the gateway under the same version.

## 2026.12.10

No changes to this client; it is released with the gateway under the same version.

## 2026.12.9

No changes to this client; it is released with the gateway under the same version.

## 2026.12.8

No changes to this client; it is released with the gateway under the same version.

## 2026.12.7

No changes to this client; it is released with the gateway under the same version.

## 2026.12.6

No changes to this client; it is released with the gateway under the same version.

## 2026.12.5

No changes to this client; it is released with the gateway under the same version.

## 2026.12.4

No changes to this client; it is released with the gateway under the same version.

## 2026.12.3

Adds symbols only: no existing signature or behavior changes, and the SONAME stays
`libqucelerate-ai-gateway.so.0`.

### Added

- Reasoning effort (D-041): `gw_chat_request_set_reasoning_effort` sends `reasoning_effort`, one
  of `"none"`, `"minimal"`, `"low"`, `"medium"`, `"high"`, `"xhigh"` or `"max"` (`GW_E_CONFIG`
  otherwise; `NULL` clears it), and `GW_HAS_REASONING_EFFORT` marks a header that declares it.
  The C++ wrapper's `gateway::ChatRequest` gains `reasoning_effort`, an optional string. A model
  alias whose route does not take the level refuses the call with
  `reasoning_effort_unsupported`.
- Browser apps (D-042): `gw_browser_client_secret(client, model, origin, expires_in, user,
  options, &secret, &error)` mints a browser client secret (`POST
  /api/inference/v1/client_secrets`) that a web page at `origin` sends as its key, with Google's
  `@google/genai` SDK against the gateway's Gemini API endpoints, to call `model`
  (`expires_in` 0 and `user` NULL send neither). It gives a `gw_browser_secret` read with
  `gw_browser_secret_value`, `_expires_at` (Unix seconds), `_model`, `_origin` and
  `_request_id`, and freed with `gw_browser_secret_free`, which wipes the value.
  `GW_HAS_BROWSER_SECRETS` marks a header that declares it. The C++ wrapper's
  `Client::browser_client_secret(model, origin, expires_in, user, options)` returns a
  `gateway::BrowserSecret`. Call it from your server: it sends no `Idempotency-Key`, is retried
  on the same codes as every call, and is refused with `browser_credential_refused` when it
  carries an `Origin` header. A bad `origin` or `expires_in` (60 to 3600) is
  `invalid_request_body`. A NULL `origin` (C++ `std::nullopt`) sends none and mints a server's
  secret (Gemini Live from Node, key in the URL), taken only from requests with no `Origin`
  header; `gw_browser_secret_origin` then returns NULL (the C++ `BrowserSecret::origin`, a
  `std::optional<std::string>`, is unset).

## 2026.12.2

Adds symbols only: no existing signature or behavior changes, and the SONAME stays
`libqucelerate-ai-gateway.so.0`.

### Added

- Structured output (D-040): `gw_chat_request_set_response_format_json_schema` (`name`, an
  optional `description`, and `schema_json`, a JSON Schema object as text; `GW_E_CONFIG` when it
  is not a JSON object) sends `response_format` `{"type": "json_schema", "json_schema": {...}}`;
  `gw_chat_request_set_response_format_strict` sets its `strict`, and
  `gw_chat_request_set_response_format_text` asks for no constraint. Unset, no `response_format`
  is sent. The reply's JSON comes back as the message's ordinary text. `GW_HAS_STRUCTURED_OUTPUT`
  is defined by headers that declare them. Refusals are the problems `response_format_invalid`
  and `structured_output_unsupported` (422).
- `gateway.hpp`: `JsonSchemaFormat` (`name`, `schema_json`, `description`, `strict`) and
  `ChatRequest::response_format` (a new last member, so existing initializers keep compiling).

## 2026.12.1

- No changes to this client; it is released with the gateway under the same version.

## 2026.12.0

Adds symbols only: no existing signature or behavior changes, and the SONAME stays
`libqucelerate-ai-gateway.so.0`.

### Added

- Image input (D-036): a user message's content as text and image parts instead of a string.
  `gw_chat_request_add_text_part`, `gw_chat_request_add_text_part_n`,
  `gw_chat_request_add_image_url_part` (a base64 `data:` URL) and `gw_chat_request_add_image_part`
  (the image's bytes and media type, base64-encoded into a `data:` URL) append a part to the last
  message, which must be a user message; its string content, when not empty, becomes the first
  text part. `detail` is `auto`, `low`, `high` or NULL. A model alias whose deployments do not
  take images refuses the call with `images_unsupported`.
- `gateway.hpp`: `ContentPart` (`from_text`, `from_url`, `from_bytes`), `Message::parts` (a new
  last member, so existing initializers keep compiling) and `Message::user_parts`.
- Image generation (D-037), `POST /api/inference/v1/images/generations`: `gw_image_request_new`
  (model and prompt) with `gw_image_request_set_n`, `_set_size`, `_set_quality`,
  `_set_output_format` and `_set_user`; `gw_image_generations`, which sends an `Idempotency-Key`
  and retries as embeddings do; and `gw_image_response` with `gw_image_response_created`,
  `_model`, `_request_id`, `_count`, `_b64_json`, `_bytes` (the image decoded from base64; a body
  whose image is not base64 fails with `GW_E_DECODE`), `_revised_prompt`, `_usage` and `_free`.
  `GW_HAS_IMAGES` is defined by headers that declare them. Refusals are the problems
  `image_request_invalid` and `image_options_unsupported` (422).
- `GW_USAGE_IMAGES`: a new `gw_usage_counter` for `usage.images`, the images an image generation
  returned; unreported on every other call.
- `gateway.hpp`: `Client::image_generations`, `ImageRequest`, `ImageResponse` and `Image` (with
  `b64_json`, `revised_prompt` and the decoded `bytes`), and `Usage::images` (a new last member).
- Audio (D-038). `gw_chat_request_add_audio_part` appends a WAV or MP3 clip, base64-encoded, as an
  `input_audio` part of the last (user) message; an alias whose deployments do not all take audio
  refuses it with `audio_input_unsupported`.
- Transcription, `POST /api/inference/v1/audio/transcriptions`: `gw_transcription_request_new`
  (model and the clip's bytes, copied) with `gw_transcription_request_set_filename` (default
  `audio`), `_set_language`, `_set_prompt`, `_set_temperature` and `_set_user`;
  `gw_audio_transcriptions`, which sends the clip as multipart form data (a random boundary, the
  file name escaped as browsers do, the bytes as given, `response_format=json`), an
  `Idempotency-Key`, and the same form on a retry; and `gw_transcription_response` with
  `gw_transcription_response_text`, `_request_id`, `_usage` and `_free`.
- Speech, `POST /api/inference/v1/audio/speech`: `gw_speech_request_new` (model, input and voice)
  with `gw_speech_request_set_instructions`, `_set_speed`, `_set_response_format` and `_set_user`;
  `gw_audio_speech`; and `gw_speech_response` with `gw_speech_response_audio` (the body's bytes),
  `_content_type`, `_request_id`, `_usage` (read from the `X-Gateway-Usage-*` headers, NULL when
  none is sent) and `_free`. An error response is always a problem, never audio.
  `GW_HAS_AUDIO` is defined by headers that declare these calls. Refusals are the problems
  `audio_request_invalid` and `audio_options_unsupported` (422).
- `GW_USAGE_AUDIO_INPUT_TOKENS`, `GW_USAGE_AUDIO_OUTPUT_TOKENS`, `GW_USAGE_AUDIO_SECONDS` and
  `GW_USAGE_CHARACTERS`: new `gw_usage_counter` values for `usage.audio_input_tokens`,
  `audio_output_tokens`, `audio_seconds` and `characters`; unreported where not counted.
- `gateway.hpp`: `Client::audio_transcriptions` and `Client::audio_speech`, `TranscriptionRequest`,
  `TranscriptionResponse`, `SpeechRequest` and `SpeechResponse`; `ContentPart::from_audio` and
  `ContentPart::format` (a new last member), `Message::user_audio`; and `Usage::audio_input_tokens`,
  `audio_output_tokens`, `audio_seconds` and `characters` (new last members).
- Realtime voice (D-039): `gw_realtime_client_secret` mints a single-use client secret
  (`POST /api/inference/v1/realtime/client_secrets`; `expires_in` 0 and `user` NULL send
  neither) as a `gw_realtime_secret` with `gw_realtime_secret_value`, `_expires_at`, `_model`,
  `_request_id` and `_free` (which wipes the value). It sends no `Idempotency-Key` and is retried
  only as every call is, when the gateway refused it before doing anything. `gw_realtime_url`
  builds the session's WebSocket URL (`https` as `wss`, `http` as `ws`, the alias
  percent-encoded) and `gw_realtime_subprotocols` the `Sec-WebSocket-Protocol` value
  `realtime, gateway-client-secret.<secret>`; both return strings freed with the new
  `gw_string_free`. `GW_HAS_REALTIME` is defined by headers that declare them. The library does
  not speak WebSocket: the README shows a session with libwebsockets and Boost.Beast.
- `gateway.hpp`: `Client::realtime_client_secret`, `Client::realtime_url`,
  `Client::realtime_subprotocols` and `RealtimeSecret`.

## 2026.11.2

- No changes to this client; it is released with the gateway under the same version.

## 2026.11.1

- No changes to this client; it is released with the gateway under the same version.

## 2026.11.0

- Released with the gateway under its calendar version: one tag, `v2026.11.0`,
  releases every component, and every client carries the gateway's version. The API is
  that of 0.2.0; nothing was removed or changed.
- The SONAME stays `libqucelerate-ai-gateway.so.0`: its number is the ABI version, which
  changes only when the ABI breaks, not with the release. `GW_VERSION_MAJOR` is now the
  year (2026) and `GW_VERSION_MINOR` the month (11).
- The CMake package accepts any newer release for a requested version
  (`find_package(qucelerate-ai-gateway 2026.11)` finds 2027.1.0 too).

## 0.2.0

- Renamed for public release: the library is `libqucelerate-ai-gateway.so.0` (was
  `libgateway.so.0`), the pkg-config module `qucelerate-ai-gateway` (was `gateway`), and the
  CMake package `find_package(qucelerate-ai-gateway)` with the target
  `qucelerate::ai-gateway` (was `gateway::gateway`). Rebuild and relink against the new
  name; the headers stay `<gateway/gateway.h>` and `<gateway/gateway.hpp>`, and the C API
  is unchanged. The User-Agent is `qucelerate-ai-gateway-c/<version>`.

Apart from the rename, it adds symbols only: no existing signature or
behavior changes, so the SONAME's major version stays 0.

- Tool calling (D-032): `gw_chat_request_add_tool`, `gw_chat_request_set_tool_choice`,
  `gw_chat_request_set_tool_choice_function`, `gw_chat_request_set_parallel_tool_calls`,
  `gw_chat_request_add_tool_call`, `gw_chat_request_add_tool_result` and `gw_chat_request_add_tool_result_n`
  (a result of `length` bytes, NUL bytes kept, which the C++ wrapper uses); a response's calls through
  `gw_chat_response_choice_tool_call_count` and `gw_chat_response_choice_tool_call`. The C++ wrapper's
  `ChatRequest`, `Message` and `Choice` carry them too. New symbols only: the ABI stays compatible.
- Batches (OpenAI's Batch API shape): `gw_file_upload` (multipart, purpose
  `batch`, at most 64 MiB), `gw_batch_create` (with an Idempotency-Key),
  `gw_batch_retrieve`, `gw_batch_cancel`, `gw_batches_list` and
  `gw_file_download` (output and error files, at most 256 MiB), with the
  opaque `gw_file`, `gw_file_content`, `gw_batch_request`, `gw_batch` and
  `gw_batch_page` types and their accessors. `GW_HAS_BATCHES` marks
  headers that declare them.
- `gateway.hpp`: `Client::upload_file`, `file_content`, `create_batch`,
  `batch`, `cancel_batch` and `list_batches`, with `File`, `BatchRequest`,
  `Batch` and `BatchPage`.

## 0.1.0

The first release.

- `libgateway` (`libgateway.so.0`) is a C11 library with an ABI-stable,
  opaque `gw_*` API for chat, streaming chat and embeddings, on libcurl.
  Its JSON parser, yyjson 0.13.0, is vendored and hidden.
- Text accessors return the length, so content containing NUL bytes is not
  truncated. `_n` builders take explicit lengths.
- Errors carry the gateway's problem code, status, request id and `Retry-After`.
- `gateway.hpp` is a header-only C++17 wrapper with RAII types and exceptions.
- The library installs a CMake package (`find_package(gateway)`, target
  `gateway::gateway`) and a relocatable pkg-config file.
- Passes the 25 conformance cases. Tested with gcc, clang, ASan and UBSan.
