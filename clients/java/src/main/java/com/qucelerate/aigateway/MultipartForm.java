package com.qucelerate.aigateway;

import java.io.ByteArrayOutputStream;
import java.math.BigDecimal;
import java.nio.charset.StandardCharsets;
import java.security.SecureRandom;
import java.util.HexFormat;
import java.util.LinkedHashMap;
import java.util.Map;

/**
 * A {@code multipart/form-data} body: text fields and one file part, built once
 * so every attempt of a call sends the same bytes.
 */
final class MultipartForm {
    private static final SecureRandom RANDOM = new SecureRandom();

    final String boundary;
    final byte[] body;

    private MultipartForm(String boundary, byte[] body) {
        this.boundary = boundary;
        this.body = body;
    }

    /** The {@code Content-Type} request header for this form. */
    String contentType() {
        return "multipart/form-data; boundary=" + boundary;
    }

    /** The form of a transcription request, asking for the JSON response. */
    static MultipartForm transcription(TranscriptionRequest request) {
        Map<String, String> fields = new LinkedHashMap<>();
        fields.put("model", request.model());
        if (request.language() != null) {
            fields.put("language", request.language());
        }
        if (request.prompt() != null) {
            fields.put("prompt", request.prompt());
        }
        if (request.temperature() != null) {
            fields.put("temperature", number(request.temperature()));
        }
        if (request.user() != null) {
            fields.put("user", request.user());
        }
        fields.put("response_format", "json");
        return of(fields, request.fileName(), request.file());
    }

    /** A form of {@code fields}, in order, then the file part, under a random boundary found in none of them. */
    static MultipartForm of(Map<String, String> fields, String fileName, byte[] file) {
        String boundary;
        do {
            boundary = randomBoundary();
        } while (occurs(boundary, fields, fileName, file));
        return new MultipartForm(boundary, encode(boundary, fields, fileName, file));
    }

    static String randomBoundary() {
        byte[] bytes = new byte[16];
        RANDOM.nextBytes(bytes);
        return "----gateway-" + HexFormat.of().formatHex(bytes);
    }

    static byte[] encode(String boundary, Map<String, String> fields, String fileName, byte[] file) {
        ByteArrayOutputStream out = new ByteArrayOutputStream(file.length + 512);
        for (Map.Entry<String, String> field : fields.entrySet()) {
            write(out, "--" + boundary + "\r\nContent-Disposition: form-data; name=\"" + field.getKey()
                    + "\"\r\n\r\n" + field.getValue() + "\r\n");
        }
        write(out, "--" + boundary + "\r\nContent-Disposition: form-data; name=\"file\"; filename=\""
                + escapeFileName(fileName) + "\"\r\nContent-Type: application/octet-stream\r\n\r\n");
        out.write(file, 0, file.length);
        write(out, "\r\n--" + boundary + "--\r\n");
        return out.toByteArray();
    }

    /** A file name as the HTML standard's form encoding escapes it: {@code "}, CR and LF. */
    static String escapeFileName(String name) {
        return name.replace("\"", "%22").replace("\r", "%0D").replace("\n", "%0A");
    }

    /** A number in its shortest plain form: {@code 0.5}, {@code 1}, never {@code 5e-1}. */
    static String number(double value) {
        if (!Double.isFinite(value)) {
            throw new ConfigException("not a finite number: " + value);
        }
        return BigDecimal.valueOf(value).stripTrailingZeros().toPlainString();
    }

    private static boolean occurs(String boundary, Map<String, String> fields, String fileName, byte[] file) {
        byte[] needle = boundary.getBytes(StandardCharsets.US_ASCII);
        if (indexOf(file, needle) >= 0 || fileName.contains(boundary)) {
            return true;
        }
        for (Map.Entry<String, String> field : fields.entrySet()) {
            if (field.getValue().contains(boundary)) {
                return true;
            }
        }
        return false;
    }

    static int indexOf(byte[] haystack, byte[] needle) {
        outer:
        for (int start = 0; start <= haystack.length - needle.length; start++) {
            for (int index = 0; index < needle.length; index++) {
                if (haystack[start + index] != needle[index]) {
                    continue outer;
                }
            }
            return start;
        }
        return -1;
    }

    private static void write(ByteArrayOutputStream out, String text) {
        byte[] bytes = text.getBytes(StandardCharsets.UTF_8);
        out.write(bytes, 0, bytes.length);
    }
}
