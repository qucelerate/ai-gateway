package com.qucelerate.aigateway;

import java.util.Arrays;
import java.util.Objects;

/**
 * The body of a transcription call (D-038), sent as a multipart form. {@code file}
 * is the clip: FLAC, MP3, MP4 (M4A), Ogg, WAV or WebM, at most 25 MB, recognised
 * by its bytes, which are sent exactly as given (and not copied, so do not change
 * the array while a call runs). {@code fileName} is sent as the file part's name
 * ({@code audio} when {@code null}); the gateway ignores it. {@code language} is
 * the language spoken as an ISO-639-1 code such as {@code en}, {@code prompt}
 * guides the transcript's style or vocabulary, {@code temperature} is 0 to 1, and
 * {@code user} names the end user where {@code Gateway-End-User} is not sent;
 * leave each {@code null} to send none. The client always asks for the JSON
 * response. A body outside the contract's bounds is refused with
 * {@code audio_request_invalid}; options the route cannot take with
 * {@code audio_options_unsupported}.
 */
public record TranscriptionRequest(
        String model,
        byte[] file,
        String fileName,
        String language,
        String prompt,
        Double temperature,
        String user) {
    /** The file name sent when the caller gives none. */
    public static final String DEFAULT_FILE_NAME = "audio";

    public TranscriptionRequest {
        Objects.requireNonNull(model, "model");
        Objects.requireNonNull(file, "file");
        fileName = fileName == null ? DEFAULT_FILE_NAME : fileName;
    }

    public TranscriptionRequest(String model, byte[] file, String fileName) {
        this(model, file, fileName, null, null, null, null);
    }

    public TranscriptionRequest(String model, byte[] file) {
        this(model, file, null);
    }

    public TranscriptionRequest withFileName(String fileName) {
        return new TranscriptionRequest(model, file, fileName, language, prompt, temperature, user);
    }

    public TranscriptionRequest withLanguage(String language) {
        return new TranscriptionRequest(model, file, fileName, language, prompt, temperature, user);
    }

    public TranscriptionRequest withPrompt(String prompt) {
        return new TranscriptionRequest(model, file, fileName, language, prompt, temperature, user);
    }

    public TranscriptionRequest withTemperature(double temperature) {
        return new TranscriptionRequest(model, file, fileName, language, prompt, temperature, user);
    }

    public TranscriptionRequest withUser(String user) {
        return new TranscriptionRequest(model, file, fileName, language, prompt, temperature, user);
    }

    /** Equal when every field is, the clip compared by its bytes. */
    @Override
    public boolean equals(Object other) {
        return other instanceof TranscriptionRequest that
                && model.equals(that.model)
                && Arrays.equals(file, that.file)
                && fileName.equals(that.fileName)
                && Objects.equals(language, that.language)
                && Objects.equals(prompt, that.prompt)
                && Objects.equals(temperature, that.temperature)
                && Objects.equals(user, that.user);
    }

    @Override
    public int hashCode() {
        return Objects.hash(model, Arrays.hashCode(file), fileName, language, prompt, temperature, user);
    }

    /** The fields, with the clip's length in place of its bytes. */
    @Override
    public String toString() {
        return "TranscriptionRequest[model=" + model + ", file=<" + file.length + " bytes>, fileName=" + fileName
                + ", language=" + language + ", prompt=" + prompt + ", temperature=" + temperature
                + ", user=" + user + "]";
    }
}
