package com.qucelerate.aigateway;

/**
 * A browser client secret (D-042): a web page at {@code origin} sends
 * {@code value} ({@code gwbs_...}) as its key to call the model alias
 * {@code model} through the gateway's Gemini API endpoints until
 * {@code expiresAt} (Unix seconds). {@code requestId} is the
 * {@code X-Request-Id} response header. {@code origin} is {@code null} for a
 * server's secret, taken only from requests with no {@code Origin} header.
 * {@link #toString()} leaves the secret out.
 */
public record BrowserClientSecret(String value, long expiresAt, String model, String origin, String requestId) {
    BrowserClientSecret withRequestId(String requestId) {
        return new BrowserClientSecret(value, expiresAt, model, origin, requestId);
    }

    @Override
    public String toString() {
        return "BrowserClientSecret[value=<redacted>, expiresAt=" + expiresAt + ", model=" + model
                + ", origin=" + origin + ", requestId=" + requestId + "]";
    }
}
