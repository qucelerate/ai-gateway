"""What the sync and async clients share: request building, the retry rule,
and response decoding. Neither does I/O here."""

from __future__ import annotations

import dataclasses
import json
import os
import secrets
import uuid
from decimal import Decimal
from typing import IO, Any, Dict, Iterable, List, Mapping, Optional, Sequence, Tuple, Union
from urllib.parse import quote

import httpx

from . import __version__
from ._errors import ConfigError, GatewayError, DecodeError, HTTPError, ProblemError, ProtocolError, StreamError
from ._sse import MAX_EVENT_BYTES, OversizedEvent, SseParser
from ._types import (
    KNOWN_EVENTS, MessageLike, ReasoningEffort, ResponseFormatLike, StreamEvent, ToolChoice, ToolLike, Usage, content_wire, decode_event,
)

CHAT_PATH = "/api/inference/v1/chat/completions"
STREAM_PATH = "/api/inference/v1/chat/completions/stream"
EMBEDDINGS_PATH = "/api/inference/v1/embeddings"
IMAGES_PATH = "/api/inference/v1/images/generations"
TRANSCRIPTIONS_PATH = "/api/inference/v1/audio/transcriptions"
SPEECH_PATH = "/api/inference/v1/audio/speech"
MAX_WAIT_SECONDS = 60
MAX_KEY_CHARS = 255
MAX_REQUEST_ID_CHARS = 128
#: An error body is read only this far: enough for its problem.
MAX_ERROR_BODY_BYTES = 1 << 20
#: The default largest successful non-streaming body read.
DEFAULT_MAX_RESPONSE_BYTES = 64 << 20
DEFAULT_TIMEOUT = 120.0

#: Problem codes for which the gateway refused the request before reserving
#: anything, so the same Idempotency-Key is still unused and a retry is safe
#: (`retry: same_key` in clients/conformance/errors.json).
SAME_KEY_RETRY_CODES = frozenset({"rate_limit_exceeded", "concurrency_limit_exceeded", "provider_circuit_open"})


class Settings:
    def __init__(
        self,
        base_url: str,
        api_key: str,
        max_retries: int,
        timeout: Optional[float],
        max_response_bytes: int = DEFAULT_MAX_RESPONSE_BYTES,
    ) -> None:
        if not api_key or not api_key.strip():
            raise ConfigError("an API key is required")
        if max_retries < 0:
            raise ConfigError("max_retries must be 0 or more")
        if max_response_bytes < 1:
            raise ConfigError("max_response_bytes must be positive")
        self.max_response_bytes = max_response_bytes
        url = httpx.URL(base_url)
        if url.scheme not in ("http", "https") or not url.host:
            raise ConfigError(f"base URL must be http or https: {base_url!r}")
        self.base_url = base_url.rstrip("/")
        self.api_key = api_key
        self.max_retries = max_retries
        self.timeout = DEFAULT_TIMEOUT if timeout is None else timeout

    def __repr__(self) -> str:
        return f"Settings(base_url={self.base_url!r}, api_key='<redacted>', max_retries={self.max_retries})"


def user_agent() -> str:
    return f"qucelerate-ai-gateway-python/{__version__}"


def _message(message: MessageLike) -> Dict[str, Any]:
    if dataclasses.is_dataclass(message):
        return message.to_dict()  # type: ignore[union-attr]
    wire: Dict[str, Any] = {"role": message["role"], "content": content_wire(message.get("content"))}
    if message.get("tool_calls"):
        wire["tool_calls"] = [_tool_call(call) for call in message["tool_calls"]]
    if message.get("tool_call_id") is not None:
        wire["tool_call_id"] = message["tool_call_id"]
    return wire


def _tool_call(call: Any) -> Dict[str, Any]:
    return call.to_dict() if dataclasses.is_dataclass(call) else dict(call)


def _tool(tool: ToolLike) -> Dict[str, Any]:
    return tool.to_dict() if dataclasses.is_dataclass(tool) else dict(tool)  # type: ignore[union-attr]


def _response_format(response_format: ResponseFormatLike) -> Dict[str, Any]:
    if dataclasses.is_dataclass(response_format):
        return response_format.to_dict()  # type: ignore[union-attr]
    return dict(response_format)


