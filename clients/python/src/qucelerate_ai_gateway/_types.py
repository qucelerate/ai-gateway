"""Response and event types of the inference contract 1.0.0.

Parsing ignores fields this version does not know, as contract 1.x requires;
`to_dict()` gives the wire form of the fields it does know.
"""

from __future__ import annotations

import base64
import dataclasses
from dataclasses import dataclass, field
from typing import Any, ClassVar, Dict, List, Literal, Mapping, Optional, Union


def _wire(value: Any) -> Any:
    if dataclasses.is_dataclass(value) and not isinstance(value, type):
        return value.to_dict()
    if isinstance(value, list):
        return [_wire(item) for item in value]
    return value


class _Wire:
    _skip: ClassVar[frozenset] = frozenset()

    def to_dict(self) -> Dict[str, Any]:
        return {
            item.name: _wire(getattr(self, item.name))
            for item in dataclasses.fields(self)  # type: ignore[arg-type]
            if item.name not in self._skip
        }


@dataclass
class ToolCall(_Wire):
    """A call the model made to one of the request's tools. Send it back
    unchanged in the assistant message's ``tool_calls``, and answer it with a
    ``tool`` message whose ``tool_call_id`` is its ``id``. ``arguments`` is a
    JSON object, serialized, as the model wrote it: validate it before acting
    on it."""

    id: str
    name: str
    arguments: str

    def to_dict(self) -> Dict[str, Any]:
        return {"id": self.id, "type": "function",
                "function": {"name": self.name, "arguments": self.arguments}}

    @classmethod
    def from_dict(cls, data: Mapping[str, Any]) -> "ToolCall":
        function = data.get("function") or {}
        return cls(data["id"], function["name"], function.get("arguments") or "")


ToolCallLike = Union[ToolCall, Mapping[str, Any]]


@dataclass
class TextContentPart(_Wire):
    """Text in a user message's content parts (D-036). Text parts are joined
    with newlines."""

    text: str

    def to_dict(self) -> Dict[str, Any]:
        return {"type": "text", "text": self.text}


@dataclass
class ImageContentPart(_Wire):
    """An image in a user message's content parts (D-036). `url` is a base64
    ``data:`` URL (PNG, JPEG, GIF or WebP, at most 3.75 MB decoded and 8,000
    pixels a side, at most 20 per request); the gateway never fetches URLs.
    `detail` is ``"auto"``, ``"low"`` or ``"high"``, read by OpenAI-family
    providers only. Build one from bytes with `from_bytes`."""

    url: str
    detail: Optional[str] = None

    @classmethod
    def from_bytes(cls, data: bytes, media_type: str, detail: Optional[str] = None) -> "ImageContentPart":
        """An image from its bytes and media type (``image/png``,
        ``image/jpeg``, ``image/gif`` or ``image/webp``), as a base64
        ``data:`` URL."""
        return cls(image_data_url(data, media_type), detail)

    def to_dict(self) -> Dict[str, Any]:
        image_url: Dict[str, Any] = {"url": self.url}
        if self.detail is not None:
            image_url["detail"] = self.detail
        return {"type": "image_url", "image_url": image_url}


def image_data_url(data: bytes, media_type: str) -> str:
    """``data:<media_type>;base64,<data>``, the form an image part's URL takes."""
    return f"data:{media_type};base64,{base64.b64encode(data).decode('ascii')}"


@dataclass
class InputAudioContentPart(_Wire):
    """An audio clip in a user message's content parts (D-038). `data` is the
    clip in standard base64 (no ``data:`` prefix), `format` is ``"wav"`` or
    ``"mp3"`` and must match the clip's bytes; at most 25 MB decoded and 4
    clips per request. Build one from bytes with `from_bytes`. A model alias
    whose deployments do not take audio refuses it with
    ``audio_input_unsupported``."""

    data: str
    format: str

    @classmethod
    def from_bytes(cls, data: bytes, format: str) -> "InputAudioContentPart":
        """A clip from its bytes and format (``wav`` or ``mp3``), base64-encoded."""
        return cls(base64.b64encode(data).decode("ascii"), format)

    def to_dict(self) -> Dict[str, Any]:
        return {"type": "input_audio", "input_audio": {"data": self.data, "format": self.format}}


