"""Realtime voice (D-039): minting client secrets, sync and async, and the
session's URL, headers and subprotocols."""

import asyncio
import json

import httpx
import pytest

from qucelerate_ai_gateway import (
    AsyncClient, Client, DecodeError, ProblemError, RealtimeClientSecret, realtime_subprotocols,
)

SECRET = {"value": "gwrt_secret", "expires_at": 1796155260, "model": "voice", "unknown": True}


def handler(seen, responses):
    def handle(request: httpx.Request) -> httpx.Response:
        seen.append(request)
        status, body = responses.pop(0)
        headers = {"x-request-id": f"req-{len(seen)}"}
        if status >= 400:
            headers["content-type"] = "application/problem+json"
            headers["retry-after"] = "2"
        return httpx.Response(status, headers=headers, json=body)
    return handle


def problem(code, status):
    return {"type": "about:blank", "title": "error", "status": status, "code": code, "request_id": "req"}


def test_sync_mint_sends_only_the_fields_given_and_no_key():
    seen = []
    client = Client("http://gw", "gw_key", http_client=httpx.Client(
        transport=httpx.MockTransport(handler(seen, [(200, SECRET), (200, SECRET)]))))
    secret = client.realtime_client_secret("voice")
    assert secret == RealtimeClientSecret("gwrt_secret", 1796155260, "voice", "req-1")
    sent = seen[-1]
    assert sent.method == "POST" and sent.url.path == "/api/inference/v1/realtime/client_secrets"
    assert "idempotency-key" not in sent.headers
    assert sent.headers["authorization"] == "Bearer gw_key"
    assert json.loads(sent.content) == {"model": "voice"}
    client.realtime_client_secret("voice", expires_in=120, user="u-1", request_id="mine")
    assert json.loads(seen[-1].content) == {"model": "voice", "expires_in": 120, "user": "u-1"}
    assert seen[-1].headers["x-request-id"] == "mine"


def test_a_refused_mint_is_retried_without_a_key_and_others_raise():
    seen, sleeps = [], []
    client = Client("http://gw", "gw_key", _sleep=sleeps.append, http_client=httpx.Client(transport=httpx.MockTransport(
        handler(seen, [(429, problem("rate_limit_exceeded", 429)), (200, SECRET)]))))
    assert client.realtime_client_secret("voice").value == "gwrt_secret"
    assert sleeps == [2] and len(seen) == 2
    assert all("idempotency-key" not in request.headers for request in seen)

    client = Client("http://gw", "gw_key", http_client=httpx.Client(
        transport=httpx.MockTransport(handler([], [(404, problem("realtime_unsupported", 404))]))))
    with pytest.raises(ProblemError) as raised:
        client.realtime_client_secret("chat-default")
    assert raised.value.code == "realtime_unsupported" and raised.value.status == 404


def test_async_mint():
    seen = []

    async def run():
        async with AsyncClient("http://gw", "gw_key", http_client=httpx.AsyncClient(
                transport=httpx.MockTransport(handler(seen, [(200, SECRET)])))) as client:
            return await client.realtime_client_secret("voice", expires_in=60)

    secret = asyncio.run(run())
    assert secret.value == "gwrt_secret" and secret.request_id == "req-1"
    assert json.loads(seen[0].content) == {"model": "voice", "expires_in": 60}
    assert "idempotency-key" not in seen[0].headers


def test_a_secret_that_breaks_the_contract_is_a_decode_error():
    client = Client("http://gw", "gw_key", http_client=httpx.Client(
        transport=httpx.MockTransport(handler([], [(200, {**SECRET, "expires_at": "soon"})]))))
    with pytest.raises(DecodeError):
        client.realtime_client_secret("voice")


def test_repr_never_shows_the_secret():
    secret = RealtimeClientSecret("gwrt_secret", 1, "voice")
    assert "gwrt_secret" not in repr(secret)
    assert secret.to_dict()["value"] == "gwrt_secret"


def test_url_headers_and_subprotocols():
    client = Client("https://gateway.example.com/", "gw_key")
    assert client.realtime_url("voice") == "wss://gateway.example.com/api/inference/v1/realtime?model=voice"
    assert Client("http://127.0.0.1:8080/prefix", "gw_key").realtime_url("my voice/1&x") == (
        "ws://127.0.0.1:8080/prefix/api/inference/v1/realtime?model=my%20voice%2F1%26x")
    assert client.realtime_headers() == {"Authorization": "Bearer gw_key"}
    assert realtime_subprotocols("gwrt_a") == ["realtime", "gateway-client-secret.gwrt_a"]
    assert Client.realtime_subprotocols("gwrt_a") == AsyncClient.realtime_subprotocols("gwrt_a")
    assert AsyncClient("https://g.example", "gw_key").realtime_url("v") == (
        "wss://g.example/api/inference/v1/realtime?model=v")
