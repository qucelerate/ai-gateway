package com.qucelerate.aigateway;

import java.util.Arrays;
import java.util.Objects;

/**
 * Spoken audio (D-038). {@code audio} is the response body's bytes as the
 * gateway sent them, in the request's {@code responseFormat};
 * {@code contentType} is its {@code Content-Type} ({@code audio/mpeg},
 * {@code audio/ogg} for opus, {@code audio/aac}, {@code audio/flac},
 * {@code audio/wav} or {@code audio/pcm}). {@code usage} is read from the
 * {@code X-Gateway-Usage-*} response headers: {@code null} when the gateway sent
 * none, else a {@link Usage} whose counters the gateway did not send are
 * {@code null} ({@link Usage#characters()}, or the token counts with
 * {@link Usage#audioOutputTokens()}). {@code requestId} is the
 * {@code X-Request-Id} response header.
 */
public record SpeechResponse(byte[] audio, String contentType, Usage usage, String requestId) {
    public SpeechResponse {
        Objects.requireNonNull(audio, "audio");
    }

    /** Equal when every field is, the audio compared by its bytes. */
    @Override
    public boolean equals(Object other) {
        return other instanceof SpeechResponse that
                && Arrays.equals(audio, that.audio)
                && Objects.equals(contentType, that.contentType)
                && Objects.equals(usage, that.usage)
                && Objects.equals(requestId, that.requestId);
    }

    @Override
    public int hashCode() {
        return Objects.hash(Arrays.hashCode(audio), contentType, usage, requestId);
    }

    /** The fields, with the audio's length in place of its bytes. */
    @Override
    public String toString() {
        return "SpeechResponse[audio=<" + audio.length + " bytes>, contentType=" + contentType + ", usage=" + usage
                + ", requestId=" + requestId + "]";
    }
}
