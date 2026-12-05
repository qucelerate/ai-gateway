from __future__ import annotations

import time
from collections import deque
from typing import Any, Callable, Deque, Dict, Iterable, Iterator, List, Mapping, Optional, Sequence, Tuple, Union

import httpx

from . import _base
from ._errors import DecodeError, TransportError
from ._types import (
    Batch, BatchList, BrowserClientSecret, ChatResponse, EmbeddingResponse, FileObject, ImageGenerationResponse,
    MessageLike, ReasoningEffort, RealtimeClientSecret, ResponseFormatLike, SpeechResponse, StreamEvent, ToolChoice,
    ToolLike, TranscriptionResponse,
)


class Client:
    """A synchronous client for the Gateway inference API.

    Use it as a context manager, or call `close()`, to release its connections.
    """

    def __init__(
        self,
        base_url: str,
        api_key: str,
        *,
        max_retries: int = 2,
        timeout: Optional[float] = None,
        http_client: Optional[httpx.Client] = None,
        max_response_bytes: int = _base.DEFAULT_MAX_RESPONSE_BYTES,
        _sleep: Callable[[float], None] = time.sleep,
    ) -> None:
        """
        :param base_url: the gateway, such as ``https://gateway.example.com``.
        :param api_key: the ``gw_`` API key sent as the bearer credential.
        :param max_retries: automatic retries of requests the gateway refused
            before reserving anything (default 2). Other failures are never
            retried automatically.
        :param timeout: seconds for each attempt of a non-streaming call
            (default 120). A stream has no limit between its events, but
            connecting (at most 10 seconds), sending the request and waiting
            for a pooled connection keep this limit.
        :param http_client: your own ``httpx.Client``, for a proxy or TLS roots.
        :param max_response_bytes: the largest successful non-streaming body
            read (default 64 MiB); a larger one raises `DecodeError`.
        """
        self._settings = _base.Settings(base_url, api_key, max_retries, timeout, max_response_bytes)
        self._http = http_client or httpx.Client(timeout=httpx.Timeout(self._settings.timeout, connect=10.0))
        self._owns_http = http_client is None
        self._sleep = _sleep

    def __repr__(self) -> str:
        return f"Client({self._settings!r})"

    def close(self) -> None:
        if self._owns_http:
            self._http.close()

    def __enter__(self) -> "Client":
        return self

    def __exit__(self, *exc: Any) -> None:
        self.close()

    def chat(
        self,
        model: str,
        messages: Sequence[MessageLike],
        *,
        temperature: Optional[float] = None,
        max_tokens: Optional[int] = None,
        tools: Optional[Sequence[ToolLike]] = None,
        tool_choice: Optional[ToolChoice] = None,
        parallel_tool_calls: Optional[bool] = None,
        response_format: Optional[ResponseFormatLike] = None,
        reasoning_effort: Optional[ReasoningEffort] = None,
        idempotency_key: Optional[str] = None,
        request_id: Optional[str] = None,
    ) -> ChatResponse:
        """Create a chat completion. Messages are `Message`s or dicts with
        ``role`` and ``content``. `response_format` (a `JsonSchemaFormat` or
        its wire dict) asks for a JSON reply matching a schema (D-040);
        `reasoning_effort` (``"none"`` to ``"max"``) says how hard a reasoning
        model thinks (D-041)."""
        body = _base.chat_body(
            model, messages, temperature, max_tokens, tools, tool_choice, parallel_tool_calls, response_format,
            reasoning_effort,
        )
        response, content = self._send(_base.CHAT_PATH, body, idempotency_key, request_id, stream=False)
        return _decode(ChatResponse.from_dict, response, content)

    def embeddings(
        self,
        model: str,
        input: Iterable[str],
        *,
        idempotency_key: Optional[str] = None,
        request_id: Optional[str] = None,
    ) -> EmbeddingResponse:
        """Create one embedding per input string."""
        body = _base.embedding_body(model, input)
        response, content = self._send(_base.EMBEDDINGS_PATH, body, idempotency_key, request_id, stream=False)
        return _decode(EmbeddingResponse.from_dict, response, content)

    def image_generations(
        self,
        model: str,
        prompt: str,
        *,
        n: Optional[int] = None,
        size: Optional[str] = None,
        quality: Optional[str] = None,
        output_format: Optional[str] = None,
        user: Optional[str] = None,
        idempotency_key: Optional[str] = None,
        request_id: Optional[str] = None,
    ) -> ImageGenerationResponse:
        """Generate `n` images (1 to 4, default 1) from a prompt, returned as
        base64; `GeneratedImage.bytes()` decodes one. `size` and `quality`
        are in the provider's terms and must be ones the alias's route lists;
        None takes the route's default. `output_format` is ``png``, ``jpeg``
        or ``webp``. `user` names the end user (D-028)."""
        body = _base.image_body(model, prompt, n, size, quality, output_format, user)
        response, content = self._send(_base.IMAGES_PATH, body, idempotency_key, request_id, stream=False)
        return _decode(ImageGenerationResponse.from_dict, response, content)

    def audio_transcriptions(
        self,
        model: str,
        file: _base.AudioFile,
        *,
        filename: Optional[str] = None,
        language: Optional[str] = None,
        prompt: Optional[str] = None,
        temperature: Optional[float] = None,
        user: Optional[str] = None,
        idempotency_key: Optional[str] = None,
        request_id: Optional[str] = None,
    ) -> TranscriptionResponse:
        """Transcribe an audio clip (D-038): FLAC, MP3, MP4 (M4A), Ogg, WAV
        or WebM, at most 25 MB, recognised by its bytes. `file` is the clip's
        bytes, a path, or a binary file object; it is sent as is, as a
        multipart form built once, so a retry resends the identical form.
        `filename` defaults to the path's or file object's base name, else
        ``audio``. `language` is an ISO-639-1 code such as ``en``;
        `prompt` guides the transcript's style or vocabulary; `temperature` is
        0 to 1; `user` names the end user (D-028). None leaves an option out."""
        data, name = _base.read_audio(file, filename)
        form = _base.transcription_form(model, data, name, language, prompt, temperature, user)
        response, content = self._send(_base.TRANSCRIPTIONS_PATH, form, idempotency_key, request_id, stream=False)
        return _decode(TranscriptionResponse.from_dict, response, content)

    def audio_speech(
        self,
        model: str,
        input: str,
        voice: str,
        *,
        instructions: Optional[str] = None,
        speed: Optional[float] = None,
        response_format: Optional[str] = None,
        user: Optional[str] = None,
        idempotency_key: Optional[str] = None,
        request_id: Optional[str] = None,
    ) -> SpeechResponse:
        """Speak `input` (1 to 4,096 characters) in `voice` (D-038).
        `instructions` says how to speak and `speed` is 0.25 to 4 (OpenAI
        only); `response_format` is ``mp3`` (the default), ``opus``, ``aac``,
        ``flac``, ``wav`` or ``pcm``. Returns the audio bytes as the gateway
        sent them, with their Content-Type and usage from the response
        headers. `user` names the end user (D-028)."""
        body = _base.speech_body(model, input, voice, instructions, speed, response_format, user)
        response, content = self._send(_base.SPEECH_PATH, body, idempotency_key, request_id, stream=False)
        return SpeechResponse(content, response.headers.get("content-type"), _base.speech_usage(response.headers),
                              response.headers.get("x-request-id"))

    def chat_stream(
        self,
        model: str,
        messages: Sequence[MessageLike],
        *,
        temperature: Optional[float] = None,
        max_tokens: Optional[int] = None,
        tools: Optional[Sequence[ToolLike]] = None,
        tool_choice: Optional[ToolChoice] = None,
        parallel_tool_calls: Optional[bool] = None,
        response_format: Optional[ResponseFormatLike] = None,
        reasoning_effort: Optional[ReasoningEffort] = None,
        idempotency_key: Optional[str] = None,
        request_id: Optional[str] = None,
    ) -> "ChatStream":
        """Stream a chat completion. Iterate the result for events until
        `ResponseCompleted`; a terminal error or an early close raises. Use it
        as a context manager, or iterate it to the end, to close it."""
        body = _base.chat_body(
            model, messages, temperature, max_tokens, tools, tool_choice, parallel_tool_calls, response_format,
            reasoning_effort,
        )
        response, _ = self._send(_base.STREAM_PATH, body, idempotency_key, request_id, stream=True)
        return ChatStream(response)

    def realtime_client_secret(
        self,
        model: str,
        *,
        expires_in: Optional[int] = None,
        user: Optional[str] = None,
        request_id: Optional[str] = None,
    ) -> RealtimeClientSecret:
        """Mint a single-use client secret that opens one realtime session on
        the alias `model` (D-039), for a browser, which cannot set headers on
        a WebSocket. `expires_in` is 10 to 600 seconds (None: the gateway's
        60); `user` names the end user (D-028). Takes no Idempotency-Key: it
        is retried only when the gateway refused it before doing anything,
        and a retried mint only makes another secret. An alias with no
        realtime route raises ProblemError ``realtime_unsupported``."""
        response, body = self._plain(
            "POST", _base.REALTIME_CLIENT_SECRETS_PATH, None, request_id, write=False,
            json=_base.realtime_secret_body(model, expires_in, user),
        )
        return _decode(RealtimeClientSecret.from_dict, response, body)

    def browser_client_secret(
        self,
        model: str,
        origin: Optional[str] = None,
        *,
        expires_in: Optional[int] = None,
        user: Optional[str] = None,
        request_id: Optional[str] = None,
    ) -> BrowserClientSecret:
        """Mint a browser client secret (D-042): a web page at `origin` (as
        its browser sends it, e.g. ``https://app.example.com`` or
        ``http://localhost:5173``) sends it as its key to call the alias
        `model` through the Gemini API's endpoints, so the page never holds
        a gateway key. Call it from your server: a request carrying an
        ``Origin`` header is refused (``browser_credential_refused``).
        `expires_in` is 60 to 3600 seconds (None: the gateway's 600); `user`
        names the end user (D-028), which the page cannot change. Takes no
        Idempotency-Key: it is retried only when the gateway refused it
        before doing anything, and a retried mint only makes another secret.
        A bad origin or `expires_in` raises ProblemError
        ``invalid_request_body``; an alias the key cannot call,
        ``model_unavailable``.

        With `origin` None (left out), the secret is a server's secret, for
        Gemini Live from Node (the key goes in the URL): the gateway takes it
        only from requests that carry no ``Origin`` header."""
        response, body = self._plain(
            "POST", _base.BROWSER_CLIENT_SECRETS_PATH, None, request_id, write=False,
            json=_base.browser_secret_body(model, origin, expires_in, user),
        )
        return _decode(BrowserClientSecret.from_dict, response, body)

    def realtime_url(self, model: str) -> str:
        """The realtime session's WebSocket URL for the alias `model`: the
        base URL with https as wss (http as ws)."""
        return _base.realtime_url(self._settings, model)

    def realtime_headers(self) -> Dict[str, str]:
        """The headers a server opens a realtime session with: the API key as
        ``Authorization: Bearer``. A browser uses a client secret instead."""
        return _base.realtime_headers(self._settings)

    @staticmethod
    def realtime_subprotocols(secret: str) -> List[str]:
        """The subprotocols that open a session with a client secret:
        ``["realtime", "gateway-client-secret.<secret>"]``."""
        return _base.realtime_subprotocols(secret)

    def upload_batch_file(self, content: bytes, *, filename: str = "batch.jsonl", request_id: Optional[str] = None) -> FileObject:
        """Upload a batch input file: JSONL, one request per line, each
        ``{"custom_id", "method": "POST", "url", "body"}``."""
        response, body = self._plain(
            "POST", _base.FILES_PATH, None, request_id, write=False,
            files={"file": (filename, content, "application/jsonl")}, data={"purpose": "batch"},
        )
        return _decode(FileObject.from_dict, response, body)

    def create_batch(
        self,
        input_file_id: str,
        *,
        endpoint: str = "/v1/chat/completions",
        metadata: Optional[Mapping[str, str]] = None,
        idempotency_key: Optional[str] = None,
        request_id: Optional[str] = None,
    ) -> Batch:
        """Create a batch from an uploaded file. The whole batch is checked,
        routed and reserved when it is created, or refused with nothing
        held. Retry with the same `idempotency_key` to get the same batch."""
        response, body = self._plain(
            "POST", _base.BATCHES_PATH, idempotency_key, request_id, write=True,
            json=_base.batch_body(input_file_id, endpoint, metadata),
        )
        return _decode(Batch.from_dict, response, body)

    def batch(self, batch_id: str, *, request_id: Optional[str] = None) -> Batch:
        """A batch, with the gateway's account of how it runs and its cost."""
        response, body = self._plain("GET", f"{_base.BATCHES_PATH}/{_base.path_segment(batch_id)}", None, request_id, write=False)
        return _decode(Batch.from_dict, response, body)

    def list_batches(self, *, after: Optional[str] = None, limit: Optional[int] = None, request_id: Optional[str] = None) -> BatchList:
        """The API key's service account's batches, newest first."""
        params = {key: value for key, value in (("after", after), ("limit", limit)) if value is not None}
        response, body = self._plain("GET", _base.BATCHES_PATH, None, request_id, write=False, params=params)
        return _decode(BatchList.from_dict, response, body)

    def cancel_batch(self, batch_id: str, *, request_id: Optional[str] = None) -> Batch:
        """Ask a batch to stop: lines not yet run end without a charge."""
        response, body = self._plain("POST", f"{_base.BATCHES_PATH}/{_base.path_segment(batch_id)}/cancel", None, request_id, write=False)
        return _decode(Batch.from_dict, response, body)

    def file_content(self, file_id: str, *, request_id: Optional[str] = None) -> bytes:
        """A file's content: a batch's output or error file is JSONL, one
        line per request line, matched by `custom_id`."""
        _, body = self._plain("GET", f"{_base.FILES_PATH}/{_base.path_segment(file_id)}/content", None, request_id, write=False)
        return body

    def _plain(
        self,
        method: str,
        path: str,
        idempotency_key: Optional[str],
        request_id: Optional[str],
        *,
        write: bool,
        **request: Any,
    ) -> Tuple[httpx.Response, bytes]:
        """A files or batches call, retried only as `_send` retries."""
        headers = _base.plain_headers(self._settings, idempotency_key, request_id, write=write)
        url = self._settings.base_url + path
        retries = 0
        while True:
            try:
                built = self._http.build_request(method, url, headers=headers, timeout=self._settings.timeout, **request)
                response = self._http.send(built, stream=True)
            except httpx.HTTPError as error:
                raise TransportError(str(error)) from error
            limit = self._settings.max_response_bytes if response.is_success else _base.MAX_ERROR_BODY_BYTES
            reader = _base.BodyReader(limit)
            try:
                for chunk in response.iter_bytes():
                    if not reader.add(chunk):
                        break
            except httpx.HTTPError as error:
                raise TransportError(str(error)) from error
            finally:
                response.close()
            if response.is_success:
                if reader.exceeded:
                    raise _base.oversized(limit)
                return response, reader.content()
            error = _base.error_from(response.status_code, response.headers, reader.content())
            wait = _base.retry_wait(error, retries, self._settings.max_retries)
            if wait is None:
                raise error
            retries += 1
            self._sleep(wait)

    def _send(
        self,
        path: str,
        body: Union[Mapping[str, Any], _base.Form],
        idempotency_key: Optional[str],
        request_id: Optional[str],
        *,
        stream: bool,
    ) -> Tuple[httpx.Response, bytes]:
        """The successful response: open when streaming, else read and closed
        with its body (at most max_response_bytes)."""
        headers, content = _base.prepare(self._settings, body, idempotency_key, request_id)
        url = self._settings.base_url + path
        retries = 0
        while True:
            request = self._http.build_request(
                "POST", url, headers=headers, content=content,
                timeout=_base.stream_timeout(self._settings.timeout) if stream else self._settings.timeout,
            )
            try:
                response = self._http.send(request, stream=True)
            except httpx.HTTPError as error:
                raise TransportError(str(error)) from error
            if response.is_success and stream:
                return response, b""
            limit = self._settings.max_response_bytes if response.is_success else _base.MAX_ERROR_BODY_BYTES
            reader = _base.BodyReader(limit)
            try:
                for chunk in response.iter_bytes():
                    if not reader.add(chunk):
                        break
            except httpx.HTTPError as error:
                raise TransportError(str(error)) from error
            finally:
                response.close()
            if response.is_success:
                if reader.exceeded:
                    raise _base.oversized(limit)
                return response, reader.content()
            error = _base.error_from(response.status_code, response.headers, reader.content())
            wait = _base.retry_wait(error, retries, self._settings.max_retries)
            if wait is None:
                raise error
            retries += 1
            self._sleep(wait)


