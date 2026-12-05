package gateway

import (
	"context"
	"encoding/json"
	"fmt"
	"net/http"
)

const browserClientSecretsPath = "/api/inference/v1/client_secrets"

// BrowserClientSecretRequest asks for a browser client secret (D-042).
type BrowserClientSecretRequest struct {
	// Model is the model alias the page may call with the secret.
	Model string `json:"model"`
	// Origin is the page's origin exactly as its browser sends it:
	// "https://app.example.com" or "http://localhost:5173", with no path or
	// trailing slash. The secret is taken only from there. Empty leaves it out:
	// the secret is then a server's secret (Gemini Live from Node, where the
	// key goes in the URL), taken only from requests with no Origin header.
	Origin string `json:"origin,omitempty"`
	// ExpiresIn is how many seconds the secret lives, 60 to 3600; 0 leaves it
	// to the gateway (600).
	ExpiresIn int `json:"expires_in,omitempty"`
	// User is the end user the page's calls are for, used where no
	// Gateway-End-User header is sent. The page cannot change it.
	User string `json:"user,omitempty"`
}

// BrowserClientSecret is a minted browser client secret. Hand Value to the
// page, which sends it as its key with Google's @google/genai SDK against the
// gateway's Gemini API endpoints until ExpiresAt.
type BrowserClientSecret struct {
	// Value is the secret (gwbs_...), shown once.
	Value string `json:"value"`
	// ExpiresAt is when the secret expires, in Unix seconds.
	ExpiresAt int64 `json:"expires_at"`
	// Model is the model alias it is bound to.
	Model string `json:"model"`
	// Origin is the origin it may be sent from; empty (null on the wire) for
	// a server's secret.
	Origin string `json:"origin"`
	// RequestID is the X-Request-Id response header.
	RequestID string `json:"request_id,omitempty"`
}

// String redacts the secret.
func (s BrowserClientSecret) String() string {
	return fmt.Sprintf("gateway.BrowserClientSecret{Value: <redacted>, ExpiresAt: %d, Model: %q, Origin: %q, RequestID: %q}",
		s.ExpiresAt, s.Model, s.Origin, s.RequestID)
}

// GoString redacts the secret from %#v.
func (s BrowserClientSecret) GoString() string { return s.String() }

// BrowserClientSecret mints a secret a web page at request.Origin sends as
// its key to call request.Model through the gateway's Gemini API endpoints
// (D-042), so the page never holds a gateway key. Call it from your server: a
// request carrying an Origin header fails with the browser_credential_refused
// problem (403). The call takes no Idempotency-Key, so WithIdempotencyKey has
// no effect: a retry only mints another secret. It is retried on the same
// codes as every call. A bad origin or expires_in fails with
// invalid_request_body (400), an alias the key may not call with
// model_unavailable (404).
func (c *Client) BrowserClientSecret(ctx context.Context, request BrowserClientSecretRequest, options ...CallOption) (*BrowserClientSecret, error) {
	body, err := json.Marshal(request)
	if err != nil {
		return nil, fmt.Errorf("%w: %v", ErrConfig, err)
	}
	var out BrowserClientSecret
	header, err := c.plain(ctx, http.MethodPost, browserClientSecretsPath, "application/json", body, false, withoutKey(options), &out)
	if err != nil {
		return nil, err
	}
	out.RequestID = header.Get("X-Request-Id")
	return &out, nil
}
