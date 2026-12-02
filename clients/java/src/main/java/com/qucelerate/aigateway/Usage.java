package com.qucelerate.aigateway;

/**
 * Token usage. A counter the provider did not report is {@code null}, never 0.
 * {@code reasoningTokens} is counted apart from {@code outputTokens}; {@code null}
 * means the provider does not report reasoning, which is then inside
 * {@code outputTokens}. {@code quality} is {@code exact}, {@code estimated} or
 * {@code unknown}; {@code completeness} is {@code complete}, {@code partial} or
 * {@code unavailable}. Treat other values as unknown. {@code images} is the
 * number of images an image generation call returned, and {@code null} on every
 * other operation.
 *
 * <p>Audio (D-038): {@code audioInputTokens} are those of {@code inputTokens}
 * that were audio, and {@code audioOutputTokens} those of {@code outputTokens}
 * (speech from a model priced by tokens), each {@code null} where none were
 * counted. {@code audioSeconds} is the seconds of audio a transcription heard,
 * rounded up, and {@code characters} the characters of a speech call's input;
 * each is {@code null} on every other operation.
 */
public record Usage(
        Long inputTokens,
        Long outputTokens,
        Long cachedInputTokens,
        Long reasoningTokens,
        Long otherTokens,
        String quality,
        String completeness,
        Long images,
        Long audioInputTokens,
        Long audioOutputTokens,
        Long audioSeconds,
        Long characters) {
    /** Usage with only the token counts, as chat and embeddings report it without audio. */
    public Usage(
            Long inputTokens,
            Long outputTokens,
            Long cachedInputTokens,
            Long reasoningTokens,
            Long otherTokens,
            String quality,
            String completeness) {
        this(inputTokens, outputTokens, cachedInputTokens, reasoningTokens, otherTokens, quality, completeness, null);
    }

    /** Usage with an image count and no audio counts. */
    public Usage(
            Long inputTokens,
            Long outputTokens,
            Long cachedInputTokens,
            Long reasoningTokens,
            Long otherTokens,
            String quality,
            String completeness,
            Long images) {
        this(inputTokens, outputTokens, cachedInputTokens, reasoningTokens, otherTokens, quality, completeness, images,
                null, null, null, null);
    }
}
