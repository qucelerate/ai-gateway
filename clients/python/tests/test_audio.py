"""Audio (D-038): transcription forms, speech bytes and usage headers, and the
input_audio content part, sync and async."""

import asyncio
import io
import json
import re

import httpx
import pytest

from qucelerate_ai_gateway import (
    AsyncClient, Client, ConfigError, DecodeError, InputAudioContentPart, Message, ProblemError, SpeechResponse,
    TranscriptionResponse, Usage,
)
from qucelerate_ai_gateway._base import chat_body, form_number, speech_usage
from qucelerate_ai_gateway._client import _decode

#: Bytes a text codec or a trimming step would damage: NUL, CR LF, a lone
#: high byte, "--" and trailing whitespace.
CLIP = b"RIFF\x00\x01\r\n--\xff\xfe\r\n\r\n \t"
TRANSCRIPT = {"text": "Hello.", "usage": {"input_tokens": None, "output_tokens": None, "audio_seconds": 3,
                                          "quality": "exact", "completeness": "complete"}}
PROBLEM = {"code": "audio_options_unsupported", "status": 422, "title": "Audio options unsupported"}


def handler(seen, status=200, body=None, headers=None):
    def handle(request: httpx.Request) -> httpx.Response:
        seen.append(request)
        sent = {"x-request-id": "req-audio", **(headers or {})}
        if status >= 400:
            sent["content-type"] = "application/problem+json"
            return httpx.Response(status, headers=sent, json=PROBLEM)
        if isinstance(body, bytes):
            return httpx.Response(status, headers=sent, content=body)
        return httpx.Response(status, headers=sent, json=TRANSCRIPT if body is None else body)
    return handle


def client_for(seen, **kwargs) -> Client:
    return Client("http://gw", "gw_key", http_client=httpx.Client(transport=httpx.MockTransport(handler(seen, **kwargs))),
                  _sleep=lambda _: None)


def form(request: httpx.Request):
    """The boundary and the parts of a request's form, as (headers, content)."""
    match = re.fullmatch(r"multipart/form-data; boundary=(----gateway-[0-9a-f]{32})", request.headers["content-type"])
    assert match
    boundary = match.group(1).encode()
    body = request.content
    assert body.endswith(b"--" + boundary + b"--\r\n")
    parts = []
    for chunk in body[: -len(boundary) - 6].split(b"--" + boundary)[1:]:
        head, _, content = chunk[2:-2].partition(b"\r\n\r\n")
        parts.append((head.decode(), content))
    return boundary, parts


def test_transcription_sends_the_clip_as_is_in_a_form():
    seen = []
    response = client_for(seen).audio_transcriptions("transcribe-default", CLIP)
    assert response == TranscriptionResponse("Hello.", Usage.from_dict(TRANSCRIPT["usage"]), "req-audio")
    assert response.usage is not None and response.usage.audio_seconds == 3
    assert response.to_dict()["usage"] == TRANSCRIPT["usage"] | {"cached_input_tokens": None,
                                                                 "reasoning_tokens": None, "other_tokens": None}
    request = seen[-1]
    assert request.url.path == "/api/inference/v1/audio/transcriptions" and request.headers["idempotency-key"]
    _, parts = form(request)
    assert parts == [
        ('Content-Disposition: form-data; name="model"', b"transcribe-default"),
        ('Content-Disposition: form-data; name="response_format"', b"json"),
        ('Content-Disposition: form-data; name="file"; filename="audio"\r\nContent-Type: application/octet-stream', CLIP),
    ]