ContentPartLike = Union[TextContentPart, ImageContentPart, InputAudioContentPart, Mapping[str, Any]]


def content_wire(content: Any) -> Any:
    """A message's content in wire form: a string or None as is, a list of
    content parts as a list of part objects."""
    if isinstance(content, (list, tuple)):
        return [_wire(part) if dataclasses.is_dataclass(part) else dict(part) for part in content]
    return content


@dataclass
class Message(_Wire):
    """One message of the request. `role` is system, developer, user,
    assistant or tool. An assistant message that called tools carries its
    `tool_calls` (its `content` may then be None); a tool message answers one
    of them by `tool_call_id`. A user message's `content` may be a list of
    content parts, text, images and audio (`TextContentPart`,
    `ImageContentPart`, D-036; `InputAudioContentPart`, D-038), instead of a
    string."""

    role: str
    content: Optional[Union[str, List[ContentPartLike]]] = None
    tool_calls: Optional[List[ToolCallLike]] = None
    tool_call_id: Optional[str] = None

    def to_dict(self) -> Dict[str, Any]:
        wire: Dict[str, Any] = {"role": self.role, "content": content_wire(self.content)}
        if self.tool_calls:
            wire["tool_calls"] = [_wire(call) for call in self.tool_calls]
        elif self.content is None:
            raise ValueError("a message without tool_calls needs content")
        if self.tool_call_id is not None:
            wire["tool_call_id"] = self.tool_call_id
        return wire


@dataclass
class Tool(_Wire):
    """A function the model may call. `parameters` is a JSON Schema whose
    ``type`` is ``object``; None sends none (the gateway takes an empty
    object)."""

    name: str
    description: Optional[str] = None
    parameters: Optional[Dict[str, Any]] = None

    def to_dict(self) -> Dict[str, Any]:
        function: Dict[str, Any] = {"name": self.name}
        if self.description is not None:
            function["description"] = self.description
        if self.parameters is not None:
            function["parameters"] = self.parameters
        return {"type": "function", "function": function}


ToolLike = Union[Tool, Mapping[str, Any]]


@dataclass
class JsonSchemaFormat(_Wire):
    """Structured output (D-040): the reply's text is JSON matching `schema`,
    sent as ``response_format`` ``{"type": "json_schema", "json_schema": ...}``.
    `name` is 1 to 64 of ``A-Z a-z 0-9 _ -``; `schema` is a JSON Schema whose
    ``type`` is ``object``. A bad format is refused (``response_format_invalid``),
    and a model alias whose route does not take structured output refuses the
    request (``structured_output_unsupported``). The answer comes back as the
    message's ordinary text."""

    name: str
    schema: Dict[str, Any]
    description: Optional[str] = None
    strict: Optional[bool] = None

    def to_dict(self) -> Dict[str, Any]:
        json_schema: Dict[str, Any] = {"name": self.name}
        if self.description is not None:
            json_schema["description"] = self.description
        json_schema["schema"] = self.schema
        if self.strict is not None:
            json_schema["strict"] = self.strict
        return {"type": "json_schema", "json_schema": json_schema}


#: A `JsonSchemaFormat`, or the wire dict itself (``{"type": "text"}`` asks
#: for no constraint).
ResponseFormatLike = Union[JsonSchemaFormat, Mapping[str, Any]]
#: How hard a reasoning model thinks before it answers (D-041), sent as
#: ``reasoning_effort``. A model alias whose route does not take the level
#: refuses the request (``reasoning_effort_unsupported``); anything else is
#: ``reasoning_effort_invalid``.
ReasoningEffort = Literal["none", "minimal", "low", "medium", "high", "xhigh", "max"]
#: ``"auto"``, ``"none"``, ``"required"``, or ``{"type": "function",
#: "function": {"name": ...}}`` to make the model call that tool.
ToolChoice = Union[str, Mapping[str, Any]]
MessageLike = Union[Message, Mapping[str, Any]]