def _decode(build: Callable[..., Any], response: httpx.Response, content: bytes) -> Any:
    data = _base.decode_json(content)
    try:
        return build(data, response.headers.get("x-request-id"))
    except (KeyError, TypeError, AttributeError) as error:
        raise DecodeError(f"response does not match the contract: {error!r}") from error


class ChatStream:
    """The events of a streamed chat completion."""

    def __init__(self, response: httpx.Response) -> None:
        self._response = response
        #: The X-Request-Id response header.
        self.request_id: Optional[str] = response.headers.get("x-request-id")
        self._decoder = _base.EventDecoder()
        self._pending: Deque[StreamEvent] = deque()
        self._chunks: Optional[Iterator[bytes]] = None
        self._error: Optional[Exception] = None

    def __iter__(self) -> Iterator[StreamEvent]:
        return self

    def __next__(self) -> StreamEvent:
        try:
            return self._next()
        except BaseException:
            self.close()
            raise

    def _next(self) -> StreamEvent:
        while True:
            if self._pending:
                return self._pending.popleft()
            if self._error is not None:
                error, self._error = self._error, None
                raise error
            if self._decoder.done:
                self.close()
                raise StopIteration
            if self._chunks is None:
                self._chunks = self._response.iter_bytes()
            try:
                chunk = next(self._chunks, None)
            except httpx.HTTPError as error:
                raise TransportError(str(error)) from error
            if chunk is None:
                self._decoder.end()
                continue
            try:
                self._pending.extend(self._decoder.feed(chunk))
            except _base._PendingStreamError as pending:
                # Yield what came before the error, then raise it.
                self._pending.extend(pending.events)
                self._error = pending.error

    def close(self) -> None:
        self._response.close()

    def __enter__(self) -> "ChatStream":
        return self

    def __exit__(self, *exc: Any) -> None:
        self.close()
