package com.qucelerate.aigateway;

import static org.junit.jupiter.api.Assertions.assertArrayEquals;
import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertNotEquals;
import static org.junit.jupiter.api.Assertions.assertNotNull;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import com.sun.net.httpserver.HttpExchange;
import java.io.OutputStream;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.concurrent.CompletionException;
import org.junit.jupiter.api.Test;

class AudioTest {
    /** Every byte value, CR, LF and a would-be boundary line among them. */
    static final byte[] CLIP = clip();

    record Seen(String path, String key, String contentType, byte[] body) {}

    static byte[] clip() {
        byte[] head = "RIFF\r\n--\r\n----gateway-\r\n".getBytes(StandardCharsets.US_ASCII);
        byte[] clip = new byte[head.length + 256];
        System.arraycopy(head, 0, clip, 0, head.length);
        for (int value = 0; value < 256; value++) {
            clip[head.length + value] = (byte) value;
        }
        return clip;
    }

    static void reply(HttpExchange exchange, int status, String contentType, byte[] bytes) throws java.io.IOException {
        exchange.getResponseHeaders().set("Content-Type", contentType);
        exchange.sendResponseHeaders(status, bytes.length);
        try (OutputStream out = exchange.getResponseBody()) {
            out.write(bytes);
        }
    }

    static void record(List<Seen> seen, HttpExchange exchange) throws java.io.IOException {
        byte[] body = exchange.getRequestBody().readAllBytes();
        synchronized (seen) {
            seen.add(new Seen(exchange.getRequestURI().getPath(),
                    exchange.getRequestHeaders().getFirst("Idempotency-Key"),
                    exchange.getRequestHeaders().getFirst("Content-Type"), body));
        }
    }

    static String boundary(String contentType) {
        String prefix = "multipart/form-data; boundary=";
        assertTrue(contentType.startsWith(prefix), contentType);
        return contentType.substring(prefix.length());
    }

    @Test
    void theFormHasEveryFieldAndTheClipIntact() {
        TranscriptionRequest request = new TranscriptionRequest("transcribe-default", CLIP, "a\"b\r\nc é.wav")
                .withLanguage("en").withPrompt("Gateway").withTemperature(0.5).withUser("u-1");
        MultipartForm form = MultipartForm.transcription(request);
        String boundary = boundary(form.contentType());
        assertTrue(boundary.matches("----gateway-[0-9a-f]{32}"), boundary);
        List<ConformanceTest.Part> parts = ConformanceTest.parseMultipart(form.body, boundary);
        assertEquals(7, parts.size());
        Map<String, String> fields = new LinkedHashMap<>();
        for (ConformanceTest.Part part : parts.subList(0, 6)) {
            fields.put(part.disposition("name"), new String(part.content(), StandardCharsets.UTF_8));
        }
        assertEquals(Map.of("model", "transcribe-default", "language", "en", "prompt", "Gateway",
                "temperature", "0.5", "user", "u-1", "response_format", "json"), fields);
        ConformanceTest.Part file = parts.get(6);
        assertEquals("file", file.disposition("name"));
        assertEquals("a%22b%0D%0Ac é.wav", file.disposition("filename"));
        assertEquals("application/octet-stream", file.headers().get("content-type"));
        assertArrayEquals(CLIP, file.content());
    }

    @Test
    void theBoundaryIsRandomAndAvoidsTheClip() {
        TranscriptionRequest request = new TranscriptionRequest("m", CLIP);
        assertEquals("audio", request.fileName());
        String first = boundary(MultipartForm.transcription(request).contentType());
        String second = boundary(MultipartForm.transcription(request).contentType());
        assertNotEquals(first, second);
        byte[] taken = (first + "x").getBytes(StandardCharsets.US_ASCII);
        MultipartForm form = MultipartForm.of(Map.of("model", "m"), "audio", taken);
        assertEquals(-1, MultipartForm.indexOf(taken, form.boundary.getBytes(StandardCharsets.US_ASCII)));
    }

    @Test
    void numbersAreInTheirShortestForm() {
        assertEquals("0.5", MultipartForm.number(0.5));
        assertEquals("1", MultipartForm.number(1.0));
        assertEquals("0", MultipartForm.number(0.0));
        assertEquals("0.00001", MultipartForm.number(0.00001));
        assertThrows(ConfigException.class, () -> MultipartForm.number(Double.NaN));
    }

