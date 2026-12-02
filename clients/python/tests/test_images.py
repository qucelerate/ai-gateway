"""Image generation (D-037): request body, decoding and the image bytes, sync and async."""

import asyncio
import binascii
import json

import httpx
import pytest

from qucelerate_ai_gateway import (
    AsyncClient, ChatResponse, Client, DecodeError, GeneratedImage, ImageGenerationResponse, ProblemError, Usage,
)
from qucelerate_ai_gateway._client import _decode

PNG = b"\x89PNG\r\n\x1a\n"
RESPONSE = {
    "created": 1764547200, "model": "image-default", "unknown": True,
    "data": [{"b64_json": "iVBORw0KGgo=", "revised_prompt": "A lighthouse"}, {"b64_json": "iVBORw0KGgo="}],
    "usage": {"input_tokens": 9, "output_tokens": None, "cached_input_tokens": None, "reasoning_tokens": None,
              "other_tokens": None, "images": 2, "quality": "exact", "completeness": "complete"},
}


def handler(seen, status=200, body=RESPONSE):
    def handle(request: httpx.Request) -> httpx.Response:
        seen.append(request)
        headers = {"x-request-id": "req-img"}
        if status >= 400:
            headers["content-type"] = "application/problem+json"
        return httpx.Response(status, headers=headers, json=body)
    return handle


def check(response: ImageGenerationResponse) -> None:
    assert response.request_id == "req-img" and response.created == 1764547200
    assert response.images == [PNG, PNG]
    assert response.data[0].revised_prompt == "A lighthouse" and response.data[1].revised_prompt is None
    assert response.usage is not None and response.usage.images == 2
    assert response.to_dict()["data"] == RESPONSE["data"]


def test_sync_sends_only_the_options_given():
    seen = []
    client = Client("http://gw", "gw_key", http_client=httpx.Client(transport=httpx.MockTransport(handler(seen))))
    check(client.image_generations("image-default", "A lighthouse"))
    sent = seen[-1]
    assert sent.url.path == "/api/inference/v1/images/generations" and sent.method == "POST"
    assert sent.headers["idempotency-key"]
    assert json.loads(sent.content) == {"model": "image-default", "prompt": "A lighthouse"}

    client.image_generations("image-default", "A lighthouse", n=2, size="1024x1024", quality="high",
                             output_format="webp", user="u-1", idempotency_key="k-1", request_id="r-1")
    sent = seen[-1]
    assert sent.headers["idempotency-key"] == "k-1" and sent.headers["x-request-id"] == "r-1"
    assert json.loads(sent.content) == {"model": "image-default", "prompt": "A lighthouse", "n": 2,
                                        "size": "1024x1024", "quality": "high", "output_format": "webp",
                                        "user": "u-1"}


def test_async_matches_sync():
    async def run() -> None:
        seen = []
        transport = httpx.MockTransport(handler(seen))
        async with AsyncClient("http://gw", "gw_key", http_client=httpx.AsyncClient(transport=transport)) as client:
            check(await client.image_generations("image-default", "A lighthouse", n=2, output_format="png"))
        assert json.loads(seen[-1].content) == {"model": "image-default", "prompt": "A lighthouse", "n": 2,
                                                "output_format": "png"}
    asyncio.run(run())


def test_an_unsupported_option_is_a_problem_and_not_retried():
    seen = []
    problem = {"code": "image_options_unsupported", "status": 422, "title": "Image options unsupported"}
    client = Client("http://gw", "gw_key",
                    http_client=httpx.Client(transport=httpx.MockTransport(handler(seen, 422, problem))))
    with pytest.raises(ProblemError) as caught:
        client.image_generations("image-default", "A lighthouse", size="7x7")
    assert caught.value.code == "image_options_unsupported" and caught.value.status == 422
    assert len(seen) == 1


def test_bytes_rejects_invalid_base64():
    with pytest.raises(binascii.Error):
        GeneratedImage("not base64!").bytes()


@pytest.mark.parametrize("body", [
    {**RESPONSE, "data": [1]},
    {**RESPONSE, "data": [{"b64_json": 5}]},
    {**RESPONSE, "data": [{}]},
    {**RESPONSE, "usage": []},
    {key: value for key, value in RESPONSE.items() if key != "created"},
])
def test_a_malformed_body_is_a_decode_error(body):
    with pytest.raises(DecodeError):
        response = httpx.Response(200, json=body)
        _decode(ImageGenerationResponse.from_dict, response, response.content)


def test_usage_images_is_absent_elsewhere():
    usage = Usage.from_dict({"quality": "exact", "completeness": "complete"})
    assert usage.images is None and "images" not in usage.to_dict()
    chat = ChatResponse.from_dict({"id": "c", "model": "m", "choices": [], "usage": RESPONSE["usage"]})
    assert chat.usage is not None and chat.usage.to_dict()["images"] == 2
