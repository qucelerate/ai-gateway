package com.qucelerate.aigateway;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.io.OutputStream;
import java.net.URI;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.List;
import java.util.Map;
import java.util.concurrent.CompletableFuture;
import org.junit.jupiter.api.Test;

class RealtimeTest {
    static final String SECRET = "gwrt_conformance_secret_example";

    record Seen(String path, String key, String contentType, String authorization, String body) {}

    @Test
    void aMintSendsOnlyTheFieldsGiven() throws Exception {
        assertEquals(Json.tree("{\"model\":\"voice\"}"),
                Json.MAPPER.valueToTree(new RealtimeClientSecretRequest("voice")));
        assertEquals(Json.tree("{\"model\":\"voice\",\"expires_in\":120,\"user\":\"u-1\"}"),
                Json.MAPPER.valueToTree(new RealtimeClientSecretRequest("voice").withExpiresIn(120).withUser("u-1")));
        assertThrows(NullPointerException.class, () -> new RealtimeClientSecretRequest(null));
    }

    @Test
    void theSecretIsLeftOutOfToString() {
        RealtimeClientSecret secret = new RealtimeClientSecret(SECRET, 1796155260L, "voice", "req-1");
        assertFalse(secret.toString().contains(SECRET), secret.toString());
        assertTrue(secret.toString().contains("voice"));
    }

    @Test
    void aMintPostsWithoutAKeyAndRetriesARateLimit() throws Exception {
        List<Seen> seen = new ArrayList<>();
        GatewayClientTest.withServer(exchange -> {
            String body = new String(exchange.getRequestBody().readAllBytes(), StandardCharsets.UTF_8);
            int index;
            synchronized (seen) {
                index = seen.size();
                seen.add(new Seen(exchange.getRequestURI().getPath(),
                        exchange.getRequestHeaders().getFirst("Idempotency-Key"),
                        exchange.getRequestHeaders().getFirst("Content-Type"),
                        exchange.getRequestHeaders().getFirst("Authorization"), body));
            }
            byte[] bytes;
            int status;
            if (index % 2 == 0) {
                status = 429;
                bytes = "{\"code\":\"rate_limit_exceeded\",\"status\":429}".getBytes(StandardCharsets.UTF_8);
                exchange.getResponseHeaders().set("Content-Type", "application/problem+json");
                exchange.getResponseHeaders().set("Retry-After", "4");
            } else {
                status = 200;
                bytes = ("{\"value\":\"" + SECRET + "\",\"expires_at\":1796155260,\"model\":\"voice\",\"new\":1}")
                        .getBytes(StandardCharsets.UTF_8);
                exchange.getResponseHeaders().set("Content-Type", "application/json");
                exchange.getResponseHeaders().set("X-Request-Id", "req-rt");
            }
            exchange.sendResponseHeaders(status, bytes.length);
            try (OutputStream out = exchange.getResponseBody()) {
                out.write(bytes);
            }
        }, url -> {
            List<Long> sleeps = new ArrayList<>();
            GatewayClient client = GatewayClientTest.client(url).sleeper(duration -> {
                sleeps.add(duration.toSeconds());
                return CompletableFuture.completedFuture(null);
            }).build();
            RealtimeClientSecret secret = client.realtimeClientSecret("voice", 120, null);
            assertEquals(SECRET, secret.value());
            assertEquals(1796155260L, secret.expiresAt());
            assertEquals("voice", secret.model());
            assertEquals("req-rt", secret.requestId());
            RealtimeClientSecret async = client.realtimeClientSecretAsync("voice", null, "u-1").join();
            assertEquals(SECRET, async.value());
            assertEquals(List.of(4L, 4L), sleeps);
            assertEquals(4, seen.size());
            for (Seen one : seen) {
                assertEquals("/api/inference/v1/realtime/client_secrets", one.path());
                assertNull(one.key(), "a mint sends no Idempotency-Key");
                assertEquals("application/json", one.contentType());
                assertEquals("Bearer gw_key", one.authorization());
            }
            assertEquals(Json.tree("{\"model\":\"voice\",\"expires_in\":120}"), Json.tree(seen.get(0).body()));
            assertEquals(Json.tree("{\"model\":\"voice\",\"user\":\"u-1\"}"), Json.tree(seen.get(2).body()));
        });
    }

    @Test
    void aMintRefusalIsAProblem() throws Exception {
        GatewayClientTest.withServer(exchange -> {
            exchange.getRequestBody().readAllBytes();
            byte[] bytes = "{\"code\":\"realtime_unsupported\",\"status\":404,\"request_id\":\"req-404\"}"
                    .getBytes(StandardCharsets.UTF_8);
            exchange.getResponseHeaders().set("Content-Type", "application/problem+json");
            exchange.sendResponseHeaders(404, bytes.length);
            try (OutputStream out = exchange.getResponseBody()) {
                out.write(bytes);
            }
        }, url -> {
            GatewayClient client = GatewayClientTest.client(url).build();
            ProblemException problem = assertThrows(ProblemException.class,
                    () -> client.realtimeClientSecret("chat-default", null, null));
            assertEquals("realtime_unsupported", problem.code());
            assertEquals(404, problem.status());
        });
    }

    @Test
    void theUriFollowsTheBaseUrlsScheme() {
        assertEquals(URI.create("wss://gw.example.com/api/inference/v1/realtime?model=voice"),
                GatewayClient.builder("https://gw.example.com/").apiKey("k").build().realtimeUri("voice"));
        assertEquals(URI.create("ws://127.0.0.1:8080/base/api/inference/v1/realtime?model=a%20b%26c%2Fd"),
                GatewayClient.builder("http://127.0.0.1:8080/base").apiKey("k").build().realtimeUri("a b&c/d"));
        GatewayClient client = GatewayClient.builder("https://gw.example.com").apiKey("k").build();
        assertThrows(ConfigException.class, () -> client.realtimeUri(""));
    }

    @Test
    void headersAndSubprotocols() {
        GatewayClient client = GatewayClient.builder("https://gw.example.com").apiKey("gw_key").build();
        assertEquals(Map.of("Authorization", "Bearer gw_key"), client.realtimeHeaders());
        assertEquals(List.of("realtime", "gateway-client-secret." + SECRET), GatewayClient.realtimeSubprotocols(SECRET));
        assertThrows(ConfigException.class, () -> GatewayClient.realtimeSubprotocols(""));
        assertThrows(ConfigException.class, () -> GatewayClient.realtimeSubprotocols("a b"));
        assertThrows(ConfigException.class, () -> GatewayClient.realtimeSubprotocols("a,b"));
    }
}