    @Test
    void requestsCompareTheirBytes() {
        TranscriptionRequest a = new TranscriptionRequest("m", new byte[] {1, 2}, "x.wav");
        assertEquals(a, new TranscriptionRequest("m", new byte[] {1, 2}, "x.wav"));
        assertEquals(a.hashCode(), new TranscriptionRequest("m", new byte[] {1, 2}, "x.wav").hashCode());
        assertNotEquals(a, new TranscriptionRequest("m", new byte[] {1, 3}, "x.wav"));
        assertFalse(a.toString().contains("[1, 2]"));
        SpeechResponse speech = new SpeechResponse(new byte[] {7}, "audio/mpeg", null, "r");
        assertEquals(speech, new SpeechResponse(new byte[] {7}, "audio/mpeg", null, "r"));
        assertNotEquals(speech, new SpeechResponse(new byte[] {8}, "audio/mpeg", null, "r"));
    }

    @Test
    void transcriptionPostsTheSameFormOnEveryAttempt() throws Exception {
        List<Seen> seen = new ArrayList<>();
        GatewayClientTest.withServer(exchange -> {
            record(seen, exchange);
            int index;
            synchronized (seen) {
                index = seen.size();
            }
            if (index == 1) {
                exchange.getResponseHeaders().set("Retry-After", "0");
                reply(exchange, 429, "application/problem+json",
                        "{\"code\":\"rate_limit_exceeded\",\"status\":429}".getBytes(StandardCharsets.UTF_8));
                return;
            }
            exchange.getResponseHeaders().set("X-Request-Id", "req-tr");
            reply(exchange, 200, "application/json", ("{\"text\":\"Hi.\",\"usage\":{\"input_tokens\":null,"
                    + "\"audio_seconds\":3,\"quality\":\"exact\",\"completeness\":\"complete\"}}")
                    .getBytes(StandardCharsets.UTF_8));
        }, url -> {
            GatewayClient client = GatewayClientTest.client(url).sleeper(duration ->
                    java.util.concurrent.CompletableFuture.completedFuture(null)).build();
            TranscriptionResponse response = client.audioTranscriptions(
                    new TranscriptionRequest("transcribe-default", CLIP, "clip.wav"));
            assertEquals("Hi.", response.text());
            assertEquals("req-tr", response.requestId());
            assertEquals(3L, response.usage().audioSeconds());
            assertNull(response.usage().inputTokens());

            TranscriptionResponse async = client.audioTranscriptionsAsync(
                    new TranscriptionRequest("transcribe-default", CLIP), CallOptions.idempotencyKey("tr-1")).join();
            assertEquals("Hi.", async.text());

            assertEquals(3, seen.size());
            for (Seen one : seen) {
                assertEquals("/api/inference/v1/audio/transcriptions", one.path());
                assertNotNull(one.key());
            }
            assertEquals(seen.get(0).key(), seen.get(1).key());
            assertEquals(seen.get(0).contentType(), seen.get(1).contentType());
            assertArrayEquals(seen.get(0).body(), seen.get(1).body());
            assertEquals("tr-1", seen.get(2).key());
            List<ConformanceTest.Part> parts =
                    ConformanceTest.parseMultipart(seen.get(2).body(), boundary(seen.get(2).contentType()));
            assertEquals("audio", parts.get(parts.size() - 1).disposition("filename"));
            assertArrayEquals(CLIP, parts.get(parts.size() - 1).content());
        });
    }

