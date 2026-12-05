package gateway

import (
	"bytes"
	"context"
	"encoding/base64"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"reflect"
	"sort"
	"strings"
	"sync"
	"testing"
	"time"
)

// The suite in clients/conformance: every case runs against a mock gateway
// that serves the case's responses in order and records what it received.

type conformanceCase struct {
	Name      string `json:"name"`
	Operation string `json:"operation"`
	Call      struct {
		Body           json.RawMessage `json:"body"`
		IdempotencyKey *string         `json:"idempotency_key"`
		RequestID      *string         `json:"request_id"`
		File           *struct {
			Name   string `json:"name"`
			Base64 string `json:"base64"`
		} `json:"file"`
	} `json:"call"`
	Client *struct {
		MaxRetries *int `json:"max_retries"`
	} `json:"client"`
	ExpectRequest struct {
		Method                  string            `json:"method"`
		Path                    string            `json:"path"`
		Headers                 map[string]string `json:"headers"`
		AbsentHeaders           []string          `json:"absent_headers"`
		Body                    any               `json:"body"`
		GeneratedIdempotencyKey bool              `json:"generated_idempotency_key"`
		Multipart               *struct {
			Fields map[string]string `json:"fields"`
			File   struct {
				Filename string `json:"filename"`
				Base64   string `json:"base64"`
			} `json:"file"`
		} `json:"multipart"`
	} `json:"expect_request"`
	Responses []struct {
		Status  int               `json:"status"`
		Headers map[string]string `json:"headers"`
		JSON    json.RawMessage   `json:"json"`
		SSE     string            `json:"sse"`
		Text    *string           `json:"text"`
		Base64  *string           `json:"base64"`
	} `json:"responses"`
	Expect struct {
		Attempts int            `json:"attempts"`
		Sleeps   []float64      `json:"sleeps"`
		Result   any            `json:"result"`
		Events   []any          `json:"events"`
		Error    map[string]any `json:"error"`
	} `json:"expect"`
}

type recorded struct {
	method, path string
	header       http.Header
	body         []byte
}

func suiteDir() string { return filepath.Join("..", "conformance") }

func TestConformance(t *testing.T) {
	paths, err := filepath.Glob(filepath.Join(suiteDir(), "cases", "*.json"))
	if err != nil || len(paths) == 0 {
		t.Fatalf("no conformance cases: %v", err)
	}
	sort.Strings(paths)
	for _, path := range paths {
		raw, err := os.ReadFile(path)
		if err != nil {
			t.Fatal(err)
		}
		var c conformanceCase
		if err := json.Unmarshal(raw, &c); err != nil {
			t.Fatalf("%s: %v", path, err)
		}
		t.Run(c.Name, func(t *testing.T) { runCase(t, &c) })
	}
}

