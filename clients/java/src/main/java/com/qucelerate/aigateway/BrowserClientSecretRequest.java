package com.qucelerate.aigateway;

import com.fasterxml.jackson.annotation.JsonInclude;
import java.util.Objects;

/**
 * The body of a browser client secret mint (D-042). {@code origin} is the
 * page's origin exactly as its browser sends it ({@code https://app.example.com},
 * {@code http://localhost:5173}: no path or trailing slash); {@code null}
 * (not sent) mints a server's secret, for Gemini Live from Node where the key
 * goes in the URL, which the gateway takes only from requests with no
 * {@code Origin} header. {@code expiresIn}
 * is how many seconds the secret lives (60 to 3600; {@code null} for the
 * gateway's 600). {@code user} names the end user where {@code Gateway-End-User}
 * is not sent; the page cannot change it. Fields left {@code null} are not
 * sent. A bad origin or {@code expiresIn} is refused with
 * {@code invalid_request_body}; an alias the key may not call with
 * {@code model_unavailable}.
 */
@JsonInclude(JsonInclude.Include.NON_NULL)
public record BrowserClientSecretRequest(String model, String origin, Integer expiresIn, String user) {
    public BrowserClientSecretRequest {
        Objects.requireNonNull(model, "model");
    }

    /** A server's secret: no origin. */
    public BrowserClientSecretRequest(String model) {
        this(model, null, null, null);
    }

    public BrowserClientSecretRequest(String model, String origin) {
        this(model, origin, null, null);
    }

    public BrowserClientSecretRequest withExpiresIn(int expiresIn) {
        return new BrowserClientSecretRequest(model, origin, expiresIn, user);
    }

    public BrowserClientSecretRequest withUser(String user) {
        return new BrowserClientSecretRequest(model, origin, expiresIn, user);
    }
}
