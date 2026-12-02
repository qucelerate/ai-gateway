package com.qucelerate.aigateway;

/**
 * A transcript (D-038). {@code usage} may be {@code null}; where present,
 * {@link Usage#audioSeconds()} or {@link Usage#audioInputTokens()} says what was
 * counted. {@code requestId} is the {@code X-Request-Id} response header.
 */
public record TranscriptionResponse(String text, Usage usage, String requestId) {
    TranscriptionResponse withRequestId(String requestId) {
        return new TranscriptionResponse(text, usage, requestId);
    }
}
