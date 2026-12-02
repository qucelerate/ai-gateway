package com.qucelerate.aigateway;

import static org.junit.jupiter.api.Assertions.assertArrayEquals;
import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertNotNull;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertThrows;

import com.fasterxml.jackson.databind.JsonNode;
import java.io.OutputStream;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.List;
import org.junit.jupiter.api.Test;

class ImagesTest {
    static final byte[] PNG = {(byte) 0x89, 'P', 'N', 'G', '\r', '\n', 0x1a, '\n'};
    static final String REPLY = "{\"created\":1764547200,\"model\":\"image-default\",\"data\":["
            + "{\"b64_json\":\"iVBORw0KGgo=\",\"revised_prompt\":\"a lighthouse\",\"new_field\":1},"
            + "{\"b64_json\":\"iVBORw0KGgo=\"}],"
            + "\"usage\":{\"input_tokens\":9,\"output_tokens\":null,\"images\":2,"
            + "\"quality\":\"exact\",\"completeness\":\"complete\"}}";

    record Seen(String path, String key, String body) {}

    @Test
    void aMinimalRequestSendsOnlyModelAndPrompt() throws Exception {
        JsonNode body = Json.MAPPER.valueToTree(new ImageGenerationRequest("image-default", "a cat"));
        assertEquals(Json.tree("{\"model\":\"image-default\",\"prompt\":\"a cat\"}"), body);
    }

    @Test
    void everyOptionIsSentInWireForm() throws Exception {
        ImageGenerationRequest request = new ImageGenerationRequest("image-default", "a cat")
                .withN(2).withSize("1024x1024").withQuality("high").withOutputFormat("webp").withUser("u-1");
        assertEquals(Json.tree("{\"model\":\"image-default\",\"prompt\":\"a cat\",\"n\":2,\"size\":\"1024x1024\","
                + "\"quality\":\"high\",\"output_format\":\"webp\",\"user\":\"u-1\"}"),
                Json.MAPPER.valueToTree(request));
    }

    @Test
    void imageGenerationsPostsAndDecodesTheResponse() throws Exception {
        List<Seen> seen = new ArrayList<>();
        GatewayClientTest.withServer(exchange -> {
            String body = new String(exchange.getRequestBody().readAllBytes(), StandardCharsets.UTF_8);
            synchronized (seen) {
                seen.add(new Seen(exchange.getRequestURI().getPath(),
                        exchange.getRequestHeaders().getFirst("Idempotency-Key"), body));
            }
            byte[] bytes = REPLY.getBytes(StandardCharsets.UTF_8);
            exchange.getResponseHeaders().set("Content-Type", "application/json");
            exchange.getResponseHeaders().set("X-Request-Id", "req-img");
            exchange.sendResponseHeaders(200, bytes.length);
            try (OutputStream out = exchange.getResponseBody()) {
                out.write(bytes);
            }
        }, url -> {
            GatewayClient client = GatewayClientTest.client(url).build();
            ImageGenerationRequest request = new ImageGenerationRequest("image-default", "a lighthouse").withN(2);
            ImageGenerationResponse response = client.imageGenerations(request);
            assertEquals(1764547200L, response.created());
            assertEquals("image-default", response.model());
            assertEquals("req-img", response.requestId());
            assertEquals(2, response.data().size());
            assertEquals("a lighthouse", response.data().get(0).revisedPrompt());
            assertNull(response.data().get(1).revisedPrompt());
            assertArrayEquals(PNG, response.data().get(0).bytes());
            assertEquals(2L, response.usage().images());
            assertEquals(9L, response.usage().inputTokens());
            assertNull(response.usage().outputTokens());

            ImageGenerationResponse async = client
                    .imageGenerationsAsync(request, CallOptions.idempotencyKey("img-key-1")).join();
            assertEquals("req-img", async.requestId());

            assertEquals(2, seen.size());
            for (Seen one : seen) {
                assertEquals("/api/inference/v1/images/generations", one.path());
                assertEquals(Json.tree("{\"model\":\"image-default\",\"prompt\":\"a lighthouse\",\"n\":2}"),
                        Json.tree(one.body()));
            }
            assertNotNull(seen.get(0).key());
            assertEquals("img-key-1", seen.get(1).key());
        });
    }

    @Test
    void anImageProblemIsAProblemException() throws Exception {
        GatewayClientTest.withServer(exchange -> {
            byte[] bytes = ("{\"code\":\"image_options_unsupported\",\"status\":422,"
                    + "\"request_id\":\"req-422\"}").getBytes(StandardCharsets.UTF_8);
            exchange.getResponseHeaders().set("Content-Type", "application/problem+json");
            exchange.sendResponseHeaders(422, bytes.length);
            try (OutputStream out = exchange.getResponseBody()) {
                out.write(bytes);
            }
        }, url -> {
            ProblemException error = assertThrows(ProblemException.class, () -> GatewayClientTest.client(url).build()
                    .imageGenerations(new ImageGenerationRequest("image-default", "a cat").withSize("7x7")));
            assertEquals(422, error.status());
            assertEquals("image_options_unsupported", error.code());
        });
    }

    @Test
    void bytesRejectsInvalidBase64() {
        assertThrows(DecodeException.class, () -> new ImageGenerationResponse.Image("not base64!", null).bytes());
        assertThrows(DecodeException.class, () -> new ImageGenerationResponse.Image(null, null).bytes());
    }

    @Test
    void usageWithoutImagesStillDecodes() {
        Usage usage = new Usage(1L, 2L, null, null, null, "exact", "complete");
        assertNull(usage.images());
    }
}