def chat_body(
    model: str,
    messages: Sequence[MessageLike],
    temperature: Optional[float],
    max_tokens: Optional[int],
    tools: Optional[Sequence[ToolLike]] = None,
    tool_choice: Optional[ToolChoice] = None,
    parallel_tool_calls: Optional[bool] = None,
    response_format: Optional[ResponseFormatLike] = None,
    reasoning_effort: Optional[ReasoningEffort] = None,
) -> Dict[str, Any]:
    body: Dict[str, Any] = {"model": model, "messages": [_message(message) for message in messages]}
    if temperature is not None:
        body["temperature"] = temperature
    if max_tokens is not None:
        body["max_tokens"] = max_tokens
    if tools:
        body["tools"] = [_tool(tool) for tool in tools]
    if tool_choice is not None:
        body["tool_choice"] = tool_choice if isinstance(tool_choice, str) else dict(tool_choice)
    if parallel_tool_calls is not None:
        body["parallel_tool_calls"] = parallel_tool_calls
    if response_format is not None:
        body["response_format"] = _response_format(response_format)
    if reasoning_effort is not None:
        body["reasoning_effort"] = reasoning_effort
    return body


def embedding_body(model: str, input: Iterable[str]) -> Dict[str, Any]:
    if isinstance(input, str):
        raise ConfigError("input is a list of strings; wrap a single string in a list")
    return {"model": model, "input": list(input)}


def image_body(
    model: str,
    prompt: str,
    n: Optional[int],
    size: Optional[str],
    quality: Optional[str],
    output_format: Optional[str],
    user: Optional[str],
) -> Dict[str, Any]:
    """An image generation body; options left None are not sent, so the
    route's defaults apply. Bounds are checked by the gateway
    (``image_request_invalid``)."""
    body: Dict[str, Any] = {"model": model, "prompt": prompt}
    for name, value in (("n", n), ("size", size), ("quality", quality),
                        ("output_format", output_format), ("user", user)):
        if value is not None:
            body[name] = value
    return body


#: An audio clip: its bytes, a path to read them from, or a binary file
#: object (read to its end).
AudioFile = Union[bytes, bytearray, memoryview, str, "os.PathLike[str]", IO[bytes]]


class Form:
    """A multipart/form-data body, built once so every attempt sends it as is."""

    def __init__(self, content_type: str, content: bytes) -> None:
        self.content_type = content_type
        self.content = content


def read_audio(file: AudioFile, filename: Optional[str]) -> Tuple[bytes, str]:
    """The clip's bytes and the file name to send: `filename`, else the
    path's or file object's base name, else ``audio``."""
    if isinstance(file, (bytes, bytearray, memoryview)):
        return bytes(file), filename or "audio"
    if isinstance(file, (str, os.PathLike)):
        path = os.fspath(file)
        with open(path, "rb") as handle:
            data = handle.read()
        return data, filename or os.path.basename(path) or "audio"
    read = getattr(file, "read", None)
    if read is None:
        raise ConfigError("file must be bytes, a path, or a binary file object")
    data = read()
    if not isinstance(data, bytes):
        raise ConfigError("file must be opened in binary mode")
    name = getattr(file, "name", None)
    return data, filename or (os.path.basename(name) if isinstance(name, str) else "") or "audio"


def form_number(value: float) -> str:
    """A number in its shortest form, never in exponent notation: 0.5 as ``0.5``."""
    if isinstance(value, bool):
        raise ConfigError("temperature must be a number")
    if isinstance(value, int):
        return str(value)
    text = repr(float(value))
    if "e" in text or "E" in text:
        text = format(Decimal(text), "f")
    return text


def form_filename(name: str) -> str:
    """A file name escaped as the HTML standard's form encoding does."""
    return name.replace('"', "%22").replace("\r", "%0D").replace("\n", "%0A")


