package com.qucelerate.aigateway;

/**
 * A single-use realtime client secret (D-039): {@code value} ({@code gwrt_...})
 * opens one session on {@code model} before {@code expiresAt} (Unix seconds).
 * Hand it to a browser, which offers it as a WebSocket subprotocol: see
 * {@link GatewayClient#realtimeSubprotocols(String)}. {@code requestId} is the
 * {@code X-Request-Id} response header. {@link #toString()} leaves the secret out.
 */
public record RealtimeClientSecret(String value, long expiresAt, String model, String requestId) {
    RealtimeClientSecret withRequestId(String requestId) {
        return new RealtimeClientSecret(value, expiresAt, model, requestId);
    }

    @Override
    public String toString() {
        return "RealtimeClientSecret[value=<redacted>, expiresAt=" + expiresAt + ", model=" + model
                + ", requestId=" + requestId + "]";
    }
}
