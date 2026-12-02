package com.qucelerate.aigateway;

import com.fasterxml.jackson.annotation.JsonCreator;
import com.fasterxml.jackson.annotation.JsonValue;
import com.fasterxml.jackson.core.type.TypeReference;
import com.fasterxml.jackson.databind.JsonNode;
import java.io.IOException;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.Objects;

/**
 * One message of a chat request.
 *
 * @param role         {@code system}, {@code developer}, {@code user}, {@code assistant} or {@code tool}
 * @param content      the message text; {@code null} only on an assistant message that calls tools,
 *                     or when {@code contentParts} is not empty
 * @param toolCalls    an assistant message's calls, sent back unchanged before their results
 * @param toolCallId   a tool message's: the id of the call it answers
 * @param contentParts a user message's content as parts, text, images and audio (D-036, D-038), sent as the
 *                     content array in place of {@code content} when not empty
 */
public record Message(
        String role, String content, List<ToolCall> toolCalls, String toolCallId, List<ContentPart> contentParts) {
    public Message {
        Objects.requireNonNull(role, "role");
        toolCalls = toolCalls == null ? List.of() : List.copyOf(toolCalls);
        contentParts = contentParts == null ? List.of() : List.copyOf(contentParts);
        if (content == null && toolCalls.isEmpty() && contentParts.isEmpty()) {
            throw new NullPointerException("content");
        }
    }

    public Message(String role, String content, List<ToolCall> toolCalls, String toolCallId) {
        this(role, content, toolCalls, toolCallId, List.of());
    }

    public Message(String role, String content) {
        this(role, content, List.of(), null);
    }

    public static Message system(String content) {
        return new Message("system", content);
    }

    public static Message developer(String content) {
        return new Message("developer", content);
    }

    public static Message user(String content) {
        return new Message("user", content);
    }

    /**
     * A user message made of parts, text, images and audio clips (D-036, D-038). A
     * model alias whose deployments do not all take images refuses the request
     * ({@code images_unsupported}); one that does not all take audio,
     * ({@code audio_input_unsupported}).
     */
    public static Message userParts(List<ContentPart> parts) {
        if (Objects.requireNonNull(parts, "parts").isEmpty()) {
            throw new IllegalArgumentException("a message needs at least one content part");
        }
        return new Message("user", null, List.of(), null, parts);
    }

    /** {@link #userParts(List)} from parts given in order. */
    public static Message userParts(ContentPart... parts) {
        return userParts(List.of(parts));
    }

    public static Message assistant(String content) {
        return new Message("assistant", content);
    }

    /** The assistant's turn that called {@code toolCalls}; {@code content} may be {@code null}. */
    public static Message assistant(String content, List<ToolCall> toolCalls) {
        return new Message("assistant", content, toolCalls, null);
    }

    /** A tool's result, answering the call whose id is {@code toolCallId}. */
    public static Message tool(String toolCallId, String content) {
        return new Message("tool", content, List.of(), Objects.requireNonNull(toolCallId, "toolCallId"));
    }

    @JsonValue
    Map<String, Object> toJson() {
        Map<String, Object> wire = new LinkedHashMap<>();
        wire.put("role", role);
        wire.put("content", contentParts.isEmpty() ? content : contentParts);
        if (!toolCalls.isEmpty()) {
            wire.put("tool_calls", toolCalls);
        }
        if (toolCallId != null) {
            wire.put("tool_call_id", toolCallId);
        }
        return wire;
    }

    /** Reads {@code content} as a string, {@code null}, or an array of content parts. */
    @JsonCreator(mode = JsonCreator.Mode.DELEGATING)
    static Message fromJson(JsonNode node) throws IOException {
        JsonNode content = node.path("content");
        JsonNode toolCallId = node.path("tool_call_id");
        List<ToolCall> toolCalls = node.hasNonNull("tool_calls")
                ? Json.MAPPER.readerFor(new TypeReference<List<ToolCall>>() {}).readValue(node.get("tool_calls"))
                : List.of();
        List<ContentPart> parts = content.isArray()
                ? Json.MAPPER.readerFor(new TypeReference<List<ContentPart>>() {}).readValue(content)
                : List.of();
        return new Message(
                node.path("role").textValue(),
                content.isTextual() ? content.textValue() : null,
                toolCalls,
                toolCallId.isTextual() ? toolCallId.textValue() : null,
                parts);
    }
}