@dataclass
class Usage(_Wire):
    """Token usage. A counter the provider did not report is None, never 0.

    `reasoning_tokens` is counted apart from `output_tokens`; None means the
    provider does not report reasoning, which is then inside `output_tokens`.
    `quality` is exact, estimated or unknown; `completeness` is complete,
    partial or unavailable. `images` is the images returned, on image
    generation only (D-037); None, and absent from `to_dict()`, elsewhere.

    Audio (D-038), each None and absent from `to_dict()` where not counted:
    `audio_input_tokens` and `audio_output_tokens` are the part of
    `input_tokens` and `output_tokens` that was audio; `audio_seconds` is the
    seconds of audio a transcription heard, rounded up; `characters` is the
    characters of input a speech call spoke. A speech call's usage comes from
    response headers, so its `quality` or `completeness` is None when the
    gateway did not send that header.
    """

    input_tokens: Optional[int]
    output_tokens: Optional[int]
    cached_input_tokens: Optional[int]
    reasoning_tokens: Optional[int]
    other_tokens: Optional[int]
    quality: Optional[str]
    completeness: Optional[str]
    images: Optional[int] = None
    audio_input_tokens: Optional[int] = None
    audio_output_tokens: Optional[int] = None
    audio_seconds: Optional[int] = None
    characters: Optional[int] = None

    _OPTIONAL: ClassVar[tuple] = ("images", "audio_input_tokens", "audio_output_tokens", "audio_seconds", "characters")

    @classmethod
    def from_dict(cls, data: Mapping[str, Any]) -> "Usage":
        return cls(
            input_tokens=data.get("input_tokens"),
            output_tokens=data.get("output_tokens"),
            cached_input_tokens=data.get("cached_input_tokens"),
            reasoning_tokens=data.get("reasoning_tokens"),
            other_tokens=data.get("other_tokens"),
            quality=data["quality"],
            completeness=data["completeness"],
            images=data.get("images"),
            audio_input_tokens=data.get("audio_input_tokens"),
            audio_output_tokens=data.get("audio_output_tokens"),
            audio_seconds=data.get("audio_seconds"),
            characters=data.get("characters"),
        )

    def to_dict(self) -> Dict[str, Any]:
        wire = super().to_dict()
        for name in self._OPTIONAL:
            if wire[name] is None:
                del wire[name]
        return wire


def _usage(data: Any) -> Optional[Usage]:
    return None if data is None else Usage.from_dict(data)


@dataclass
class MessageResponse(_Wire):
    role: str
    #: Empty when the model returned only tool calls or a refusal.
    content: str
    name: Optional[str] = None
    tool_call_id: Optional[str] = None
    #: The calls the model made; empty when it made none (`finish_reason`
    #: is then not ``tool_calls``).
    tool_calls: List[ToolCall] = field(default_factory=list)

    @classmethod
    def from_dict(cls, data: Mapping[str, Any]) -> "MessageResponse":
        return cls(data["role"], data.get("content") or "", data.get("name"), data.get("tool_call_id"),
                   [ToolCall.from_dict(call) for call in data.get("tool_calls") or []])

    def to_message(self) -> Message:
        """This response as the assistant message that continues the
        conversation, its tool calls included."""
        return Message("assistant", self.content if self.content or not self.tool_calls else None,
                       list(self.tool_calls) or None)


@dataclass
class Choice(_Wire):
    index: int
    message: MessageResponse
    #: An open string (stop, length, tool_calls, ...): handle values you do not know.
    finish_reason: Optional[str]
    tool_calls: List[Dict[str, Any]] = field(default_factory=list)
    refusal: Optional[str] = None
    safety: List[Dict[str, Any]] = field(default_factory=list)
    annotations: List[Dict[str, Any]] = field(default_factory=list)

    @classmethod
    def from_dict(cls, data: Mapping[str, Any]) -> "Choice":
        return cls(
            index=data["index"],
            message=MessageResponse.from_dict(data["message"]),
            finish_reason=data.get("finish_reason"),
            tool_calls=list(data.get("tool_calls") or []),
            refusal=data.get("refusal"),
            safety=list(data.get("safety") or []),
            annotations=list(data.get("annotations") or []),
        )


@dataclass
class ChatResponse(_Wire):
    id: str
    model: str
    choices: List[Choice]
    usage: Optional[Usage]
    #: The X-Request-Id response header: quote it when reporting a problem.
    request_id: Optional[str] = None

    @classmethod
    def from_dict(cls, data: Mapping[str, Any], request_id: Optional[str] = None) -> "ChatResponse":
        return cls(
            id=data["id"],
            model=data["model"],
            choices=[Choice.from_dict(choice) for choice in data["choices"]],
            usage=_usage(data.get("usage")),
            request_id=request_id,
        )

    @property
    def content(self) -> Optional[str]:
        """The first choice's message content, the usual answer."""
        return self.choices[0].message.content if self.choices else None


