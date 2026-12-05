package com.qucelerate.aigateway;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.io.OutputStream;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.List;
import java.util.concurrent.CompletableFuture;
import org.junit.jupiter.api.Test;

class BrowserTest {
    static final String SECRET = "gwbs_conformance_secret_example";
    static final String ORIGIN = "https://app.example.com";

    record Seen(String path, String key, String origin, String contentType, String authorization, String body) {}

    @Test
    void aMintSendsOnlyTheFieldsGiven() throws Exception {
        assertEquals(Json.tree("{\"model\":\"chat\",\"origin\":\"" + ORIGIN + "\"}"),
                Json.MAPPER.valueToTree(new BrowserClientSecretRequest("chat", ORIGIN)));
        assertEquals(Json.tree("{\"model\":\"chat\",\"origin\":\"" + ORIGIN + "\",\"expires_in\":900,\"user\":\"u-1\"}"),
                Json.MAPPER.valueToTree(new BrowserClientSecretRequest("chat", ORIGIN).withExpiresIn(900).withUser("u-1")));
        assertThrows(NullPointerException.class, () -> new BrowserClientSecretRequest(null, ORIGIN));
        assertEquals(Json.tree("{\"model\":\"chat\",\"expires_in\":300}"),
                Json.MAPPER.valueToTree(new BrowserClientSecretRequest("chat").withExpiresIn(300)));
        assertEquals(Json.tree("{\"model\":\"chat\"}"),
                Json.MAPPER.valueToTree(new BrowserClientSecretRequest("chat", null)));
    }

    @Test
    void theSecretIsLeftOutOfToString() {
        BrowserClientSecret secret = new BrowserClientSecret(SECRET, 1796155800L, "chat", ORIGIN, "req-1");
        assertFalse(secret.toString().contains(SECRET), secret.toString());
        assertTrue(secret.toString().contains("chat"));
        assertTrue(secret.toString().contains(ORIGIN));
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
                        exchange.getRequestHeaders().getFirst("Origin"),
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
                bytes = ("{\"value\":\"" + SECRET + "\",\"expires_at\":1796155800,\"model\":\"chat\",\"origin\":\""
                        + ORIGIN + "\",\"new\":1}").getBytes(StandardCharsets.UTF_8);
                exchange.getResponseHeaders().set("Content-Type", "application/json");
                exchange.getResponseHeaders().set("X-Request-Id", "req-bs");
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
            BrowserClientSecret secret = client.browserClientSecret("chat", ORIGIN, 900, null);
            assertEquals(SECRET, secret.value());
            assertEquals(1796155800L, secret.expiresAt());
            assertEquals("chat", secret.model());
            assertEquals(ORIGIN, secret.origin());
            assertEquals("req-bs", secret.requestId());
            BrowserClientSecret async = client.browserClientSecretAsync("chat", "http://localhost:5173", null, "u-1")
                    .join();
            assertEquals(SECRET, async.value());
            assertEquals(List.of(4L, 4L), sleeps);
            assertEquals(4, seen.size());
            for (Seen one : seen) {
                assertEquals("/api/inference/v1/client_secrets", one.path());
                assertNull(one.key(), "a mint sends no Idempotency-Key");
                assertNull(one.origin(), "a mint sends no Origin");
                assertEquals("application/json", one.contentType());
                assertEquals("Bearer gw_key", one.authorization());
            }
            assertEquals(Json.tree("{\"model\":\"chat\",\"origin\":\"" + ORIGIN + "\",\"expires_in\":900}"),
                    Json.tree(seen.get(0).body()));
            assertEquals(Json.tree("{\"model\":\"chat\",\"origin\":\"http://localhost:5173\",\"user\":\"u-1\"}"),
                    Json.tree(seen.get(2).body()));
        });
    }

    @Test
    void aMintWithoutAnOriginSendsNoneAndTakesANullOrigin() throws Exception {
        List<String> bodies = new ArrayList<>();
        GatewayClientTest.withServer(exchange -> {
            synchronized (bodies) {
                bodies.add(new String(exchange.getRequestBody().readAllBytes(), StandardCharsets.UTF_8));
            }
            byte[] bytes = ("{\"value\":\"" + SECRET + "\",\"expires_at\":1796155800,\"model\":\"chat\","
                    + "\"origin\":null}").getBytes(StandardCharsets.UTF_8);
            exchange.getResponseHeaders().set("Content-Type", "application/json");
            exchange.sendResponseHeaders(200, bytes.length);
            try (OutputStream out = exchange.getResponseBody()) {
                out.write(bytes);
            }
        }, url -> {
            GatewayClient client = GatewayClientTest.client(url).build();
            BrowserClientSecret secret = client.browserClientSecret("chat", null, 300, null);
            assertEquals(SECRET, secret.value());
            assertNull(secret.origin());
            assertNull(client.browserClientSecretAsync(new BrowserClientSecretRequest("chat")).join().origin());
            assertEquals(Json.tree("{\"model\":\"chat\",\"expires_in\":300}"), Json.tree(bodies.get(0)));
            assertEquals(Json.tree("{\"model\":\"chat\"}"), Json.tree(bodies.get(1)));
        });
    }

    @Test
    void aMintRefusalIsAProblem() throws Exception {
        GatewayClientTest.withServer(exchange -> {
            exchange.getRequestBody().readAllBytes();
            byte[] bytes = "{\"code\":\"browser_credential_refused\",\"status\":403,\"request_id\":\"req-403\"}"
                    .getBytes(StandardCharsets.UTF_8);
            exchange.getResponseHeaders().set("Content-Type", "application/problem+json");
            exchange.sendResponseHeaders(403, bytes.length);
            try (OutputStream out = exchange.getResponseBody()) {
                out.write(bytes);
            }
        }, url -> {
            GatewayClient client = GatewayClientTest.client(url).build();
            ProblemException problem = assertThrows(ProblemException.class,
                    () -> client.browserClientSecret("chat", ORIGIN, null, null));
            assertEquals("browser_credential_refused", problem.code());
            assertEquals(403, problem.status());
            assertEquals("req-403", problem.requestId());
        });
    }
}