def transcription_form(
    model: str,
    data: bytes,
    filename: str,
    language: Optional[str],
    prompt: Optional[str],
    temperature: Optional[float],
    user: Optional[str],
) -> Form:
    """A transcription's form: the text fields given, ``response_format``
    ``json``, then the clip as is under a random boundary that occurs in
    none of them."""
    fields: List[Tuple[str, str]] = [("model", model)]
    for field_name, text in (("language", language), ("prompt", prompt), ("user", user)):
        if text is not None:
            fields.append((field_name, text))
    if temperature is not None:
        fields.append(("temperature", form_number(temperature)))
    fields.append(("response_format", "json"))
    encoded = [(name, value.encode("utf-8")) for name, value in fields]
    name_bytes = form_filename(filename).encode("utf-8")
    while True:
        boundary = "----gateway-" + secrets.token_hex(16)
        marker = boundary.encode("ascii")
        if marker not in data and marker not in name_bytes and all(marker not in value for _, value in encoded):
            break
    parts: List[bytes] = []
    for field_name, value in encoded:
        parts.append(b"--" + marker + b'\r\nContent-Disposition: form-data; name="' + field_name.encode("ascii")
                     + b'"\r\n\r\n' + value + b"\r\n")
    parts.append(b"--" + marker + b'\r\nContent-Disposition: form-data; name="file"; filename="' + name_bytes
                 + b'"\r\nContent-Type: application/octet-stream\r\n\r\n' + data + b"\r\n")
    parts.append(b"--" + marker + b"--\r\n")
    return Form(f"multipart/form-data; boundary={boundary}", b"".join(parts))


def speech_body(
    model: str,
    input: str,
    voice: str,
    instructions: Optional[str],
    speed: Optional[float],
    response_format: Optional[str],
    user: Optional[str],
) -> Dict[str, Any]:
    """A speech body; options left None are not sent. Bounds are checked by
    the gateway (``audio_request_invalid``)."""
    body: Dict[str, Any] = {"model": model, "input": input, "voice": voice}
    for name, value in (("instructions", instructions), ("speed", speed),
                        ("response_format", response_format), ("user", user)):
        if value is not None:
            body[name] = value
    return body


_USAGE_COUNT_HEADERS = (
    ("x-gateway-usage-input-tokens", "input_tokens"),
    ("x-gateway-usage-output-tokens", "output_tokens"),
    ("x-gateway-usage-audio-output-tokens", "audio_output_tokens"),
    ("x-gateway-usage-characters", "characters"),
)


def speech_usage(headers: httpx.Headers) -> Optional[Usage]:
    """A speech call's usage from its ``X-Gateway-Usage-*`` headers: None
    when none was sent; a header that does not parse counts as not sent."""
    counts: Dict[str, int] = {}
    for header, name in _USAGE_COUNT_HEADERS:
        raw = (headers.get(header) or "").strip()
        if raw.isascii() and raw.isdigit():
            counts[name] = int(raw)
    labels: Dict[str, str] = {}
    for header, name in (("x-gateway-usage-quality", "quality"), ("x-gateway-usage-completeness", "completeness")):
        raw = (headers.get(header) or "").strip()
        if raw:
            labels[name] = raw
    if not counts and not labels:
        return None
    return Usage(
        input_tokens=counts.get("input_tokens"),
        output_tokens=counts.get("output_tokens"),
        cached_input_tokens=None,
        reasoning_tokens=None,
        other_tokens=None,
        quality=labels.get("quality"),
        completeness=labels.get("completeness"),
        audio_output_tokens=counts.get("audio_output_tokens"),
        characters=counts.get("characters"),
    )


def prepare(
    settings: Settings,
    body: Union[Mapping[str, Any], Form],
    idempotency_key: Optional[str],
    request_id: Optional[str],
) -> Tuple[Dict[str, str], bytes]:
    """The headers and body every attempt of one call sends: JSON, or a
    `Form` as built."""
    if idempotency_key is None:
        idempotency_key = str(uuid.uuid4())
    elif not 1 <= len(idempotency_key) <= MAX_KEY_CHARS:
        raise ConfigError(f"an Idempotency-Key must be 1 to {MAX_KEY_CHARS} characters")
    headers = {
        "authorization": f"Bearer {settings.api_key}",
        "content-type": body.content_type if isinstance(body, Form) else "application/json",
        "idempotency-key": idempotency_key,
        "user-agent": user_agent(),
    }
    if request_id is not None:
        if len(request_id) > MAX_REQUEST_ID_CHARS:
            raise ConfigError(f"an X-Request-Id must be at most {MAX_REQUEST_ID_CHARS} characters")
        headers["x-request-id"] = request_id
    if isinstance(body, Form):
        return headers, body.content
    return headers, json.dumps(body, separators=(",", ":")).encode()