@dataclass
class Embedding(_Wire):
    object: str
    index: int
    embedding: List[float]


@dataclass
class EmbeddingResponse(_Wire):
    object: str
    model: str
    data: List[Embedding]
    usage: Optional[Usage]
    request_id: Optional[str] = None

    @classmethod
    def from_dict(cls, data: Mapping[str, Any], request_id: Optional[str] = None) -> "EmbeddingResponse":
        return cls(
            object=data["object"],
            model=data["model"],
            data=[Embedding(item["object"], item["index"], list(item["embedding"])) for item in data["data"]],
            usage=_usage(data.get("usage")),
            request_id=request_id,
        )

    @property
    def vectors(self) -> List[List[float]]:
        """The vectors in input order."""
        return [item.embedding for item in sorted(self.data, key=lambda item: item.index)]


@dataclass
class GeneratedImage(_Wire):
    """One generated image. `b64_json` is the image in standard base64 (PNG
    unless the request asked for another `output_format`); `bytes()` decodes
    it. `revised_prompt` is the prompt the model drew from where it rewrote
    the request's (DALL·E 3), else None."""

    b64_json: str
    revised_prompt: Optional[str] = None

    @classmethod
    def from_dict(cls, data: Mapping[str, Any]) -> "GeneratedImage":
        b64_json, revised_prompt = data["b64_json"], data.get("revised_prompt")
        if not isinstance(b64_json, str) or not isinstance(revised_prompt, (str, type(None))):
            raise TypeError("b64_json and revised_prompt are strings")
        return cls(b64_json, revised_prompt)

    def bytes(self) -> bytes:
        """The image's bytes, decoded from `b64_json`. Raises
        ``binascii.Error`` (a ``ValueError``) when it is not valid base64."""
        return base64.b64decode(self.b64_json, validate=True)

    def to_dict(self) -> Dict[str, Any]:
        wire: Dict[str, Any] = {"b64_json": self.b64_json}
        if self.revised_prompt is not None:
            wire["revised_prompt"] = self.revised_prompt
        return wire


@dataclass
class ImageGenerationResponse(_Wire):
    """Images generated from a prompt (D-037), base64 only, never URLs.
    `created` is when they were made, in Unix seconds. `usage.images` is the
    images returned."""

    created: int
    model: str
    data: List[GeneratedImage]
    usage: Optional[Usage]
    request_id: Optional[str] = None

    @classmethod
    def from_dict(cls, data: Mapping[str, Any], request_id: Optional[str] = None) -> "ImageGenerationResponse":
        return cls(
            created=data["created"],
            model=data["model"],
            data=[GeneratedImage.from_dict(item) for item in data["data"]],
            usage=_usage(data.get("usage")),
            request_id=request_id,
        )

    @property
    def images(self) -> List[bytes]:
        """Every image's decoded bytes, in response order."""
        return [item.bytes() for item in self.data]


@dataclass
class TranscriptionResponse(_Wire):
    """A transcript (D-038). `usage.audio_seconds` is the seconds of audio
    heard (a model priced by the minute); a model priced by tokens reports
    `input_tokens`, `output_tokens` and `audio_input_tokens` instead."""

    text: str
    usage: Optional[Usage]
    request_id: Optional[str] = None

    @classmethod
    def from_dict(cls, data: Mapping[str, Any], request_id: Optional[str] = None) -> "TranscriptionResponse":
        text = data["text"]
        if not isinstance(text, str):
            raise TypeError("text is a string")
        return cls(text=text, usage=_usage(data.get("usage")), request_id=request_id)


