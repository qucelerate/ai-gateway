# Audio

The gateway turns speech into text at `/api/inference/v1/audio/transcriptions`, text into speech at `/api/inference/v1/audio/speech`, and lets chat models that listen take audio in a message. All three follow OpenAI's shapes. Transcription is served by OpenAI and Azure OpenAI (`whisper-1`, `gpt-4o-transcribe`, `gpt-4o-mini-transcribe`), Gemini's chat models and Amazon Transcribe; speech by OpenAI and Azure OpenAI (`tts-1`, `tts-1-hd`, `gpt-4o-mini-tts`), Gemini's speech models and Amazon Polly; audio in chat by OpenAI's audio models, Gemini and Amazon Nova 2 Omni.

## Transcription

Send the audio as a multipart form. FLAC, MP3, MP4 (M4A), Ogg, WAV and WebM files up to 25 MB are accepted; the gateway recognises the format from the file's bytes, not its name.

```sh
curl "$GATEWAY_BASE_URL/api/inference/v1/audio/transcriptions" \
  -H "Authorization: Bearer $GATEWAY_API_KEY" \
  -H "Idempotency-Key: 4f1b8e2a-6c3d-4e9f-a7b2-1d5c8e0f3a96" \
  -F "file=@meeting.mp3" \
  -F "model=transcribe-default" \
  -F "language=en"
```

The answer is `{"text": "...", "usage": {...}}`. Add `-F "response_format=text"` for the transcript alone, as plain text, or `-F "response_format=verbose_json"` to add the language, the clip's duration and, where the provider times them (Amazon Transcribe), segments with their start and end in seconds. Other fields: `prompt` (up to 4,096 characters, to guide spelling and style), `temperature` (0 to 1) and `user`.

Some providers take less:

- **Gemini** transcribes with its own chat models (not partner models or endpoints) and a fixed instruction of the gateway's; `language` and `prompt` are passed to it as context, never as instructions, and `temperature` as its generation temperature. It takes WAV, MP3, FLAC and Ogg clips up to 14 MB, not MP4 or WebM.
- **Amazon Transcribe** takes every format above, from half a second to an hour long, but neither `prompt` nor `temperature`. It transcribes English, Spanish, French, Italian, German, Japanese, Portuguese, Korean and Chinese (`zh`, `zh-TW`, `zh-HK`); a code with a region is taken as its language (`en-GB` as `en`). Without `language` it identifies the language itself, and `verbose_json` reports it. A clip whose file does not let the gateway measure its duration is refused, since Transcribe reports none and the gateway would otherwise charge a bound well above it.

Asking a deployment for what it does not take is refused with `422 audio_options_unsupported` before anything is charged.

## Speech

```sh
curl "$GATEWAY_BASE_URL/api/inference/v1/audio/speech" \
  -H "Authorization: Bearer $GATEWAY_API_KEY" \
  -H "Content-Type: application/json" \
  -H "Idempotency-Key: 8d2e6a1c-3b7f-4c5e-9a0d-6f1b2c8e4a73" \
  -d '{"model":"speech-default","input":"The build is green.","voice":"alloy"}' \
  --output speech.mp3
```

The body is the audio itself, in `response_format`: `mp3` (default), `opus`, `aac`, `flac`, `wav` or `pcm` (24 kHz 16-bit mono). `input` is up to 4,096 characters. OpenAI's models also take `speed` (0.25 to 4), and `gpt-4o-mini-tts` takes `instructions` on how to speak. Gemini's speech models return `wav` or `pcm` only and take neither `speed` nor `instructions` (say how to speak in `input`). Amazon Polly (`voice` is a Polly voice such as `Joanna` or `Matthew`) returns `mp3`, `opus`, `wav` or `pcm`, takes `speed` from 0.25 to 2 but not `instructions`, and up to 3,000 characters. Asking for what a deployment does not take is refused with `422 audio_options_unsupported` before anything is charged.

Because the body is audio, the usage comes in headers: `X-Gateway-Usage-Characters`, `X-Gateway-Usage-Input-Tokens`, `X-Gateway-Usage-Output-Tokens`, `X-Gateway-Usage-Audio-Output-Tokens`, `X-Gateway-Usage-Quality` and `X-Gateway-Usage-Completeness`, each left out when nothing was counted.

## Audio in chat

A user message can carry audio clips as `input_audio` parts, base64 WAV or MP3, up to 25 MB each and 4 a request:

```sh
curl "$GATEWAY_BASE_URL/api/inference/v1/chat/completions" \
  -H "Authorization: Bearer $GATEWAY_API_KEY" \
  -H "Content-Type: application/json" \
  -H "Idempotency-Key: 2c7e9b4d-5a1f-4e8c-b3d6-0f9a2e7c1b58" \
  -d '{"model":"audio-chat","messages":[{"role":"user","content":[{"type":"text","text":"What does the caller ask for?"},{"type":"input_audio","input_audio":{"data":"UklGRiQAAABXQVZFZm10IBAAAAABAAEAgD4AAAB9AAACABAAZGF0YQAAAAA=","format":"wav"}}]}]}'
```

`data` is the clip's bytes, base64 (here, an empty WAV; a real request carries a recording).

Only a model name whose every deployment is set to take audio accepts it; others refuse the request with `422 audio_input_unsupported`. A clip that is not the format named, or cannot be read, is refused with `422 chat_content_invalid`. Anthropic models do not take audio; on Bedrock, Amazon Nova 2 Omni does.

## What it costs

Audio models are priced per deployment in the catalog:

- **Transcription per second** (Whisper, Amazon Transcribe). The gateway reads the clip's duration from the file (exactly for WAV, MP3, FLAC and Ogg, and for MP4 AAC and WebM Opus by counting their frames; for other codecs, or where it cannot read them, it bounds the duration by the file's size at 16 kbit/s), holds that many seconds, and charges the seconds the provider reports or, where it reports none, the seconds it measured.
- **Speech per character** (`tts-1`, `tts-1-hd`, Amazon Polly). The gateway holds the characters of `input` and charges those the provider reports (Polly's, which leave out SSML tags) or else those it counted.
- **By tokens** (`gpt-4o-transcribe`, `gpt-4o-mini-tts`, Gemini, audio in chat). A Gemini transcription also holds the tokens of the gateway's instruction. Audio tokens can have their own price; where they have none they are charged as text tokens. The gateway holds 64 tokens for each second of audio heard, twice what any provider counts (Gemini counts 32 a second, OpenAI about 10); a transcript at 32 tokens a second of audio plus 256; and speech at 16 audio tokens a character plus 256, each held in full. It charges the tokens the provider reports.

`usage` reports `audio_input_tokens`, `audio_output_tokens`, `audio_seconds` and `characters` where they were counted. Traces keep each clip's format, size, duration and SHA-256, the transcript and the text spoken, never the audio.

Problems specific to audio: `audio_request_invalid` (a form or body outside the bounds; the `detail` says which), `audio_options_unsupported` and `audio_input_unsupported`. See [Errors](/quickstarts/errors.md).
