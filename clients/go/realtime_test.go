package gateway

import (
	"context"
	"encoding/json"
	"fmt"
	"io"
	"net/http"
	"net/http/httptest"
	"reflect"
	"strings"
	"testing"
)

func TestRealtimeURLSwapsTheScheme(t *testing.T) {
	for base, want := range map[string]string{
		"https://gateway.example.com":      "wss://gateway.example.com/api/inference/v1/realtime?model=voice",
		"http://localhost:8080/":           "ws://localhost:8080/api/inference/v1/realtime?model=voice",
		"HTTPS://gateway.example.com/gw":   "wss://gateway.example.com/gw/api/inference/v1/realtime?model=voice",
		"http://127.0.0.1:9/prefix/inner/": "ws://127.0.0.1:9/prefix/inner/api/inference/v1/realtime?model=voice",
	} {
		client, err := NewClient(base, "gw_test")
		if err != nil {
			t.Fatal(err)
		}
		if got := client.RealtimeURL("voice"); got != want {
			t.Errorf("%s: got %s, want %s", base, got, want)
		}
	}
}

func TestRealtimeURLEscapesTheAlias(t *testing.T) {
	client, _ := NewClient("https://gateway.example.com", "gw_test")
	want := "wss://gateway.example.com/api/inference/v1/realtime?model=a+b%26c%3Dd%2Fe"
	if got := client.RealtimeURL("a b&c=d/e"); got != want {
		t.Errorf("got %s, want %s", got, want)
	}
}

func TestRealtimeHeaderAndSubprotocols(t *testing.T) {
	client, _ := NewClient("https://gateway.example.com", "gw_test")
	if got := client.RealtimeHeader().Get("Authorization"); got != "Bearer gw_test" {
		t.Errorf("authorization %q", got)
	}
	want := []string{"realtime", "gateway-client-secret.gwrt_abc"}
	if got := RealtimeSubprotocols("gwrt_abc"); !reflect.DeepEqual(got, want) {
		t.Errorf("subprotocols %v", got)
	}
}

func TestRealtimeClientSecretIsRedacted(t *testing.T) {
	secret := &RealtimeClientSecret{Value: "gwrt_secret", ExpiresAt: 1, Model: "voice"}
	for _, text := range []string{fmt.Sprint(secret), fmt.Sprintf("%v", *secret), fmt.Sprintf("%+v", secret), fmt.Sprintf("%#v", secret)} {
		if strings.Contains(text, "gwrt_secret") {
			t.Errorf("leaked: %s", text)
		}
	}
}

func TestRealtimeClientSecretSendsNoKeyEvenWhenGiven(t *testing.T) {
	var header http.Header
	var body map[string]any
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		header = r.Header.Clone()
		raw, _ := io.ReadAll(r.Body)
		_ = json.Unmarshal(raw, &body)
		w.Header().Set("Content-Type", "application/json")
		w.Header().Set("X-Request-Id", "req-1")
		_, _ = w.Write([]byte(`{"value":"gwrt_x","expires_at":42,"model":"voice","extra":true}`))
	}))
	defer server.Close()
	client, _ := NewClient(server.URL, "gw_test")
	secret, err := client.RealtimeClientSecret(context.Background(), RealtimeClientSecretRequest{Model: "voice"},
		WithIdempotencyKey("mine"), WithRequestID("mine-1"))
	if err != nil {
		t.Fatal(err)
	}
	if _, ok := header["Idempotency-Key"]; ok {
		t.Error("an Idempotency-Key was sent")
	}
	if header.Get("X-Request-Id") != "mine-1" {
		t.Errorf("request id %q", header.Get("X-Request-Id"))
	}
	if !reflect.DeepEqual(body, map[string]any{"model": "voice"}) {
		t.Errorf("body %v", body)
	}
	want := RealtimeClientSecret{Value: "gwrt_x", ExpiresAt: 42, Model: "voice", RequestID: "req-1"}
	if *secret != want {
		t.Errorf("secret %#v", *secret)
	}
}