def test_transcription_options_and_filename_escaping():
    seen = []
    client_for(seen).audio_transcriptions(
        "transcribe-default", bytearray(CLIP), filename='a "b"\r\nc é.wav', language="en", prompt="Qucelerate\r\n",
        temperature=0.5, user="u-1", idempotency_key="k-1", request_id="r-1")
    request = seen[-1]
    assert request.headers["idempotency-key"] == "k-1" and request.headers["x-request-id"] == "r-1"
    _, parts = form(request)
    fields = {head: content for head, content in parts}
    assert fields['Content-Disposition: form-data; name="prompt"'] == b"Qucelerate\r\n"
    assert fields['Content-Disposition: form-data; name="temperature"'] == b"0.5"
    assert fields['Content-Disposition: form-data; name="language"'] == b"en"
    assert fields['Content-Disposition: form-data; name="user"'] == b"u-1"
    head = 'Content-Disposition: form-data; name="file"; filename="a %22b%22%0D%0Ac é.wav"\r\n' \
           'Content-Type: application/octet-stream'
    assert fields[head] == CLIP


def test_the_boundary_is_random_and_never_in_the_clip(monkeypatch):
    seen = []
    client = client_for(seen)
    client.audio_transcriptions("m", CLIP)
    client.audio_transcriptions("m", CLIP)
    assert form(seen[0])[0] != form(seen[1])[0]

    tokens = iter(["0" * 32, "1" * 32])
    monkeypatch.setattr("qucelerate_ai_gateway._base.secrets.token_hex", lambda _: next(tokens))
    clip = b"x----gateway-" + b"0" * 32 + b"x"
    client.audio_transcriptions("m", clip)
    boundary, parts = form(seen[-1])
    assert boundary == b"----gateway-" + b"1" * 32 and parts[-1][1] == clip


def test_transcription_reads_paths_and_file_objects(tmp_path):
    seen = []
    client = client_for(seen)
    path = tmp_path / "memo.wav"
    path.write_bytes(CLIP)
    for file, name in ((path, "memo.wav"), (str(path), "memo.wav"), (io.BytesIO(CLIP), "audio")):
        client.audio_transcriptions("m", file)
        assert form(seen[-1])[1][-1] == (
            f'Content-Disposition: form-data; name="file"; filename="{name}"\r\n'
            "Content-Type: application/octet-stream", CLIP)
    with path.open("rb") as handle:
        client.audio_transcriptions("m", handle, filename="other.wav")
    assert 'filename="other.wav"' in form(seen[-1])[1][-1][0]
    with pytest.raises(ConfigError):
        client.audio_transcriptions("m", io.StringIO("text"))


def test_a_retried_transcription_resends_the_same_form():
    attempts = []

    def handle(request: httpx.Request) -> httpx.Response:
        attempts.append(request)
        if len(attempts) == 1:
            return httpx.Response(429, headers={"content-type": "application/problem+json", "retry-after": "1"},
                                  json={"code": "rate_limit_exceeded", "status": 429})
        return httpx.Response(200, json=TRANSCRIPT)

    client = Client("http://gw", "gw_key", http_client=httpx.Client(transport=httpx.MockTransport(handle)),
                    _sleep=lambda _: None)
    assert client.audio_transcriptions("m", CLIP).text == "Hello."
    first, second = attempts
    assert first.content == second.content
    assert first.headers["content-type"] == second.headers["content-type"]
    assert first.headers["idempotency-key"] == second.headers["idempotency-key"]


def test_form_numbers_are_shortest_and_never_exponents():
    assert [form_number(value) for value in (0.5, 0, 1, 0.1, 1e-05, 0.25)] == ["0.5", "0", "1", "0.1", "0.00001", "0.25"]
    with pytest.raises(ConfigError):
        form_number(True)


@pytest.mark.parametrize("body", [{"usage": None}, {"text": 5, "usage": None}, {"text": "x", "usage": []}])
def test_a_malformed_transcript_is_a_decode_error(body):
    with pytest.raises(DecodeError):
        response = httpx.Response(200, json=body)
        _decode(TranscriptionResponse.from_dict, response, response.content)