func runCase(t *testing.T, c *conformanceCase) {
	var mu sync.Mutex
	var requests []recorded
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		body, _ := io.ReadAll(r.Body)
		mu.Lock()
		index := len(requests)
		requests = append(requests, recorded{r.Method, r.URL.Path, r.Header.Clone(), body})
		mu.Unlock()
		if index >= len(c.Responses) {
			http.Error(w, "no more responses", http.StatusInternalServerError)
			return
		}
		response := c.Responses[index]
		var payload []byte
		contentType := "text/plain"
		switch {
		case response.JSON != nil:
			payload, contentType = response.JSON, "application/json"
		case response.SSE != "":
			payload, err := os.ReadFile(filepath.Join(suiteDir(), "fixtures", response.SSE))
			if err != nil {
				t.Errorf("fixture: %v", err)
			}
			writeResponse(w, response.Status, response.Headers, "text/event-stream", payload)
			return
		case response.Text != nil:
			payload = []byte(*response.Text)
		case response.Base64 != nil:
			var err error
			if payload, err = base64.StdEncoding.DecodeString(*response.Base64); err != nil {
				t.Errorf("response base64: %v", err)
			}
			contentType = "application/octet-stream"
		}
		writeResponse(w, response.Status, response.Headers, contentType, payload)
	}))
	defer server.Close()

	var options []Option
	if c.Client != nil && c.Client.MaxRetries != nil {
		options = append(options, WithMaxRetries(*c.Client.MaxRetries))
	}
	client, err := NewClient(server.URL, "gw_conformance_key", options...)
	if err != nil {
		t.Fatal(err)
	}
	var sleeps []float64
	client.sleep = func(_ context.Context, d time.Duration) error {
		sleeps = append(sleeps, d.Seconds())
		return nil
	}
	var calls []CallOption
	if c.Call.IdempotencyKey != nil {
		calls = append(calls, WithIdempotencyKey(*c.Call.IdempotencyKey))
	}
	if c.Call.RequestID != nil {
		calls = append(calls, WithRequestID(*c.Call.RequestID))
	}

	ctx := context.Background()
	var result any
	var events []any
	var failure error
	switch c.Operation {
	case "chat":
		var request ChatRequest
		mustDecode(t, c.Call.Body, &request)
		var response *ChatResponse
		response, failure = client.Chat(ctx, request, calls...)
		if failure == nil {
			result = asJSON(t, response)
		}
	case "embeddings":
		var request EmbeddingRequest
		mustDecode(t, c.Call.Body, &request)
		var response *EmbeddingResponse
		response, failure = client.Embeddings(ctx, request, calls...)
		if failure == nil {
			result = asJSON(t, response)
		}
	case "images":
		var request ImageGenerationRequest
		mustDecode(t, c.Call.Body, &request)
		var response *ImageGenerationResponse
		response, failure = client.ImageGenerations(ctx, request, calls...)
		if failure == nil {
			result = asJSON(t, response)
		}
	case "audio_transcriptions":
		var request TranscriptionRequest
		mustDecode(t, c.Call.Body, &request)
		if c.Call.File == nil {
			t.Fatal("audio_transcriptions without call.file")
		}
		request.FileName = c.Call.File.Name
		request.File = mustBase64(t, c.Call.File.Base64)
		var response *TranscriptionResponse
		response, failure = client.AudioTranscriptions(ctx, request, calls...)
		if failure == nil {
			result = asJSON(t, response)
		}
	case "audio_speech":
		var request SpeechRequest
		mustDecode(t, c.Call.Body, &request)
		var response *SpeechResponse
		response, failure = client.AudioSpeech(ctx, request, calls...)
		if failure == nil {
			result = asJSON(t, response)
		}
	case "realtime_client_secret":
		var request RealtimeClientSecretRequest
		mustDecode(t, c.Call.Body, &request)
		var response *RealtimeClientSecret
		response, failure = client.RealtimeClientSecret(ctx, request, calls...)
		if failure == nil {
			result = asJSON(t, response)
		}
	case "browser_client_secret":
		var request BrowserClientSecretRequest
		mustDecode(t, c.Call.Body, &request)
		var response *BrowserClientSecret
		response, failure = client.BrowserClientSecret(ctx, request, calls...)
		if failure == nil {
			result = asJSON(t, response)
		}
	case "chat_stream":
		var request ChatRequest
		mustDecode(t, c.Call.Body, &request)
		var stream *Stream
		stream, failure = client.ChatStream(ctx, request, calls...)
		if failure == nil {
			served := c.Responses[len(c.Responses)-1].Headers["x-request-id"]
			if stream.RequestID != served {
				t.Errorf("stream RequestID %q, served %q", stream.RequestID, served)
			}
			for stream.Next() {
				event := stream.Event()
				events = append(events, map[string]any{"event": event.EventName(), "data": asJSON(t, event)})
			}
			failure = stream.Err()
			stream.Close()
		}
	default:
		t.Fatalf("unknown operation %q", c.Operation)
	}

	if c.Operation == "chat_stream" {
		subset(t, c.Expect.Events, orEmpty(events), "events")
	}
	if c.Expect.Error != nil {
		checkError(t, c.Expect.Error, failure)
	} else if failure != nil {
		t.Fatalf("unexpected error: %v", failure)
	}
	if c.Expect.Result != nil {
		subset(t, c.Expect.Result, result, "result")
	}

	if len(requests) != c.Expect.Attempts {
		t.Errorf("attempts: got %d, want %d", len(requests), c.Expect.Attempts)
	}
	keys := map[string]bool{}
	for _, request := range requests {
		if request.method != c.ExpectRequest.Method || request.path != c.ExpectRequest.Path {
			t.Errorf("request %s %s", request.method, request.path)
		}
		contentType := request.header.Get("Content-Type")
		if c.ExpectRequest.Multipart != nil {
			checkMultipart(t, c, contentType, request.body)
		} else if contentType != "application/json" {
			t.Errorf("content-type %q", contentType)
		}
		for name, value := range c.ExpectRequest.Headers {
			if got := request.header.Get(name); got != value {
				t.Errorf("header %s: got %q, want %q", name, got, value)
			}
		}
		for _, name := range c.ExpectRequest.AbsentHeaders {
			if _, ok := request.header[http.CanonicalHeaderKey(name)]; ok {
				t.Errorf("header %s sent", name)
			}
		}
		key := request.header.Get("Idempotency-Key")
		if c.ExpectRequest.GeneratedIdempotencyKey && (len(key) < 1 || len(key) > 255) {
			t.Errorf("generated key %q", key)
		}
		keys[key] = true
		if c.ExpectRequest.Multipart != nil {
			continue
		}
		var body any
		if err := json.Unmarshal(request.body, &body); err != nil {
			t.Errorf("body: %v", err)
		} else if !reflect.DeepEqual(body, c.ExpectRequest.Body) {
			t.Errorf("body: got %v, want %v", body, c.ExpectRequest.Body)
		}
	}
	if len(keys) != 1 {
		t.Errorf("idempotency keys: %v", keys)
	}
	if !reflect.DeepEqual(orEmptyFloats(sleeps), orEmptyFloats(c.Expect.Sleeps)) {
		t.Errorf("sleeps: got %v, want %v", sleeps, c.Expect.Sleeps)
	}
}

