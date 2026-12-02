package com.qucelerate.aigateway;

import java.util.Base64;
import java.util.List;

/**
 * The generated images, as base64 (never URLs). {@code created} is when they
 * were made, in Unix seconds; {@link Usage#images()} counts the images returned.
 */
public record ImageGenerationResponse(long created, String model, List<Image> data, Usage usage, String requestId) {
    public ImageGenerationResponse {
        data = data == null ? List.of() : List.copyOf(data);
    }

    ImageGenerationResponse withRequestId(String requestId) {
        return new ImageGenerationResponse(created, model, data, usage, requestId);
    }

    /**
     * One image: {@code b64Json} is its bytes in standard base64;
     * {@code revisedPrompt}, when not {@code null}, is the prompt the model drew
     * from where it rewrote the request's.
     */
    public record Image(String b64Json, String revisedPrompt) {
        /**
         * The decoded image bytes, in the request's {@code outputFormat}.
         *
         * @throws DecodeException if {@code b64Json} is missing or not valid base64
         */
        public byte[] bytes() {
            if (b64Json == null) {
                throw new DecodeException("the image has no b64_json", null);
            }
            try {
                return Base64.getDecoder().decode(b64Json);
            } catch (IllegalArgumentException error) {
                throw new DecodeException("the image is not valid base64: " + error.getMessage(), error);
            }
        }
    }
}