def test_speech_returns_the_bytes_content_type_and_header_usage():
    seen = []
    headers = {"content-type": "audio/wav", "x-gateway-usage-input-tokens": "9",
               "x-gateway-usage-audio-output-tokens": "400", "x-gateway-usage-quality": "exact"}
    response = client_for(seen, body=CLIP, headers=headers).audio_speech(
        "speech-default", "Hello.", "alloy", instructions="Calm.", speed=1.5, response_format="wav", user="u-1")
    request = seen[-1]
    assert request.url.path == "/api/inference/v1/audio/speech" and request.headers["idempotency-key"]
    assert json.loads(request.content) == {"model": "speech-default", "input": "Hello.", "voice": "alloy",
                                           "instructions": "Calm.", "speed": 1.5, "response_format": "wav",
                                           "user": "u-1"}
    assert response.audio == CLIP and response.content_type == "audio/wav" and response.request_id == "req-audio"
    assert response.usage is not None
    assert response.usage.to_dict() == {"input_tokens": 9, "output_tokens": None, "cached_input_tokens": None,
                                        "reasoning_tokens": None, "other_tokens": None, "quality": "exact",
                                        "completeness": None, "audio_output_tokens": 400}
    assert response.to_dict()["audio"] == "UklGRgABDQotLf/+DQoNCiAJ"


def test_speech_without_usage_headers_has_no_usage():
    seen = []
    response = client_for(seen, body=b"ID3", headers={"content-type": "audio/mpeg"}).audio_speech("m", "Hi.", "alloy")
    assert json.loads(seen[-1].content) == {"model": "m", "input": "Hi.", "voice": "alloy"}
    assert response == SpeechResponse(b"ID3", "audio/mpeg", None, "req-audio")
    assert response.to_dict() == {"request_id": "req-audio", "content_type": "audio/mpeg", "audio": "SUQz", "usage": None}


def test_unparsable_usage_headers_count_as_absent():
    assert speech_usage(httpx.Headers({"x-gateway-usage-characters": "12x", "x-gateway-usage-input-tokens": "-1",
                                       "x-gateway-usage-quality": " "})) is None
    usage = speech_usage(httpx.Headers({"x-gateway-usage-characters": " 13 ", "x-gateway-usage-output-tokens": "1e3"}))
    assert usage is not None and usage.characters == 13 and usage.output_tokens is None and usage.quality is None


def test_a_speech_error_is_a_problem_not_audio():
    seen = []
    with pytest.raises(ProblemError) as caught:
        client_for(seen, status=422).audio_speech("speech-gemini", "Hi.", "Kore", speed=2.0)
    assert caught.value.code == "audio_options_unsupported" and len(seen) == 1


def test_async_matches_sync():
    async def run() -> None:
        seen = []
        transport = httpx.MockTransport(handler(seen))
        async with AsyncClient("http://gw", "gw_key", http_client=httpx.AsyncClient(transport=transport)) as client:
            response = await client.audio_transcriptions("m", CLIP, filename="clip.mp3", temperature=0.25)
            assert response.text == "Hello." and response.request_id == "req-audio"
        fields = dict(form(seen[-1])[1])
        assert fields['Content-Disposition: form-data; name="temperature"'] == b"0.25"

        transport = httpx.MockTransport(handler(seen, body=CLIP, headers={"content-type": "audio/ogg",
                                                                          "x-gateway-usage-characters": "3"}))
        async with AsyncClient("http://gw", "gw_key", http_client=httpx.AsyncClient(transport=transport)) as client:
            speech = await client.audio_speech("m", "Hi.", "alloy", response_format="opus")
        assert speech.audio == CLIP and speech.content_type == "audio/ogg"
        assert speech.usage is not None and speech.usage.characters == 3
    asyncio.run(run())


def test_input_audio_part():
    part = InputAudioContentPart.from_bytes(b"RIFF", "wav")
    assert part.to_dict() == {"type": "input_audio", "input_audio": {"data": "UklGRg==", "format": "wav"}}
    body = chat_body("chat-audio", [Message("user", [part])], None, None)
    assert body["messages"][0]["content"] == [part.to_dict()]


def test_audio_usage_fields_are_absent_elsewhere():
    usage = Usage.from_dict({"quality": "exact", "completeness": "complete", "audio_input_tokens": 192})
    wire = usage.to_dict()
    assert wire["audio_input_tokens"] == 192
    assert not {"audio_output_tokens", "audio_seconds", "characters", "images"} & wire.keys()
