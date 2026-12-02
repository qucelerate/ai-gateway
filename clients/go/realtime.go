package gateway

import (
	"context"
	"encoding/json"
	"fmt"
	"net/http"
	"net/url"
	"strings"
)

const (
	realtimePath              = "/api/inference/v1/realtime"
	realtimeClientSecretsPath = "/api/inference/v1/realtime/client_secrets"
	// RealtimeSubprotocol is the WebSocket subprotocol a realtime session
	// offers.
	RealtimeSubprotocol = "realtime"
	// RealtimeSecretSubprotocolPrefix prefixes a client secret offered as a
	// WebSocket subprotocol.
	RealtimeSecretSubprotocolPrefix = "gateway-client-secret."
)

// RealtimeClientSecretRequest asks for a single-use realtime client secret
// (D-039).
type RealtimeClientSecretRequest struct {
	// Model is the model alias the secret opens a session on.
	Model string `json:"model"`
	// ExpiresIn is how many seconds the secret lives unused, 10 to 600; 0
	// leaves it to the gateway (60).
	ExpiresIn int `json:"expires_in,omitempty"`
	// User is the end user the session is for, used where no
	// Gateway-End-User header is sent.
	User string `json:"user,omitempty"`
}

// RealtimeClientSecret is a minted client secret. Hand Value to the browser,
// which offers it with RealtimeSubprotocols; it opens one session.
type RealtimeClientSecret struct {
	// Value is the secret (gwrt_...), shown once.
	Value string `json:"value"`
	// ExpiresAt is when the secret expires unused, in Unix seconds.
	ExpiresAt int64 `json:"expires_at"`
	// Model is the model alias it is bound to.
	Model string `json:"model"`
	// RequestID is the X-Request-Id response header.
	RequestID string `json:"request_id,omitempty"`
}

// String redacts the secret.
func (s RealtimeClientSecret) String() string {
	return fmt.Sprintf("gateway.RealtimeClientSecret{Value: <redacted>, ExpiresAt: %d, Model: %q, RequestID: %q}",
		s.ExpiresAt, s.Model, s.RequestID)
}

// GoString redacts the secret from %#v.
func (s RealtimeClientSecret) GoString() string { return s.String() }

// RealtimeClientSecret mints a single-use secret a browser opens one realtime
// session with (D-039), since a browser cannot set headers on a WebSocket.
// The call takes no Idempotency-Key, so WithIdempotencyKey has no effect: a
// retry only mints another secret, and an unused one expires. It is retried
// on the same codes as every call. An alias with no realtime route fails with
// the realtime_unsupported problem (404).
func (c *Client) RealtimeClientSecret(ctx context.Context, request RealtimeClientSecretRequest, options ...CallOption) (*RealtimeClientSecret, error) {
	body, err := json.Marshal(request)
	if err != nil {
		return nil, fmt.Errorf("%w: %v", ErrConfig, err)
	}
	var out RealtimeClientSecret
	header, err := c.plain(ctx, http.MethodPost, realtimeClientSecretsPath, "application/json", body, false, withoutKey(options), &out)
	if err != nil {
		return nil, err
	}
	out.RequestID = header.Get("X-Request-Id")
	return &out, nil
}

// withoutKey drops any Idempotency-Key a caller passed, which a keyless call
// neither sends nor checks.
func withoutKey(options []CallOption) []CallOption {
	return append(append([]CallOption(nil), options...), func(o *callOptions) { o.idempotencyKey = "" })
}

// RealtimeURL is the WebSocket URL of a realtime session on a model alias:
// the base URL with https as wss (http as ws).
func (c *Client) RealtimeURL(model string) string {
	// NewClient accepted only http and https, in any case.
	scheme, rest, _ := strings.Cut(c.baseURL, "://")
	if strings.EqualFold(scheme, "https") {
		scheme = "wss"
	} else {
		scheme = "ws"
	}
	return scheme + "://" + rest + realtimePath + "?" + url.Values{"model": {model}}.Encode()
}

// RealtimeHeader is the header a server-side realtime session dials with:
// the API key as a bearer. Never send it to a browser; mint a secret instead.
func (c *Client) RealtimeHeader() http.Header {
	return http.Header{"Authorization": {"Bearer " + c.apiKey}}
}

// RealtimeSubprotocols are the WebSocket subprotocols a session opened with a
// client secret offers: realtime, and gateway-client-secret.<secret>.
func RealtimeSubprotocols(secret string) []string {
	return []string{RealtimeSubprotocol, RealtimeSecretSubprotocolPrefix + secret}
}
