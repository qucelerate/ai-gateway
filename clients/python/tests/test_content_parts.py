"""Content parts (D-036): text and images in a user message."""

from qucelerate_ai_gateway import ImageContentPart, Message, TextContentPart, image_data_url
from qucelerate_ai_gateway._base import chat_body


def test_image_from_bytes_is_a_base64_data_url() -> None:
    assert image_data_url(b"\x89PNG", "image/png") == "data:image/png;base64,iVBORw=="
    part = ImageContentPart.from_bytes(b"GIF8", "image/gif", detail="low")
    assert part.to_dict() == {"type": "image_url",
                              "image_url": {"url": "data:image/gif;base64,R0lGOA==", "detail": "low"}}
    assert ImageContentPart("data:image/webp;base64,UklG").to_dict() == {
        "type": "image_url", "image_url": {"url": "data:image/webp;base64,UklG"}}


def test_parts_go_as_a_content_array() -> None:
    raw = {"type": "image_url", "image_url": {"url": "data:image/jpeg;base64,/9j/"}}
    body = chat_body("chat-vision", [
        Message("system", "Be brief."),
        Message("user", [TextContentPart("What is this?"), ImageContentPart.from_bytes(b"\x89PNG", "image/png")]),
        {"role": "user", "content": [TextContentPart("And this?"), raw]},
    ], None, None)
    assert body["messages"] == [
        {"role": "system", "content": "Be brief."},
        {"role": "user", "content": [
            {"type": "text", "text": "What is this?"},
            {"type": "image_url", "image_url": {"url": "data:image/png;base64,iVBORw=="}},
        ]},
        {"role": "user", "content": [{"type": "text", "text": "And this?"}, raw]},
    ]


def test_string_content_is_unchanged() -> None:
    assert Message("user", "hi").to_dict() == {"role": "user", "content": "hi"}
    assert chat_body("m", [{"role": "user", "content": "hi"}], None, None)["messages"] == [
        {"role": "user", "content": "hi"}]