@dataclass
class SpeechResponse(_Wire):
    """Speech (D-038): `audio` is the body's bytes as the gateway sent them,
    in the requested `response_format`; `content_type` is the response's
    Content-Type (``audio/mpeg``, ``audio/ogg`` for opus, ``audio/aac``,
    ``audio/flac``, ``audio/wav`` or ``audio/pcm``). `usage` is read from the
    ``X-Gateway-Usage-*`` response headers: None when none was sent, else a
    `Usage` with only the sent counts set (`characters`, or `input_tokens`,
    `output_tokens` and `audio_output_tokens`). `to_dict()` gives `audio` as
    base64."""

    audio: bytes
    content_type: Optional[str]
    usage: Optional[Usage]
    request_id: Optional[str] = None

    def to_dict(self) -> Dict[str, Any]:
        return {
            "request_id": self.request_id,
            "content_type": self.content_type,
            "audio": base64.b64encode(self.audio).decode("ascii"),
            "usage": None if self.usage is None else self.usage.to_dict(),
        }


@dataclass
class RealtimeClientSecret(_Wire):
    """A single-use secret that opens one realtime session (D-039), from
    `Client.realtime_client_secret`. Hand `value` to the browser, which offers
    `realtime_subprotocols(value)` when it opens the socket. `expires_at` is
    when it expires unused, in Unix seconds; `model` the alias it is bound
    to. Its repr never shows the secret."""

    value: str = field(repr=False)
    expires_at: int
    model: str
    request_id: Optional[str] = None

    @classmethod
    def from_dict(cls, data: Mapping[str, Any], request_id: Optional[str] = None) -> "RealtimeClientSecret":
        value, expires_at, model = data["value"], data["expires_at"], data["model"]
        if not isinstance(value, str) or not isinstance(model, str):
            raise TypeError("value and model must be strings")
        if not isinstance(expires_at, int) or isinstance(expires_at, bool):
            raise TypeError("expires_at must be an integer")
        return cls(value=value, expires_at=expires_at, model=model, request_id=request_id)


@dataclass
class BrowserClientSecret(_Wire):
    """A secret a web page sends as its key (D-042), from
    `Client.browser_client_secret`. The page uses `value` as its API key with
    Google's Gen AI SDK against the gateway's Gemini API endpoints, and may
    send it only from `origin` and only for the alias `model`, until
    `expires_at` (Unix seconds). `origin` is None for a server's secret,
    which the gateway takes only from requests with no ``Origin`` header.
    Its repr never shows the secret."""

    value: str = field(repr=False)
    expires_at: int
    model: str
    origin: Optional[str]
    request_id: Optional[str] = None

    @classmethod
    def from_dict(cls, data: Mapping[str, Any], request_id: Optional[str] = None) -> "BrowserClientSecret":
        value, expires_at, model = data["value"], data["expires_at"], data["model"]
        origin = data["origin"]
        if not isinstance(value, str) or not isinstance(model, str):
            raise TypeError("value and model must be strings")
        if origin is not None and not isinstance(origin, str):
            raise TypeError("origin must be a string or null")
        if not isinstance(expires_at, int) or isinstance(expires_at, bool):
            raise TypeError("expires_at must be an integer")
        return cls(value=value, expires_at=expires_at, model=model, origin=origin, request_id=request_id)


class StreamEvent(_Wire):
    """Base of the events a chat stream yields. `event` is the SSE event name."""

    event: ClassVar[str]
    _skip = frozenset({"event"})


@dataclass
class ResponseStarted(StreamEvent):
    event: ClassVar[str] = "response.started"
    model: str = ""


@dataclass
class ChoiceDelta(StreamEvent):
    event: ClassVar[str] = "choice.delta"
    choice_index: int = 0
    content_delta: Optional[str] = None
    refusal_delta: Optional[str] = None
    annotations: List[Dict[str, Any]] = field(default_factory=list)


@dataclass
class ToolCallDelta(StreamEvent):
    """Part of a tool call; `id` and `name` arrive in its first delta only."""

    event: ClassVar[str] = "tool_call.delta"
    choice_index: int = 0
    tool_call_index: int = 0
    id: Optional[str] = None
    name: Optional[str] = None
    arguments_delta: str = ""


@dataclass
class ChoiceFinished(StreamEvent):
    event: ClassVar[str] = "choice.finished"
    choice_index: int = 0
    finish_reason: str = ""


@dataclass
class SafetyAnnotation(StreamEvent):
    event: ClassVar[str] = "safety.annotation"
    choice_index: int = 0
    category: str = ""
    blocked: bool = False


