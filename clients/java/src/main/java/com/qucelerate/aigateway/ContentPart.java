package com.qucelerate.aigateway;

import com.fasterxml.jackson.annotation.JsonInclude;
import java.util.Base64;
import java.util.Objects;

/**
 * One part of a user message's content (D-036, D-038), OpenAI-shaped: text
 * ({@code type} {@code text}), an image ({@code type} {@code image_url}) or an audio
 * clip ({@code type} {@code input_audio}). Text parts are joined with newlines. An
 * image goes inline as a base64 {@code data:} URL (PNG, JPEG, GIF or WebP, at most
 * 3.75 MB decoded and 8,000 pixels a side, at most 20 per request); the gateway
 * never fetches URLs. A clip goes inline as base64 WAV or MP3 (at most 25 MB
 * decoded, at most 4 per request).
 *
 * @param type       {@code text}, {@code image_url} or {@code input_audio}
 * @param text       a text part's text
 * @param imageUrl   an image part's image
 * @param inputAudio an audio part's clip
 */
@JsonInclude(JsonInclude.Include.NON_NULL)
public record ContentPart(String type, String text, ImageUrl imageUrl, InputAudio inputAudio) {
    public ContentPart {
        Objects.requireNonNull(type, "type");
    }

    public static ContentPart text(String text) {
        return new ContentPart("text", Objects.requireNonNull(text, "text"), null, null);
    }

    /** An image part from a {@code data:} URL you built; {@code detail} may be {@code null}. */
    public static ContentPart imageUrl(String url, String detail) {
        return new ContentPart("image_url", null, new ImageUrl(url, detail), null);
    }

    /**
     * An image part from the image's bytes and media type ({@code image/png},
     * {@code image/jpeg}, {@code image/gif} or {@code image/webp}), sent as a base64
     * {@code data:} URL; {@code detail} may be {@code null}.
     */
    public static ContentPart image(byte[] data, String mediaType, String detail) {
        return imageUrl(dataUrl(data, mediaType), detail);
    }

    /**
     * An audio part from a clip you base64-encoded (no {@code data:} prefix);
     * {@code format} is {@code wav} or {@code mp3} and must match the clip's bytes.
     */
    public static ContentPart inputAudio(String data, String format) {
        return new ContentPart("input_audio", null, null, new InputAudio(data, format));
    }

    /**
     * An audio part from the clip's bytes and its format ({@code wav} or
     * {@code mp3}), sent as base64 (D-038). A model alias whose deployments do not
     * all take audio refuses the request ({@code audio_input_unsupported}).
     */
    public static ContentPart audio(byte[] data, String format) {
        return inputAudio(Base64.getEncoder().encodeToString(Objects.requireNonNull(data, "data")), format);
    }

    /** {@code data:<mediaType>;base64,<data>}, the form an image part's URL takes. */
    public static String dataUrl(byte[] data, String mediaType) {
        Objects.requireNonNull(mediaType, "mediaType");
        return "data:" + mediaType + ";base64," + Base64.getEncoder().encodeToString(Objects.requireNonNull(data, "data"));
    }

    /**
     * An image part's image.
     *
     * @param url    a base64 {@code data:} URL whose declared type matches the image's bytes
     * @param detail {@code auto}, {@code low} or {@code high}, read by OpenAI-family
     *               providers only; {@code null} sends none
     */
    @JsonInclude(JsonInclude.Include.NON_NULL)
    public record ImageUrl(String url, String detail) {
        public ImageUrl {
            Objects.requireNonNull(url, "url");
        }
    }

    /**
     * An audio part's clip.
     *
     * @param data   the clip's bytes in standard base64, without a {@code data:} prefix
     * @param format {@code wav} or {@code mp3}
     */
    public record InputAudio(String data, String format) {
        public InputAudio {
            Objects.requireNonNull(data, "data");
            Objects.requireNonNull(format, "format");
        }
    }
}
