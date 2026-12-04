package com.qucelerate.aigateway;

import com.fasterxml.jackson.annotation.JsonInclude;
import com.fasterxml.jackson.databind.JsonNode;
import java.util.Objects;

/**
 * Structured output (D-040): {@link #jsonSchema(String, String, JsonNode, Boolean)}
 * makes the reply's text JSON matching a schema; {@link #text()} asks for no
 * constraint. A bad format is refused ({@code response_format_invalid}), and a model
 * alias whose route does not take structured output refuses the request
 * ({@code structured_output_unsupported}). The answer comes back as the message's
 * ordinary text.
 *
 * @param type       {@code json_schema} or {@code text}
 * @param jsonSchema a {@code json_schema} format's schema
 */
@JsonInclude(JsonInclude.Include.NON_NULL)
public record ResponseFormat(String type, JsonSchema jsonSchema) {
    public ResponseFormat {
        Objects.requireNonNull(type, "type");
    }

    /**
     * A {@code json_schema} format. {@code name} is 1 to 64 of {@code A-Z a-z 0-9 _ -};
     * {@code schema} is a JSON Schema whose {@code type} is {@code object};
     * {@code description} and {@code strict} may be {@code null}.
     */
    public static ResponseFormat jsonSchema(String name, String description, JsonNode schema, Boolean strict) {
        return new ResponseFormat("json_schema", new JsonSchema(name, description, schema, strict));
    }

    /** A {@code json_schema} format with no description and no {@code strict}. */
    public static ResponseFormat jsonSchema(String name, JsonNode schema) {
        return jsonSchema(name, null, schema, null);
    }

    /** Plain text: no constraint. */
    public static ResponseFormat text() {
        return new ResponseFormat("text", null);
    }

    /** A {@code json_schema} format's name, description, schema and strictness. */
    @JsonInclude(JsonInclude.Include.NON_NULL)
    public record JsonSchema(String name, String description, JsonNode schema, Boolean strict) {
        public JsonSchema {
            Objects.requireNonNull(name, "name");
            Objects.requireNonNull(schema, "schema");
        }
    }
}