@dataclass
class UsageReport(StreamEvent):
    """The `usage` event."""

    event: ClassVar[str] = "usage"
    usage: Optional[Usage] = None

    def to_dict(self) -> Dict[str, Any]:
        return self.usage.to_dict() if self.usage else {}


@dataclass
class ResponseCompleted(StreamEvent):
    """The last event of a successful stream."""

    event: ClassVar[str] = "response.completed"
    model: str = ""
    usage: Optional[Usage] = None


def _fields(cls: type, data: Mapping[str, Any]) -> Dict[str, Any]:
    names = {item.name for item in dataclasses.fields(cls)}
    return {key: value for key, value in data.items() if key in names}


#: The stream events contract 1.0.0 defines, besides the terminal error.
KNOWN_EVENTS = frozenset(
    {"response.started", "choice.delta", "tool_call.delta", "choice.finished", "safety.annotation", "usage", "response.completed"}
)


def decode_event(name: str, data: Mapping[str, Any]) -> Optional[StreamEvent]:
    """The typed event, or None for an event this version does not know."""
    if name == "usage":
        return UsageReport(Usage.from_dict(data))
    if name == "response.completed":
        return ResponseCompleted(model=data["model"], usage=_usage(data.get("usage")))
    for cls in (ResponseStarted, ChoiceDelta, ToolCallDelta, ChoiceFinished, SafetyAnnotation):
        if cls.event == name:
            return cls(**_fields(cls, data))
    return None


@dataclass
class FileObject(_Wire):
    """An uploaded batch input file, or a batch's output or error file."""

    id: str
    bytes: int
    filename: str
    purpose: str
    created_at: int
    request_id: Optional[str] = None

    _skip: ClassVar[frozenset] = frozenset({"request_id"})

    @classmethod
    def from_dict(cls, data: Mapping[str, Any], request_id: Optional[str] = None) -> "FileObject":
        return cls(
            id=data["id"],
            bytes=data["bytes"],
            filename=data["filename"],
            purpose=data["purpose"],
            created_at=data["created_at"],
            request_id=request_id,
        )


@dataclass
class BatchCounts(_Wire):
    total: int
    completed: int
    failed: int


@dataclass
class Batch(_Wire):
    """A batch: OpenAI's batch object. `status` is an open string
    (validating, in_progress, finalizing, completed, failed, expired,
    cancelling, cancelled). `gateway` is the gateway's own account, on a
    single-batch read: each job's `mode` (native or emulated) and
    `price_source` (batch or on_demand), and `cost` per currency."""

    id: str
    status: str
    endpoint: str
    input_file_id: str
    output_file_id: Optional[str]
    error_file_id: Optional[str]
    created_at: int
    expires_at: int
    request_counts: BatchCounts
    metadata: Dict[str, str]
    gateway: Optional[Dict[str, Any]] = None
    request_id: Optional[str] = None

    _skip: ClassVar[frozenset] = frozenset({"request_id"})

    @classmethod
    def from_dict(cls, data: Mapping[str, Any], request_id: Optional[str] = None) -> "Batch":
        counts = data["request_counts"]
        return cls(
            id=data["id"],
            status=data["status"],
            endpoint=data["endpoint"],
            input_file_id=data["input_file_id"],
            output_file_id=data.get("output_file_id"),
            error_file_id=data.get("error_file_id"),
            created_at=data["created_at"],
            expires_at=data["expires_at"],
            request_counts=BatchCounts(counts["total"], counts["completed"], counts["failed"]),
            metadata=dict(data.get("metadata") or {}),
            gateway=data.get("gateway"),
            request_id=request_id,
        )

    @property
    def done(self) -> bool:
        """Whether the batch has ended: its output and error files are final."""
        return self.status in ("completed", "failed", "expired", "cancelled")


@dataclass
class BatchList(_Wire):
    data: List[Batch]
    has_more: bool
    request_id: Optional[str] = None

    _skip: ClassVar[frozenset] = frozenset({"request_id"})

    @classmethod
    def from_dict(cls, data: Mapping[str, Any], request_id: Optional[str] = None) -> "BatchList":
        return cls(
            data=[Batch.from_dict(item) for item in data["data"]],
            has_more=bool(data.get("has_more")),
            request_id=request_id,
        )
