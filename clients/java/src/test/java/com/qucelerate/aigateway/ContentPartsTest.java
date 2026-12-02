package com.qucelerate.aigateway;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertThrows;

import java.nio.charset.StandardCharsets;
import java.util.List;
import org.junit.jupiter.api.Test;

class ContentPartsTest {
    private static final byte[] PNG = {(byte) 0x89, 'P', 'N', 'G'};

    @Test
    void partsGoOnTheWireAsAContentArray() throws Exception {
        ChatRequest request = new ChatRequest("chat-vision", List.of(
                Message.system("Be brief."),
                Message.userParts(ContentPart.text("What is this?"), ContentPart.image(PNG, "image/png", "low")),
                Message.userParts(List.of(ContentPart.imageUrl("data:image/gif;base64,R0lG", null)))));
        String wire = "{\"model\":\"chat-vision\",\"messages\":[{\"role\":\"system\",\"content\":\"Be brief.\"},"
                + "{\"role\":\"user\",\"content\":[{\"type\":\"text\",\"text\":\"What is this?\"},"
                + "{\"type\":\"image_url\",\"image_url\":{\"url\":\"data:image/png;base64,iVBORw==\",\"detail\":\"low\"}}]},"
                + "{\"role\":\"user\",\"content\":[{\"type\":\"image_url\",\"image_url\":{\"url\":\"data:image/gif;base64,R0lG\"}}]}]}";
        assertEquals(Json.tree(wire), Json.MAPPER.valueToTree(request));
        assertEquals(request, Json.convert(Json.tree(wire), ChatRequest.class));
    }

    @Test
    void stringContentIsUnchanged() throws Exception {
        assertEquals(Json.tree("{\"role\":\"user\",\"content\":\"hi\"}"), Json.MAPPER.valueToTree(Message.user("hi")));
        Message message = new Message("user", "hi", List.of(), null);
        assertEquals(List.of(), message.contentParts());
        assertEquals(Message.user("hi"), message);
        assertEquals(Message.user("hi"), Json.convert(Json.tree("{\"role\":\"user\",\"content\":\"hi\"}"), Message.class));
    }

    @Test
    void dataUrlEncodesBase64() {
        assertEquals("data:image/png;base64,iVBORw==", ContentPart.dataUrl(PNG, "image/png"));
        assertEquals("data:image/webp;base64,Zm9v",
                ContentPart.dataUrl("foo".getBytes(StandardCharsets.US_ASCII), "image/webp"));
        assertThrows(IllegalArgumentException.class, () -> Message.userParts(List.of()));
    }
}
