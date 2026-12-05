"""Reasoning effort (D-041): what `reasoning_effort` puts on the wire."""

from qucelerate_ai_gateway import Message
from qucelerate_ai_gateway._base import chat_body


def test_reasoning_effort_goes_on_the_wire_only_when_set() -> None:
    body = chat_body("chat-default", [Message("user", "Think it through.")], None, None, reasoning_effort="low")
    assert body == {
        "model": "chat-default",
        "messages": [{"role": "user", "content": "Think it through."}],
        "reasoning_effort": "low",
    }
    plain = chat_body("chat-default", [Message("user", "hi")], None, None)
    assert "reasoning_effort" not in plain
