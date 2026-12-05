"""Browser apps (D-042): minting browser client secrets, sync and async."""

import asyncio
import json

import httpx
import pytest

from qucelerate_ai_gateway import AsyncClient, BrowserClientSecret, Client, DecodeError, ProblemError

ORIGIN = "https://app.example.com"
SECRET = {"value": "gwbs_secret", "expires_at": 1796155800, "model": "chat", "origin": ORIGIN, "unknown": True}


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
    secret = client.browser_client_secret("chat", ORIGIN)
    assert secret == BrowserClientSecret("gwbs_secret", 1796155800, "chat", ORIGIN, "req-1")
    sent = seen[-1]
    assert sent.method == "POST" and sent.url.path == "/api/inference/v1/client_secrets"
    assert "idempotency-key" not in sent.headers and "origin" not in sent.headers
    assert sent.headers["authorization"] == "Bearer gw_key"
    assert json.loads(sent.content) == {"model": "chat", "origin": ORIGIN}
    client.browser_client_secret("chat", ORIGIN, expires_in=900, user="u-1", request_id="mine")
    assert json.loads(seen[-1].content) == {"model": "chat", "origin": ORIGIN, "expires_in": 900, "user": "u-1"}
    assert seen[-1].headers["x-request-id"] == "mine"


def test_a_refused_mint_is_retried_without_a_key_and_others_raise():
    seen, sleeps = [], []
    client = Client("http://gw", "gw_key", _sleep=sleeps.append, http_client=httpx.Client(transport=httpx.MockTransport(
        handler(seen, [(429, problem("rate_limit_exceeded", 429)), (200, SECRET)]))))
    assert client.browser_client_secret("chat", ORIGIN).value == "gwbs_secret"
    assert sleeps == [2] and len(seen) == 2
    assert all("idempotency-key" not in request.headers for request in seen)

    for code, status in (("invalid_request_body", 400), ("browser_credential_refused", 403),
                         ("model_unavailable", 404)):
        seen = []
        client = Client("http://gw", "gw_key", http_client=httpx.Client(
            transport=httpx.MockTransport(handler(seen, [(status, problem(code, status))]))))
        with pytest.raises(ProblemError) as raised:
            client.browser_client_secret("chat", ORIGIN + "/")
        assert raised.value.code == code and raised.value.status == status and len(seen) == 1


def test_async_mint():
    seen = []

    async def run():
        async with AsyncClient("http://gw", "gw_key", http_client=httpx.AsyncClient(
                transport=httpx.MockTransport(handler(seen, [(200, SECRET)])))) as client:
            return await client.browser_client_secret("chat", "http://localhost:5173", expires_in=60)

    secret = asyncio.run(run())
    assert secret.value == "gwbs_secret" and secret.origin == ORIGIN and secret.request_id == "req-1"
    assert json.loads(seen[0].content) == {"model": "chat", "origin": "http://localhost:5173", "expires_in": 60}
    assert "idempotency-key" not in seen[0].headers


def test_a_mint_without_an_origin_sends_none_and_takes_a_null_origin():
    seen = []
    server_secret = {**SECRET, "origin": None}
    client = Client("http://gw", "gw_key", http_client=httpx.Client(
        transport=httpx.MockTransport(handler(seen, [(200, server_secret), (200, server_secret)]))))
    secret = client.browser_client_secret("chat", expires_in=300)
    assert secret == BrowserClientSecret("gwbs_secret", 1796155800, "chat", None, "req-1")
    assert json.loads(seen[-1].content) == {"model": "chat", "expires_in": 300}
    client.browser_client_secret("chat", None)
    assert json.loads(seen[-1].content) == {"model": "chat"}

    async def run():
        async with AsyncClient("http://gw", "gw_key", http_client=httpx.AsyncClient(
                transport=httpx.MockTransport(handler(seen, [(200, server_secret)])))) as client:
            return await client.browser_client_secret("chat")

    assert asyncio.run(run()).origin is None
    assert json.loads(seen[-1].content) == {"model": "chat"}


def test_a_secret_that_breaks_the_contract_is_a_decode_error():
    for broken in ({**SECRET, "expires_at": "soon"}, {**SECRET, "origin": 5},
                   {k: v for k, v in SECRET.items() if k != "origin"}):
        client = Client("http://gw", "gw_key", http_client=httpx.Client(
            transport=httpx.MockTransport(handler([], [(200, broken)]))))
        with pytest.raises(DecodeError):
            client.browser_client_secret("chat", ORIGIN)


def test_repr_never_shows_the_secret():
    secret = BrowserClientSecret("gwbs_secret", 1, "chat", ORIGIN)
    assert "gwbs_secret" not in repr(secret)
    assert secret.to_dict()["value"] == "gwbs_secret"
    assert secret.to_dict()["origin"] == ORIGIN
