package com.qucelerate.aigateway;

import com.fasterxml.jackson.annotation.JsonInclude;
import java.util.Objects;

/**
 * The body of a realtime client secret mint (D-039). {@code expiresIn} is how
 * many seconds the secret lives unused (10 to 600; {@code null} for the
 * gateway's 60). {@code user} names the end user where {@code Gateway-End-User}
 * is not sent. Fields left {@code null} are not sent. An alias with no realtime
 * route is refused with {@code realtime_unsupported}; a body out of bounds with
 * {@code realtime_request_invalid}.
 */
@JsonInclude(JsonInclude.Include.NON_NULL)
public record RealtimeClientSecretRequest(String model, Integer expiresIn, String user) {
    public RealtimeClientSecretRequest {
        Objects.requireNonNull(model, "model");
    }

    public RealtimeClientSecretRequest(String model) {
        this(model, null, null);
    }

    public RealtimeClientSecretRequest withExpiresIn(int expiresIn) {
        return new RealtimeClientSecretRequest(model, expiresIn, user);
    }

    public RealtimeClientSecretRequest withUser(String user) {
        return new RealtimeClientSecretRequest(model, expiresIn, user);
    }
}