// checkMultipart parses the form strictly: --B CRLF, part headers, CRLF CRLF,
// content, CRLF, ... --B-- CRLF. Text parts must equal the case's fields,
// each once; the one file part must carry the raw escaped filename, an
// octet-stream type and the clip's bytes.
func checkMultipart(t *testing.T, c *conformanceCase, contentType string, body []byte) {
	t.Helper()
	want := c.ExpectRequest.Multipart
	const prefix = "multipart/form-data; boundary="
	if !strings.HasPrefix(contentType, prefix) || len(contentType) == len(prefix) {
		t.Errorf("content-type %q", contentType)
		return
	}
	boundary := contentType[len(prefix):]
	parts, ok := splitForm(body, boundary)
	if !ok {
		t.Errorf("malformed form: %q", body)
		return
	}
	fields := map[string]string{}
	files := 0
	for _, part := range parts {
		disposition := part.header["content-disposition"]
		name, filename, hasFile, ok := parseDisposition(disposition)
		if !ok {
			t.Errorf("content-disposition %q", disposition)
			continue
		}
		if !hasFile {
			if _, seen := fields[name]; seen {
				t.Errorf("field %s sent twice", name)
			}
			if len(part.header) != 1 {
				t.Errorf("field %s headers %v", name, part.header)
			}
			fields[name] = string(part.content)
			continue
		}
		files++
		if name != "file" || filename != want.File.Filename {
			t.Errorf("file part name %q filename %q, want filename %q", name, filename, want.File.Filename)
		}
		if got := part.header["content-type"]; got != "application/octet-stream" || len(part.header) != 2 {
			t.Errorf("file part headers %v", part.header)
		}
		if !bytes.Equal(part.content, mustBase64(t, want.File.Base64)) {
			t.Errorf("file bytes %q", part.content)
		}
		if bytes.Contains(part.content, []byte(boundary)) {
			t.Errorf("boundary %q occurs in the clip", boundary)
		}
	}
	if files != 1 {
		t.Errorf("%d file parts", files)
	}
	if !reflect.DeepEqual(fields, want.Fields) {
		t.Errorf("fields: got %v, want %v", fields, want.Fields)
	}
}

type formPart struct {
	header  map[string]string
	content []byte
}

func splitForm(body []byte, boundary string) ([]formPart, bool) {
	first, last := []byte("--"+boundary+"\r\n"), []byte("\r\n--"+boundary+"--\r\n")
	if !bytes.HasPrefix(body, first) || !bytes.HasSuffix(body, last) || len(body) < len(first)+len(last) {
		return nil, false
	}
	inner := body[len(first) : len(body)-len(last)]
	var parts []formPart
	for _, raw := range bytes.Split(inner, []byte("\r\n--"+boundary+"\r\n")) {
		head, content, found := bytes.Cut(raw, []byte("\r\n\r\n"))
		if !found {
			return nil, false
		}
		header := map[string]string{}
		for _, line := range strings.Split(string(head), "\r\n") {
			name, value, found := strings.Cut(line, ": ")
			if !found {
				return nil, false
			}
			header[strings.ToLower(name)] = value
		}
		parts = append(parts, formPart{header, content})
	}
	return parts, true
}