def error_from(status: int, headers: httpx.Headers, content: bytes) -> Exception:
    retry_after: Optional[int] = None
    raw = headers.get("retry-after")
    if raw is not None and raw.strip().isdigit():
        retry_after = int(raw.strip())
    if "json" in headers.get("content-type", ""):
        try:
            body = json.loads(content)
        except ValueError:
            body = None
        if isinstance(body, dict) and isinstance(body.get("code"), str):
            return ProblemError(status, body, retry_after)
    return HTTPError(status, headers.get("x-request-id"))


class BodyReader:
    """Collects at most `limit` bytes of a body; `exceeded` says it was longer."""

    def __init__(self, limit: int) -> None:
        self.limit = limit
        self.chunks: List[bytes] = []
        self.length = 0
        self.exceeded = False

    def add(self, chunk: bytes) -> bool:
        """Keep the chunk; False once the limit is passed, to stop reading."""
        if self.length + len(chunk) > self.limit:
            self.chunks.append(chunk[: self.limit - self.length])
            self.length = self.limit
            self.exceeded = True
            return False
        self.chunks.append(chunk)
        self.length += len(chunk)
        return True

    def content(self) -> bytes:
        return b"".join(self.chunks)


def oversized(limit: int) -> DecodeError:
    return DecodeError(f"the response body exceeded {limit} bytes")


def retry_wait(error: Exception, retries_done: int, max_retries: int) -> Optional[int]:
    """Seconds to wait before retrying with the same key, or None to raise."""
    if isinstance(error, ProblemError) and error.code in SAME_KEY_RETRY_CODES and retries_done < max_retries:
        return min(error.retry_after if error.retry_after is not None else 1, MAX_WAIT_SECONDS)
    return None


def decode_json(content: bytes) -> Any:
    try:
        return json.loads(content)
    except ValueError as error:
        raise DecodeError(f"response is not JSON: {error}") from error


class EventDecoder:
    """Turns SSE bytes into typed events; raises at the terminal error."""

    def __init__(self) -> None:
        self._parser = SseParser()
        self.done = False

    def feed(self, chunk: bytes) -> List[StreamEvent]:
        events: List[StreamEvent] = []
        raws: List[Tuple[str, str]] = []
        oversized = False
        try:
            self._parser.feed(chunk, raws)
        except OversizedEvent:
            oversized = True
        for name, data in raws:
            if self.done:
                break
            if name == "error":
                self.done = True
                raise _PendingStreamError(events, _stream_error(data))
            if name not in KNOWN_EVENTS:
                continue
            try:
                event = decode_event(name, json.loads(data))
            except (ValueError, KeyError, TypeError, AttributeError) as error:
                self.done = True
                raise _PendingStreamError(events, DecodeError(f"{name}: {error!r}")) from error
            if event is None:
                continue
            events.append(event)
            if event.event == "response.completed":
                self.done = True
        if oversized and not self.done:
            self.done = True
            raise _PendingStreamError(events, ProtocolError(f"a stream event exceeded {MAX_EVENT_BYTES} bytes"))
        return events

    def end(self) -> None:
        if not self.done:
            self.done = True
            raise ProtocolError("the stream closed before a terminal event")


def _stream_error(data: str) -> GatewayError:
    """The terminal error event's StreamError, or a DecodeError if malformed."""
    try:
        payload = json.loads(data)
        code, status = payload["code"], payload["status"]
        if not isinstance(code, str) or not isinstance(status, int) or isinstance(status, bool):
            raise TypeError("code must be a string and status an integer")
    except (ValueError, KeyError, TypeError) as error:
        return DecodeError(f"error event: {error!r}")
    return StreamError(code, status)


def stream_timeout(seconds: float) -> httpx.Timeout:
    """No limit between a stream's events, but finite limits to connect, send
    the request and wait for a pooled connection."""
    return httpx.Timeout(None, connect=min(seconds, 10.0), write=seconds, pool=seconds)


class _PendingStreamError(Exception):
    """Events decoded before an error in the same chunk, and the error."""

    def __init__(self, events: List[StreamEvent], error: Exception) -> None:
        self.events = events
        self.error = error


# Files and batches (D-021): OpenAI's Batch API shape.
FILES_PATH = "/api/inference/v1/files"
BATCHES_PATH = "/api/inference/v1/batches"
BATCH_ENDPOINTS = ("/v1/chat/completions", "/v1/embeddings")


