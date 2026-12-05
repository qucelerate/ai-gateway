package com.qucelerate.aigateway;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertNull;

import java.util.List;
import org.junit.jupiter.api.Test;

class ReasoningEffortTest {
    @Test
    void reasoningEffortGoesOnTheWire() throws Exception {
        ChatRequest request = new ChatRequest("chat-default", List.of(Message.user("Think it through.")))
                .withReasoningEffort(ReasoningEffort.XHIGH);
        assertEquals(
                Json.tree("{\"model\":\"chat-default\",\"messages\":[{\"role\":\"user\",\"content\":\"Think it through.\"}],"
                        + "\"reasoning_effort\":\"xhigh\"}"),
                Json.MAPPER.valueToTree(request));
        assertFalse(Json.MAPPER.valueToTree(new ChatRequest("m", List.of(Message.user("hi")))).has("reasoning_effort"));
        for (ReasoningEffort effort : ReasoningEffort.values()) {
            assertEquals(effort.name().toLowerCase(java.util.Locale.ROOT), Json.MAPPER.valueToTree(effort).asText());
        }
    }

    @Test
    void theRecordKeepsItsConstructorsFromBeforeReasoningEffort() {
        ChatRequest request = new ChatRequest(
                "m", List.of(Message.user("hi")), null, null, List.of(), null, false, ResponseFormat.text());
        assertNull(request.reasoningEffort());
        assertEquals("text", request.responseFormat().type());
        ChatRequest seven = new ChatRequest("m", List.of(Message.user("hi")), null, null, List.of(), null, false);
        assertNull(seven.reasoningEffort());
    }
}
