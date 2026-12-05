package gateway

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"net/http/httptest"
	"reflect"
	"strings"
	"testing"
)

func TestBrowserClientSecretIsRedacted(t *testing.T) {
	secret := &BrowserClientSecret{Value: "gwbs_secret", ExpiresAt: 1, Model: "chat", Origin: "https://app.example.com"}
	for _, text := range []string{fmt.Sprint(secret), fmt.Sprintf("%v", *secret), fmt.Sprintf("%+v", secret), fmt.Sprintf("%#v", secret)} {
		if strings.Contains(text, "gwbs_secret") {
			t.Errorf("leaked: %s", text)
		}
		if !strings.Contains(text, "https://app.example.com") {
			t.Errorf("no origin: %s", text)
		}
	}
}

func TestBrowserClientSecretSendsNoKeyEvenWhenGiven(t *testing.T) {
	var header http.Header
	var path string
	var bodies []map[string]any
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		header = r.Header.Clone()
		path = r.URL.Path
		raw, _ := io.ReadAll(r.Body)
		var body map[string]any
		_ = json.Unmarshal(raw, &body)
		bodies = append(bodies, body)
		w.Header().Set("Content-Type", "application/json")
		w.Header().Set("X-Request-Id", "req-1")
		_, _ = w.Write([]byte(`{"value":"gwbs_x","expires_at":42,"model":"chat","origin":"https://app.example.com","extra":true}`))
	}))
	defer server.Close()
	client, _ := NewClient(server.URL, "gw_test")
	secret, err := client.BrowserClientSecret(context.Background(),
		BrowserClientSecretRequest{Model: "chat", Origin: "https://app.example.com"},
		WithIdempotencyKey("mine"), WithRequestID("mine-1"))
	if err != nil {
		t.Fatal(err)
	}
	if path != "/api/inference/v1/client_secrets" {
		t.Errorf("path %q", path)
	}
	if _, ok := header["Idempotency-Key"]; ok {
		t.Error("an Idempotency-Key was sent")
	}
	if _, ok := header["Origin"]; ok {
		t.Error("an Origin header was sent")
	}
	if header.Get("Authorization") != "Bearer gw_test" {
		t.Errorf("authorization %q", header.Get("Authorization"))
	}
	if header.Get("X-Request-Id") != "mine-1" {
		t.Errorf("request id %q", header.Get("X-Request-Id"))
	}
	if !reflect.DeepEqual(bodies[0], map[string]any{"model": "chat", "origin": "https://app.example.com"}) {
		t.Errorf("body %v", bodies[0])
	}
	want := BrowserClientSecret{Value: "gwbs_x", ExpiresAt: 42, Model: "chat", Origin: "https://app.example.com", RequestID: "req-1"}
	if *secret != want {
		t.Errorf("secret %#v", *secret)
	}
	if _, err := client.BrowserClientSecret(context.Background(), BrowserClientSecretRequest{
		Model: "chat", Origin: "http://localhost:5173", ExpiresIn: 900, User: "u-1",
	}); err != nil {
		t.Fatal(err)
	}
	full := map[string]any{"model": "chat", "origin": "http://localhost:5173", "expires_in": float64(900), "user": "u-1"}
	if !reflect.DeepEqual(bodies[1], full) {
		t.Errorf("body %v", bodies[1])
	}
}

func TestBrowserClientSecretWithoutOriginIsAServerSecret(t *testing.T) {
	var body map[string]any
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		raw, _ := io.ReadAll(r.Body)
		_ = json.Unmarshal(raw, &body)
		w.Header().Set("Content-Type", "application/json")
		_, _ = w.Write([]byte(`{"value":"gwbs_x","expires_at":42,"model":"chat","origin":null}`))
	}))
	defer server.Close()
	client, _ := NewClient(server.URL, "gw_test")
	secret, err := client.BrowserClientSecret(context.Background(),
		BrowserClientSecretRequest{Model: "chat", ExpiresIn: 300})
	if err != nil {
		t.Fatal(err)
	}
	if !reflect.DeepEqual(body, map[string]any{"model": "chat", "expires_in": float64(300)}) {
		t.Errorf("body %v", body)
	}
	if secret.Origin != "" || secret.Value != "gwbs_x" || secret.Model != "chat" {
		t.Errorf("secret %#v", *secret)
	}
}

func TestBrowserClientSecretRefusalIsAProblem(t *testing.T) {
	attempts := 0
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		attempts++
		w.Header().Set("Content-Type", "application/problem+json")
		w.WriteHeader(http.StatusForbidden)
		_, _ = w.Write([]byte(`{"code":"browser_credential_refused","status":403,"request_id":"req-403"}`))
	}))
	defer server.Close()
	client, _ := NewClient(server.URL, "gw_test")
	_, err := client.BrowserClientSecret(context.Background(),
		BrowserClientSecretRequest{Model: "chat", Origin: "https://app.example.com"})
	var problem *ProblemError
	if !errors.As(err, &problem) {
		t.Fatalf("error %v", err)
	}
	if problem.Code != "browser_credential_refused" || problem.Status != http.StatusForbidden || attempts != 1 {
		t.Errorf("problem %+v after %d attempts", problem, attempts)
	}
}