// parseDisposition reads form-data; name="..." with an optional
// ; filename="...", returning the raw quoted values.
func parseDisposition(value string) (name, filename string, hasFile, ok bool) {
	rest, found := strings.CutPrefix(value, `form-data; name="`)
	if !found {
		return "", "", false, false
	}
	name, rest, found = strings.Cut(rest, `"`)
	if !found {
		return "", "", false, false
	}
	if rest == "" {
		return name, "", false, true
	}
	rest, found = strings.CutPrefix(rest, `; filename="`)
	if !found || !strings.HasSuffix(rest, `"`) {
		return "", "", false, false
	}
	filename = strings.TrimSuffix(rest, `"`)
	return name, filename, true, !strings.Contains(filename, `"`)
}

func mustBase64(t *testing.T, value string) []byte {
	t.Helper()
	out, err := base64.StdEncoding.DecodeString(value)
	if err != nil {
		t.Fatal(err)
	}
	return out
}

func writeResponse(w http.ResponseWriter, status int, headers map[string]string, contentType string, payload []byte) {
	for name, value := range headers {
		w.Header().Set(name, value)
	}
	if w.Header().Get("Content-Type") == "" {
		w.Header().Set("Content-Type", contentType)
	}
	w.WriteHeader(status)
	_, _ = w.Write(payload)
}

func checkError(t *testing.T, expected map[string]any, failure error) {
	t.Helper()
	if failure == nil {
		t.Fatalf("expected a %v error, got none", expected["kind"])
	}
	number := func(key string) int { return int(expected[key].(float64)) }
	switch expected["kind"] {
	case "problem":
		var problem *ProblemError
		if !errors.As(failure, &problem) {
			t.Fatalf("expected a problem, got %v", failure)
		}
		if problem.Status != number("status") || problem.Code != expected["code"] {
			t.Errorf("problem %d %s", problem.Status, problem.Code)
		}
		if id, ok := expected["request_id"]; ok && problem.RequestID != id {
			t.Errorf("request_id %q", problem.RequestID)
		}
		if _, ok := expected["retry_after"]; ok && problem.RetryAfter != number("retry_after") {
			t.Errorf("retry_after %d", problem.RetryAfter)
		}
	case "http":
		var httpError *HTTPError
		if !errors.As(failure, &httpError) || httpError.Status != number("status") {
			t.Errorf("expected HTTP %v, got %v", expected["status"], failure)
		}
	case "stream":
		var streamError *StreamError
		if !errors.As(failure, &streamError) || streamError.Code != expected["code"] || streamError.Status != number("status") {
			t.Errorf("expected stream error %v, got %v", expected, failure)
		}
	case "protocol":
		if !errors.Is(failure, ErrProtocol) {
			t.Errorf("expected a protocol error, got %v", failure)
		}
	default:
		t.Fatalf("unknown error kind %v", expected["kind"])
	}
}

// subset is the suite's match: listed keys must be present and equal;
// arrays must have the listed length.
func subset(t *testing.T, expected, actual any, path string) {
	t.Helper()
	switch want := expected.(type) {
	case map[string]any:
		got, ok := actual.(map[string]any)
		if !ok {
			t.Errorf("%s: expected an object, got %v", path, actual)
			return
		}
		for key, value := range want {
			inner, ok := got[key]
			if !ok {
				t.Errorf("%s.%s: missing", path, key)
				continue
			}
			subset(t, value, inner, path+"."+key)
		}
	case []any:
		got, ok := actual.([]any)
		if !ok || len(got) != len(want) {
			t.Errorf("%s: expected %d items, got %v", path, len(want), actual)
			return
		}
		for index := range want {
			subset(t, want[index], got[index], fmt.Sprintf("%s[%d]", path, index))
		}
	default:
		if !reflect.DeepEqual(expected, actual) {
			t.Errorf("%s: got %v, want %v", path, actual, expected)
		}
	}
}

func mustDecode(t *testing.T, raw json.RawMessage, out any) {
	t.Helper()
	if err := json.Unmarshal(raw, out); err != nil {
		t.Fatal(err)
	}
}

func asJSON(t *testing.T, value any) any {
	t.Helper()
	raw, err := json.Marshal(value)
	if err != nil {
		t.Fatal(err)
	}
	var out any
	mustDecode(t, raw, &out)
	return out
}

func orEmpty(values []any) []any {
	if values == nil {
		return []any{}
	}
	return values
}

func orEmptyFloats(values []float64) []float64 {
	if values == nil {
		return []float64{}
	}
	return values
}
