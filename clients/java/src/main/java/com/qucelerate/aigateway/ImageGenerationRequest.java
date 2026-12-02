package com.qucelerate.aigateway;

import com.fasterxml.jackson.annotation.JsonInclude;
import java.util.Objects;

/**
 * The body of an image generation call (D-037). {@code n} (1 to 4) defaults to
 * one image. {@code size} and {@code quality} are in the provider's own terms
 * ({@code 1024x1024}, {@code 16:9}, {@code high}, {@code 2K}) and must be ones
 * the model alias's route lists; leave them {@code null} for the route's
 * default. {@code outputFormat} is {@code png} (the default), {@code jpeg} or
 * {@code webp}. {@code user} names the end user where {@code Gateway-End-User}
 * is not sent. A body outside these bounds is refused with
 * {@code image_request_invalid}; options the route cannot make with
 * {@code image_options_unsupported}.
 */
@JsonInclude(JsonInclude.Include.NON_NULL)
public record ImageGenerationRequest(
        String model,
        String prompt,
        Integer n,
        String size,
        String quality,
        String outputFormat,
        String user) {
    public ImageGenerationRequest {
        Objects.requireNonNull(model, "model");
        Objects.requireNonNull(prompt, "prompt");
    }

    public ImageGenerationRequest(String model, String prompt) {
        this(model, prompt, null, null, null, null, null);
    }

    public ImageGenerationRequest withN(int n) {
        return new ImageGenerationRequest(model, prompt, n, size, quality, outputFormat, user);
    }

    public ImageGenerationRequest withSize(String size) {
        return new ImageGenerationRequest(model, prompt, n, size, quality, outputFormat, user);
    }

    public ImageGenerationRequest withQuality(String quality) {
        return new ImageGenerationRequest(model, prompt, n, size, quality, outputFormat, user);
    }

    public ImageGenerationRequest withOutputFormat(String outputFormat) {
        return new ImageGenerationRequest(model, prompt, n, size, quality, outputFormat, user);
    }

    public ImageGenerationRequest withUser(String user) {
        return new ImageGenerationRequest(model, prompt, n, size, quality, outputFormat, user);
    }
}
