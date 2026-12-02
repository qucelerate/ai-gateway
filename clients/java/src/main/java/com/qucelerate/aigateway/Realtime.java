package com.qucelerate.aigateway;

import java.net.URI;
import java.net.URLEncoder;
import java.nio.charset.StandardCharsets;
import java.util.List;
import java.util.Objects;

/** Realtime voice (D-039): where the session lives and how it is opened. */
final class Realtime {
    static final String CLIENT_SECRETS_PATH = "/api/inference/v1/realtime/client_secrets";
    static final String PATH = "/api/inference/v1/realtime";
    static final String SUBPROTOCOL = "realtime";
    static final String SECRET_PREFIX = "gateway-client-secret.";

    private Realtime() {}

    static URI uri(String baseUrl, String model) {
        Objects.requireNonNull(model, "model");
        if (model.isEmpty()) {
            throw new ConfigException("a model alias is required");
        }
        String base;
        if (baseUrl.startsWith("https://")) {
            base = "wss://" + baseUrl.substring("https://".length());
        } else if (baseUrl.startsWith("http://")) {
            base = "ws://" + baseUrl.substring("http://".length());
        } else {
            throw new ConfigException("base URL must be http or https: " + baseUrl);
        }
        return URI.create(base + PATH + "?model="
                + URLEncoder.encode(model, StandardCharsets.UTF_8).replace("+", "%20"));
    }

    static List<String> subprotocols(String secret) {
        Objects.requireNonNull(secret, "secret");
        // A subprotocol is an HTTP token: a secret with other characters
        // could never be offered, so refuse it here rather than at the upgrade.
        if (secret.isEmpty() || !secret.matches("[!#$%&'*+.^_`|~0-9A-Za-z-]+")) {
            throw new ConfigException("not a realtime client secret");
        }
        return List.of(SUBPROTOCOL, SECRET_PREFIX + secret);
    }
}