    @Test
    void speechReturnsTheBytesTypeAndHeaderUsage() throws Exception {
        byte[] audio = {(byte) 0xff, (byte) 0xfb, 0, '\r', '\n'};
        List<Seen> seen = new ArrayList<>();
        GatewayClientTest.withServer(exchange -> {
            record(seen, exchange);
            exchange.getResponseHeaders().set("X-Request-Id", "req-sp");
            exchange.getResponseHeaders().set("X-Gateway-Usage-Characters", "13");
            exchange.getResponseHeaders().set("X-Gateway-Usage-Input-Tokens", "not a number");
            exchange.getResponseHeaders().set("X-Gateway-Usage-Quality", "exact");
            reply(exchange, 200, "audio/mpeg", audio);
        }, url -> {
            GatewayClient client = GatewayClientTest.client(url).build();
            SpeechRequest request = new SpeechRequest("speech-default", "Hello.", "alloy")
                    .withSpeed(1.5).withResponseFormat("mp3");
            SpeechResponse response = client.audioSpeech(request);
            assertArrayEquals(audio, response.audio());
            assertEquals("audio/mpeg", response.contentType());
            assertEquals("req-sp", response.requestId());
            assertEquals(new Usage(null, null, null, null, null, "exact", null, null, null, null, null, 13L),
                    response.usage());
            assertEquals(response, client.audioSpeechAsync(request).join());
            assertEquals("/api/inference/v1/audio/speech", seen.get(0).path());
            assertEquals("application/json", seen.get(0).contentType());
            assertEquals(Json.tree("{\"model\":\"speech-default\",\"input\":\"Hello.\",\"voice\":\"alloy\","
                    + "\"speed\":1.5,\"response_format\":\"mp3\"}"), Json.MAPPER.readTree(seen.get(0).body()));
        });
    }

    @Test
    void speechWithoutUsageHeadersHasNullUsage() throws Exception {
        GatewayClientTest.withServer(exchange -> reply(exchange, 200, "audio/wav", new byte[] {1}), url -> {
            SpeechResponse response = GatewayClientTest.client(url).build()
                    .audioSpeech(new SpeechRequest("speech-default", "Hi.", "nova"));
            assertNull(response.usage());
            assertArrayEquals(new byte[] {1}, response.audio());
        });
    }

    @Test
    void aSpeechProblemIsAProblemExceptionNotAudio() throws Exception {
        GatewayClientTest.withServer(exchange -> reply(exchange, 422, "application/problem+json",
                ("{\"code\":\"audio_options_unsupported\",\"status\":422,\"request_id\":\"req-422\"}")
                        .getBytes(StandardCharsets.UTF_8)), url -> {
            GatewayClient client = GatewayClientTest.client(url).build();
            SpeechRequest request = new SpeechRequest("speech-gemini", "Hi.", "Kore").withResponseFormat("mp3");
            ProblemException error = assertThrows(ProblemException.class, () -> client.audioSpeech(request));
            assertEquals(422, error.status());
            assertEquals("audio_options_unsupported", error.code());
            assertEquals("req-422", error.requestId());
            CompletionException async = assertThrows(CompletionException.class,
                    () -> client.audioSpeechAsync(request).join());
            assertTrue(async.getCause() instanceof ProblemException);
        });
    }

    @Test
    void theAudioPartIsBase64InputAudio() throws Exception {
        ChatRequest request = new ChatRequest("chat-audio", List.of(Message.userParts(
                ContentPart.text("What is said?"), ContentPart.audio(new byte[] {'R', 'I', 'F', 'F'}, "wav"))));
        String wire = "{\"model\":\"chat-audio\",\"messages\":[{\"role\":\"user\",\"content\":["
                + "{\"type\":\"text\",\"text\":\"What is said?\"},"
                + "{\"type\":\"input_audio\",\"input_audio\":{\"data\":\"UklGRg==\",\"format\":\"wav\"}}]}]}";
        assertEquals(Json.tree(wire), Json.MAPPER.valueToTree(request));
        assertEquals(request, Json.convert(Json.tree(wire), ChatRequest.class));
        assertEquals(ContentPart.inputAudio("UklGRg==", "wav"),
                ContentPart.audio("RIFF".getBytes(StandardCharsets.US_ASCII), "wav"));
    }

    @Test
    void usageDecodesTheAudioCounts() throws Exception {
        Usage usage = Json.convert(Json.tree("{\"input_tokens\":40,\"audio_input_tokens\":38,"
                + "\"audio_output_tokens\":5,\"audio_seconds\":3,\"characters\":13}"), Usage.class);
        assertEquals(38L, usage.audioInputTokens());
        assertEquals(5L, usage.audioOutputTokens());
        assertEquals(3L, usage.audioSeconds());
        assertEquals(13L, usage.characters());
        assertNull(new Usage(1L, 2L, null, null, null, "exact", "complete", 1L).audioSeconds());
    }
}
