package com.qucelerate.aigateway;

import com.fasterxml.jackson.annotation.JsonValue;

/**
 * How hard a reasoning model thinks before it answers (D-041), sent as
 * {@code reasoning_effort}. Providers and models take different levels: a model
 * alias whose route does not take the level refuses the request
 * ({@code reasoning_effort_unsupported}).
 */
public enum ReasoningEffort {
    NONE("none"),
    MINIMAL("minimal"),
    LOW("low"),
    MEDIUM("medium"),
    HIGH("high"),
    XHIGH("xhigh"),
    MAX("max");

    private final String wire;

    ReasoningEffort(String wire) {
        this.wire = wire;
    }

    /** The level as the gateway names it. */
    @JsonValue
    public String wire() {
        return wire;
    }
}
