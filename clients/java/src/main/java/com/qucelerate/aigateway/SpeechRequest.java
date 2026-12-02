package com.qucelerate.aigateway;

import com.fasterxml.jackson.annotation.JsonInclude;
import java.util.Objects;

/**
 * The body of a speech call (D-038). {@code input} is the text to speak (1 to
 * 4,096 characters) and {@code voice} one of the provider's ({@code alloy},
 * {@code nova} for OpenAI; {@code Kore}, {@code Puck} for Gemini).
 * {@code instructions} says how to speak ({@code gpt-4o-mini-tts} only),
 * {@code speed} is 0.25 to 4 (OpenAI only), {@code responseFormat} is
 * {@code mp3} (the default), {@code opus}, {@code aac}, {@code flac}, {@code wav}
 * or {@code pcm} (Gemini deployments return {@code wav} or {@code pcm} only), and
 * {@code user} names the end user where {@code Gateway-End-User} is not sent;
 * leave each {@code null} to send none. A body outside the contract's bounds is
 * refused with {@code audio_request_invalid}; options the route cannot take with
 * {@code audio_options_unsupported}.
 */
@JsonInclude(JsonInclude.Include.NON_NULL)
public record SpeechRequest(
        String model,
        String input,
        String voice,
        String instructions,
        Double speed,
        String responseFormat,
        String user) {
    public SpeechRequest {
        Objects.requireNonNull(model, "model");
        Objects.requireNonNull(input, "input");
        Objects.requireNonNull(voice, "voice");
    }

    public SpeechRequest(String model, String input, String voice) {
        this(model, input, voice, null, null, null, null);
    }

    public SpeechRequest withInstructions(String instructions) {
        return new SpeechRequest(model, input, voice, instructions, speed, responseFormat, user);
    }

    public SpeechRequest withSpeed(double speed) {
        return new SpeechRequest(model, input, voice, instructions, speed, responseFormat, user);
    }

    public SpeechRequest withResponseFormat(String responseFormat) {
        return new SpeechRequest(model, input, voice, instructions, speed, responseFormat, user);
    }

    public SpeechRequest withUser(String user) {
        return new SpeechRequest(model, input, voice, instructions, speed, responseFormat, user);
    }
}
