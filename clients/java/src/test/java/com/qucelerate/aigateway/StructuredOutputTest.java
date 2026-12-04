package com.qucelerate.aigateway;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertNull;

import java.util.List;
import org.junit.jupiter.api.Test;

class StructuredOutputTest {
    @Test
    void responseFormatGoesOnTheWire() throws Exception {
        String schema = "{\"type\":\"object\",\"properties\":{\"colour\":{\"type\":\"string\"}}}";
        ChatRequest request = new ChatRequest("chat-default", List.of(Message.user("Name a colour.")))
                .withResponseFormat(ResponseFormat.jsonSchema("colour", "One colour", Json.tree(schema), true));
        assertEquals(
                Json.tree("{\"model\":\"chat-default\",\"messages\":[{\"role\":\"user\",\"content\":\"Name a colour.\"}],"
                        + "\"response_format\":{\"type\":\"json_schema\",\"json_schema\":{\"name\":\"colour\","
                        + "\"description\":\"One colour\",\"schema\":" + schema + ",\"strict\":true}}}"),
                Json.MAPPER.valueToTree(request));
        assertEquals(
                Json.tree("{\"type\":\"json_schema\",\"json_schema\":{\"name\":\"colour\",\"schema\":{\"type\":\"object\"}}}"),
                Json.MAPPER.valueToTree(ResponseFormat.jsonSchema("colour", Json.tree("{\"type\":\"object\"}"))));
        assertEquals(Json.tree("{\"type\":\"text\"}"), Json.MAPPER.valueToTree(ResponseFormat.text()));
        assertFalse(Json.MAPPER.valueToTree(new ChatRequest("m", List.of(Message.user("hi")))).has("response_format"));
    }

    @Test
    void theRecordKeepsItsConstructorFromBeforeResponseFormat() {
        ChatRequest request = new ChatRequest("m", List.of(Message.user("hi")), null, null, List.of(), null, false);
        assertNull(request.responseFormat());
        assertEquals(false, request.parallelToolCalls());
    }
}
