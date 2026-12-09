import copy
import importlib.util
import json
import tempfile
import unittest
from pathlib import Path


SPEC = importlib.util.spec_from_file_location("openapi_generate", Path(__file__).with_name("generate.py"))
assert SPEC and SPEC.loader
generate = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(generate)

SSE_SPEC = importlib.util.spec_from_file_location(
    "openapi_sse_as_operations", Path(__file__).with_name("sse_as_operations.py")
)
assert SSE_SPEC and SSE_SPEC.loader
sse_as_operations = importlib.util.module_from_spec(SSE_SPEC)
SSE_SPEC.loader.exec_module(sse_as_operations)


class OpenApiContractTests(unittest.TestCase):
    def test_embedding_input_items_require_nonempty_strings(self):
        document = json.loads(generate.SOURCE.read_text())
        item_schema = document["components"]["schemas"]["EmbeddingRequest"][
            "properties"
        ]["input"]["items"]
        self.assertEqual(item_schema["type"], "string")
        self.assertEqual(item_schema["minLength"], 1)

    def test_image_generation_is_a_closed_request_with_base64_only_responses(self):
        document = json.loads(generate.SOURCE.read_text())
        self.assertIn("/api/inference/v1/images/generations", generate.PATHS)
        schemas = document["components"]["schemas"]
        request = schemas["ImageGenerationRequest"]
        self.assertIs(request["additionalProperties"], False)
        self.assertEqual(request["required"], ["model", "prompt"])
        self.assertEqual(request["properties"]["prompt"]["maxLength"], 32000)
        self.assertEqual(
            (request["properties"]["n"]["minimum"], request["properties"]["n"]["maximum"]),
            (1, 4),
        )
        self.assertEqual(
            request["properties"]["output_format"]["enum"], ["png", "jpeg", "webp"]
        )
        item = schemas["ImageGenerationResponse"]["properties"]["data"]["items"]
        self.assertEqual(item["required"], ["b64_json"])
        self.assertNotIn("url", item["properties"])
        operation = document["paths"]["/api/inference/v1/images/generations"]["post"]
        for code in ("image_request_invalid", "image_options_unsupported"):
            self.assertIn(code, operation["description"])

    def test_a_document_without_the_image_path_is_rejected(self):
        document = json.loads(generate.SOURCE.read_text())
        del document["paths"]["/api/inference/v1/images/generations"]
        with self.assertRaises(AssertionError):
            generate.validate(document)

    def test_audio_paths_take_a_form_and_return_audio(self):
        document = json.loads(generate.SOURCE.read_text())
        schemas = document["components"]["schemas"]
        transcription = document["paths"]["/api/inference/v1/audio/transcriptions"]["post"]
        form = transcription["requestBody"]["content"]["multipart/form-data"]["schema"]
        self.assertEqual(form["$ref"], "#/components/schemas/TranscriptionRequest")
        self.assertEqual(schemas["TranscriptionRequest"]["required"], ["file", "model"])
        self.assertEqual(
            set(transcription["responses"]["200"]["content"]), {"application/json", "text/plain"}
        )
        self.assertIn("audio_request_invalid", transcription["description"])
        speech = document["paths"]["/api/inference/v1/audio/speech"]["post"]
        self.assertEqual(set(speech["responses"]["200"]["content"]), generate.SPEECH_CONTENT)
        request = schemas["SpeechRequest"]
        self.assertIs(request["additionalProperties"], False)
        self.assertEqual(request["properties"]["input"]["maxLength"], 4096)
        self.assertEqual(
            (request["properties"]["speed"]["minimum"], request["properties"]["speed"]["maximum"]),
            (0.25, 4),
        )
        for code in ("audio_request_invalid", "audio_options_unsupported"):
            self.assertIn(code, speech["description"])
        part = schemas["AudioContentPart"]["properties"]["input_audio"]
        self.assertEqual(part["properties"]["format"]["enum"], ["wav", "mp3"])
        self.assertEqual(
            schemas["ContentPart"]["discriminator"]["mapping"]["input_audio"],
            "#/components/schemas/AudioContentPart",
        )

    def test_browser_client_secrets_are_minted_for_one_alias_and_origin(self):
        document = json.loads(generate.SOURCE.read_text())
        self.assertEqual(generate.BROWSER_PATHS, {"/api/inference/v1/client_secrets"})
        mint = document["paths"]["/api/inference/v1/client_secrets"]["post"]
        self.assertIn("browser_credential_refused", mint["description"])
        request = document["components"]["schemas"]["BrowserClientSecretRequest"]
        # The origin is optional: a secret minted without one is a server's
        # (Gemini Live's key goes in the URL), taken only without `Origin`.
        self.assertEqual(request["required"], ["model"])
        self.assertEqual(request["properties"]["origin"]["type"], ["string", "null"])
        self.assertEqual(
            (request["properties"]["expires_in"]["minimum"], request["properties"]["expires_in"]["maximum"]),
            (60, 3600),
        )

    def test_realtime_is_a_websocket_and_secrets_are_minted(self):
        document = json.loads(generate.SOURCE.read_text())
        self.assertEqual(
            generate.REALTIME_PATHS,
            {"/api/inference/v1/realtime", "/api/inference/v1/realtime/client_secrets"},
        )
        session = document["paths"]["/api/inference/v1/realtime"]["get"]
        self.assertIn("101", session["responses"])
        for code in (
            "realtime_request_invalid",
            "realtime_secret_invalid",
            "realtime_unsupported",
            "realtime_output_cap_exceeded",
            "gateway-client-secret.",
        ):
            self.assertIn(code, session["description"])
        mint = document["paths"]["/api/inference/v1/realtime/client_secrets"]["post"]
        request = document["components"]["schemas"]["RealtimeClientSecretRequest"]
        self.assertIs(request["additionalProperties"], False)
        expires = request["properties"]["expires_in"]
        self.assertEqual((expires["minimum"], expires["maximum"], expires["default"]), (10, 600, 60))
        self.assertNotIn(
            "#/components/parameters/IdempotencyKey",
            [parameter["$ref"] for parameter in mint["parameters"]],
        )

    def test_the_realtime_session_must_switch_protocols(self):
        document = json.loads(generate.SOURCE.read_text())
        del document["paths"]["/api/inference/v1/realtime"]["get"]["responses"]["101"]
        with self.assertRaises(AssertionError):
            generate.validate(document)

    def test_speech_must_answer_with_audio(self):
        document = json.loads(generate.SOURCE.read_text())
        content = document["paths"]["/api/inference/v1/audio/speech"]["post"]["responses"]["200"][
            "content"
        ]
        content["application/json"] = {"schema": {"type": "object"}}
        with self.assertRaises(AssertionError):
            generate.validate(document)


class SseContractTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.document = json.loads(generate.SOURCE.read_text())
        cls.operation = cls.document["paths"][
            "/api/inference/v1/chat/completions/stream"
        ]["post"]
        cls.fixture = generate.FIXTURE.read_text()

    def assert_rejected(self, fixture):
        with self.assertRaises(AssertionError):
            generate.validate_sse_stream(fixture, self.operation, self.document)

    def assert_rejected_with(self, fixture, operation):
        with self.assertRaises(AssertionError):
            generate.validate_sse_stream(fixture, operation, self.document)

    def test_malformed_record_framing_is_rejected(self):
        malformed = self.fixture.replace("\n\nevent: choice.finished", "\nevent: choice.finished", 1)
        self.assert_rejected(malformed)

    def test_stream_must_begin_with_response_started(self):
        records = self.fixture.rstrip("\n").split("\n\n")
        malformed = "\n\n".join([records[1], records[3]]) + "\n\n"
        self.assert_rejected(malformed)

    def test_stream_may_begin_with_terminal_error(self):
        fixture = "event: error\ndata: {\"code\":\"provider_error\",\"status\":502}\n\n"
        generate.validate_sse_stream(fixture, self.operation, self.document)

    def test_nonterminal_error_cannot_be_first(self):
        operation = copy.deepcopy(self.operation)
        error_event = next(
            event for event in operation["x-sse-events"] if event["name"] == "error"
        )
        error_event["terminal"] = False
        fixture = "event: error\ndata: {\"code\":\"provider_error\",\"status\":502}\n\n"
        self.assert_rejected_with(fixture, operation)

    def test_error_first_stream_cannot_have_following_record(self):
        fixture = (
            "event: error\n"
            "data: {\"code\":\"provider_error\",\"status\":502}\n\n"
            "event: response.started\n"
            "data: {\"model\":\"chat-default\"}\n\n"
        )
        self.assert_rejected(fixture)

    def test_error_first_stream_must_match_error_schema(self):
        fixture = "event: error\ndata: {\"code\":\"provider_error\",\"status\":\"502\"}\n\n"
        self.assert_rejected(fixture)

    def test_usage_before_choice_finished_is_valid(self):
        generate.validate_sse_stream(self.fixture, self.operation, self.document)

    def test_response_completed_requires_finish_for_each_observed_choice(self):
        fixture = self.fixture.replace(
            'event: choice.finished\ndata: {"choice_index":0,"finish_reason":"stop"}\n\n',
            "",
            1,
        )
        self.assert_rejected(fixture)

    def test_response_completed_after_observed_choice_finished_is_valid(self):
        generate.validate_sse_stream(self.fixture, self.operation, self.document)

    def test_delta_events_may_be_interleaved(self):
        generate.validate_sse_stream(self.fixture, self.operation, self.document)

    def test_decreasing_interim_usage_is_rejected(self):
        fixture = self.fixture.replace(
            "event: choice.finished\n",
            'event: usage\ndata: {"output_tokens":0}\n\n'
            "event: choice.finished\n",
            1,
        )
        self.assert_rejected(fixture)

    def test_dropped_known_interim_usage_is_rejected(self):
        for usage in (
            '{"input_tokens":1}',
            '{"input_tokens":1,"output_tokens":null}',
        ):
            with self.subTest(usage=usage):
                fixture = self.fixture.replace(
                    "event: choice.finished\n",
                    f"event: usage\ndata: {usage}\n\n"
                    "event: choice.finished\n",
                    1,
                )
                self.assert_rejected(fixture)

    def test_completion_usage_regression_is_rejected(self):
        fixture = self.fixture.replace(
            'data: {"model":"chat-default","usage":null}',
            'data: {"model":"chat-default","usage":{"output_tokens":0}}',
            1,
        )
        self.assert_rejected(fixture)

    def test_cumulative_usage_update_is_valid(self):
        fixture = self.fixture.replace(
            "event: choice.finished\n",
            'event: usage\ndata: {"input_tokens":1,"output_tokens":2}\n\n'
            "event: choice.finished\n",
            1,
        )
        generate.validate_sse_stream(fixture, self.operation, self.document)

    def test_delta_after_choice_finished_is_rejected(self):
        fixture = self.fixture.replace(
            "event: response.completed\n",
            'event: choice.delta\ndata: {"choice_index":0,"content_delta":"late","refusal_delta":null,"annotations":[]}\n\n'
            "event: response.completed\n",
            1,
        )
        self.assert_rejected(fixture)

    def test_duplicate_choice_finished_is_rejected(self):
        fixture = self.fixture.replace(
            "event: response.completed\n",
            'event: choice.finished\ndata: {"choice_index":0,"finish_reason":"stop"}\n\n'
            "event: response.completed\n",
            1,
        )
        self.assert_rejected(fixture)

    def test_duplicate_response_started_is_rejected(self):
        duplicate = self.fixture.replace(
            "event: choice.finished\n",
            'event: response.started\ndata: {"model":"chat-default"}\n\n'
            "event: choice.finished\n",
            1,
        )
        self.assert_rejected(duplicate)

    def test_undeclared_event_and_out_of_order_events_are_rejected(self):
        self.assert_rejected(self.fixture.replace("event: usage", "event: not-declared", 1))

        records = self.fixture.rstrip("\n").split("\n\n")
        out_of_order = "\n\n".join([records[1], records[0], records[3]]) + "\n\n"
        self.assert_rejected(out_of_order)

    def test_schema_invalid_payload_is_rejected(self):
        invalid = self.fixture.replace(
            'data: {"model":"chat-default","usage":null}',
            'data: {"usage":null}',
            1,
        )
        self.assert_rejected(invalid)

    def test_x_fixture_is_linked_and_validated(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            fixture = root / "fixtures" / "sse" / "chat-completed.sse"
            fixture.parent.mkdir(parents=True)
            fixture.write_text(self.fixture)
            error_fixture = root / "fixtures" / "sse" / "chat-error.sse"
            error_fixture.write_text(
                "event: error\n"
                "data: {\"code\":\"provider_error\",\"status\":502}\n\n"
            )
            generate.validate(copy.deepcopy(self.document), root=root)

            document = copy.deepcopy(self.document)
            example = document["paths"][
                "/api/inference/v1/chat/completions/stream"
            ]["post"]["responses"]["200"]["content"]["text/event-stream"]["examples"]["completed"]
            example["x-fixture"] = "fixtures/sse/missing.sse"
            with self.assertRaises(AssertionError):
                generate.validate(document, root=root)


class StableContractTests(unittest.TestCase):
    """v1 is stable (1.0.0): changes against the frozen baseline must be compatible.

    oasdiff checks paths and schemas in CI, over copies in which
    sse_as_operations.py exposes each SSE event payload as an operation;
    these cover the rest.
    """

    STREAM = "/api/inference/v1/chat/completions/stream"
    REQUESTS = {
        "ChatRequest",
        "Message",
        "EmbeddingRequest",
        "Tool",
        "ToolCallRequest",
        "TextContentPart",
        "ImageContentPart",
        "ImageGenerationRequest",
        "AudioContentPart",
        "TranscriptionRequest",
        "SpeechRequest",
        "RealtimeClientSecretRequest",
        "BrowserClientSecretRequest",
        "NativeBoundStreamRequest",
    }

    @classmethod
    def setUpClass(cls):
        cls.baseline = json.loads(
            (generate.ROOT / "baselines" / "inference-v1.0.0.json").read_text()
        )
        cls.current = json.loads(generate.TARGET.read_text())

    def test_major_version_stays_one(self):
        self.assertTrue(self.current["info"]["version"].startswith("1."))

    def test_baseline_sse_events_are_kept_with_their_terminal_flag(self):
        def events(document):
            return {
                event["name"]: event["terminal"]
                for event in document["paths"][self.STREAM]["post"]["x-sse-events"]
            }

        current = events(self.current)
        for name, terminal in events(self.baseline).items():
            self.assertIn(name, current, f"SSE event {name!r} was removed")
            self.assertEqual(current[name], terminal, f"SSE event {name!r} changed terminal")

    def test_requests_are_closed_and_responses_are_open(self):
        for name, schema in self.current["components"]["schemas"].items():
            if schema.get("type") != "object":
                continue
            if name in self.REQUESTS:
                self.assertIs(schema.get("additionalProperties"), False, name)
            else:
                self.assertIsNot(
                    schema.get("additionalProperties"),
                    False,
                    f"{name} is a response schema; closing it makes added fields breaking",
                )

    def test_every_sse_event_is_exposed_to_the_diff_with_its_schema(self):
        exposed = sse_as_operations.with_sse_operations(self.current)
        events = self.current["paths"][self.STREAM]["post"]["x-sse-events"]
        for path in self.current["paths"]:
            self.assertEqual(exposed["paths"][path], self.current["paths"][path])
        for event in events:
            operation = exposed["paths"][f"/x-sse-events/{event['name']}"]["get"]
            schema = operation["responses"]["200"]["content"]["application/json"]["schema"]
            self.assertEqual(schema, event["schema"])
        self.assertEqual(len(exposed["paths"]), len(self.current["paths"]) + len(events))
        self.assertNotIn("/x-sse-events/usage", self.current["paths"])

    def test_examples_still_reject_undocumented_fields(self):
        document = json.loads(generate.SOURCE.read_text())
        with self.assertRaises(AssertionError):
            generate._validate_schema(
                {"model": "m", "surprise": 1},
                {"$ref": "#/components/schemas/SseResponseStarted"},
                document,
                "example",
            )


if __name__ == "__main__":
    unittest.main()