def path_segment(value: str) -> str:
    """An id as one path segment: it can never name another path."""
    if not value or "/" in value or "?" in value or "#" in value or value in (".", ".."):
        raise ConfigError(f"not an id: {value!r}")
    return value


def plain_headers(settings: Settings, idempotency_key: Optional[str], request_id: Optional[str], *, write: bool) -> Dict[str, str]:
    """Headers of a files or batches call: a write that creates something
    carries an Idempotency-Key (generated unless given)."""
    headers = {"authorization": f"Bearer {settings.api_key}", "user-agent": user_agent()}
    if write:
        if idempotency_key is None:
            idempotency_key = str(uuid.uuid4())
        if not 1 <= len(idempotency_key) <= MAX_KEY_CHARS:
            raise ConfigError(f"an Idempotency-Key must be 1 to {MAX_KEY_CHARS} characters")
        headers["idempotency-key"] = idempotency_key
    if request_id is not None:
        if len(request_id) > MAX_REQUEST_ID_CHARS:
            raise ConfigError(f"an X-Request-Id must be at most {MAX_REQUEST_ID_CHARS} characters")
        headers["x-request-id"] = request_id
    return headers


def batch_body(input_file_id: str, endpoint: str, metadata: Optional[Mapping[str, str]]) -> Dict[str, Any]:
    if endpoint not in BATCH_ENDPOINTS:
        raise ConfigError(f"endpoint must be one of {', '.join(BATCH_ENDPOINTS)}")
    body: Dict[str, Any] = {"input_file_id": input_file_id, "endpoint": endpoint, "completion_window": "24h"}
    if metadata:
        body["metadata"] = dict(metadata)
    return body


# Realtime voice (D-039): the session is a WebSocket any library opens; the
# client mints secrets for browsers and builds the URL, headers and
# subprotocols.
REALTIME_PATH = "/api/inference/v1/realtime"
REALTIME_CLIENT_SECRETS_PATH = "/api/inference/v1/realtime/client_secrets"
#: The subprotocol every realtime session may offer.
REALTIME_SUBPROTOCOL = "realtime"
#: The prefix of the subprotocol that carries a client secret.
CLIENT_SECRET_SUBPROTOCOL_PREFIX = "gateway-client-secret."


def realtime_secret_body(model: str, expires_in: Optional[int], user: Optional[str]) -> Dict[str, Any]:
    """A client secret request; options left None are not sent. Bounds are
    checked by the gateway (``realtime_request_invalid``)."""
    body: Dict[str, Any] = {"model": model}
    if expires_in is not None:
        body["expires_in"] = expires_in
    if user is not None:
        body["user"] = user
    return body


def realtime_url(settings: Settings, model: str) -> str:
    """The session's WebSocket URL: https as wss, http as ws."""
    base = settings.base_url
    scheme, rest = base.split("://", 1)
    scheme = {"https": "wss", "http": "ws"}[scheme.lower()]
    return f"{scheme}://{rest}{REALTIME_PATH}?model={quote(model, safe='')}"


def realtime_headers(settings: Settings) -> Dict[str, str]:
    """The headers a server opens a session with: the key as a bearer."""
    return {"Authorization": f"Bearer {settings.api_key}"}


def realtime_subprotocols(secret: str) -> List[str]:
    """The WebSocket subprotocols that open a session with a client secret:
    ``realtime`` and ``gateway-client-secret.<secret>``."""
    return [REALTIME_SUBPROTOCOL, CLIENT_SECRET_SUBPROTOCOL_PREFIX + secret]


# Browser apps (D-042): the app's server mints a secret a web page sends as
# its key to call one model alias through the Gemini API's endpoints.
BROWSER_CLIENT_SECRETS_PATH = "/api/inference/v1/client_secrets"


def browser_secret_body(
    model: str, origin: Optional[str], expires_in: Optional[int], user: Optional[str]
) -> Dict[str, Any]:
    """A browser client secret request; options left None (`origin` too) are
    not sent. Bounds are checked by the gateway (``invalid_request_body``)."""
    body: Dict[str, Any] = {"model": model}
    if origin is not None:
        body["origin"] = origin
    if expires_in is not None:
        body["expires_in"] = expires_in
    if user is not None:
        body["user"] = user
    return body
