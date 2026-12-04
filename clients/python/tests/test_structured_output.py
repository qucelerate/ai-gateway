"""Structured output (D-040): what `response_format` puts on the wire."""

from qucelerate_ai_gateway import JsonSchemaFormat, Message
from qucelerate_ai_gateway._base import chat_body

SCHEMA = {"type": "object", "properties": {"colour": {"type": "string"}}, "required": ["colour"]}


def test_json_schema_format_builds_the_wire_body() -> None:
    body = chat_body(
        "chat-default", [Message("user", "Name a colour.")], None, None,
        response_format=JsonSchemaFormat("colour", SCHEMA, description="One colour", strict=True),
    )
    assert body["response_format"] == {"type": "json_schema", "json_schema": {
        "name": "colour", "description": "One colour", "schema": SCHEMA, "strict": True}}
    minimal = chat_body("chat-default", [Message("user", "hi")], None, None,
                        response_format=JsonSchemaFormat("colour", SCHEMA))
    assert minimal["response_format"] == {"type": "json_schema", "json_schema": {"name": "colour", "schema": SCHEMA}}


def test_dict_format_is_sent_as_given_and_unset_is_left_out() -> None:
    text = chat_body("chat-default", [Message("user", "hi")], None, None, response_format={"type": "text"})
    assert text["response_format"] == {"type": "text"}
    plain = chat_body("chat-default", [Message("user", "hi")], None, None)
    assert "response_format" not in plain
