package gateway

import (
	"context"
	"encoding/json"
	"errors"
	"math"
	"net"
	"net/http"
	"net/http/httptest"
	"strconv"
	"strings"
	"testing"
	"time"
)

var hello = ChatRequest{Model: "m", Messages: []Message{{Role: RoleUser, Content: "hi"}}}

func TestAStreamThatNeverStartsTimesOut(t *testing.T) {
	release := make(chan struct{})
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		select {
		case <-release:
		case <-r.Context().Done():
		}
	}))
	defer server.Close()
	defer close(release)
	client, _ := NewClient(server.URL, "gw_key", WithTimeout(200*time.Millisecond))
	started := time.Now()
	_, err := client.ChatStream(context.Background(), hello)
	if !errors.Is(err, ErrTimeout) || time.Since(started) > 5*time.Second {
		t.Fatalf("%v after %v", err, time.Since(started))
	}
}

func TestAStreamOutlivesTheTimeoutOnceStarted(t *testing.T) {
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Content-Type", "text/event-stream")
		w.Write([]byte(started))
		w.(http.Flusher).Flush()
		time.Sleep(400 * time.Millisecond)
		w.Write([]byte("event: response.completed\ndata: {\"model\":\"m\",\"usage\":null}\n\n"))
	}))
	defer server.Close()
	client, _ := NewClient(server.URL, "gw_key", WithTimeout(200*time.Millisecond))
	stream, err := client.ChatStream(context.Background(), hello)
	if err != nil {
		t.Fatal(err)
	}
	defer stream.Close()
	count := 0
	for stream.Next() {
		count++
	}
	if count != 2 || stream.Err() != nil {
		t.Fatalf("%d %v", count, stream.Err())
	}
}

func TestAnErrorBodyCutShortIsATransportError(t *testing.T) {
	listener, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	defer listener.Close()
	go func() {
		connection, err := listener.Accept()
		if err != nil {
			return
		}
		defer connection.Close()
		buffer := make([]byte, 65536)
		connection.Read(buffer)
		connection.Write([]byte("HTTP/1.1 503 X\r\ncontent-type: application/json\r\ncontent-length: 1000\r\n\r\n{\"code\":"))
	}()
	client, _ := NewClient("http://"+listener.Addr().String(), "gw_key")
	_, err = client.Chat(context.Background(), hello)
	var problem *ProblemError
	var httpError *HTTPError
	if err == nil || errors.As(err, &problem) || errors.As(err, &httpError) || !strings.Contains(err.Error(), "503") {
		t.Fatalf("expected a read error, got %v", err)
	}
}

func TestTheAPIKeyIsRedacted(t *testing.T) {
	client, _ := NewClient("https://gateway.example.com", "gw_secret")
	for _, text := range []string{client.String(), client.GoString()} {
		if strings.Contains(text, "gw_secret") {
			t.Fatal(text)
		}
	}
}

func TestRetryWaitIsCappedWithoutOverflow(t *testing.T) {
	cases := map[int]time.Duration{-1: time.Second, 0: 0, 3: 3 * time.Second, 60: maxWait, 61: maxWait, int(^uint(0) >> 1): maxWait}
	if strconv.IntSize == 64 {
		// The smallest seconds whose Duration overflows int64; converted at
		// run time so the test still compiles on 32-bit targets.
		overflow := int64(9223372037)
		cases[int(overflow)] = maxWait
	}
	for seconds, want := range cases {
		if got := retryWait(seconds); got != want {
			t.Errorf("retryWait(%d) = %v, want %v", seconds, got, want)
		}
	}
}

func TestABodyOverTheResponseLimitIsADecodeError(t *testing.T) {
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Content-Type", "application/json")
		w.Write([]byte(`{"id":"` + strings.Repeat("x", 4096) + `"}`))
	}))
	defer server.Close()
	client, _ := NewClient(server.URL, "gw_key", WithMaxResponseBytes(1024))
	_, err := client.Chat(context.Background(), hello)
	var decodeError *DecodeError
	if !errors.As(err, &decodeError) || !strings.Contains(err.Error(), "1024") {
		t.Fatalf("expected a decode error, got %v", err)
	}
	if _, err := NewClient(server.URL, "gw_key", WithMaxResponseBytes(0)); !errors.Is(err, ErrConfig) {
		t.Fatalf("expected a config error, got %v", err)
	}
}

func TestTheLargestLimitStillReadsResponses(t *testing.T) {
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Content-Type", "application/json")
		w.Write([]byte(`{"id":"c","model":"m","choices":[],"usage":null}`))
	}))
	defer server.Close()
	client, _ := NewClient(server.URL, "gw_key", WithMaxResponseBytes(math.MaxInt64))
	if response, err := client.Chat(context.Background(), hello); err != nil || response.ID != "c" {
		t.Fatalf("%v %v", response, err)
	}
}

func TestABodyAtTheResponseLimitIsRead(t *testing.T) {
	body := `{"id":"c","model":"m","choices":[],"usage":null}`
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Content-Type", "application/json")
		w.Write([]byte(body))
	}))
	defer server.Close()
	client, _ := NewClient(server.URL, "gw_key", WithMaxResponseBytes(int64(len(body))))
	if response, err := client.Chat(context.Background(), hello); err != nil || response.ID != "c" {
		t.Fatalf("%v %v", response, err)
	}
}

func TestToolsAndCallsGoOnTheWire(t *testing.T) {
	calls := []ToolCall{{ID: "call_1", Type: "function", Function: FunctionCall{"get_weather", `{"city":"Paris"}`}}}
	request := ChatRequest{
		Model: "chat-default",
		Messages: []Message{
			{Role: RoleUser, Content: "Weather?"},
			MessageResponse{Role: "assistant", ToolCalls: calls}.ToMessage(),
			{Role: RoleTool, Content: "18C", ToolCallID: "call_1"},
		},
		Tools:             []Tool{FunctionTool("get_weather", "Current weather", json.RawMessage(`{"type":"object"}`))},
		ToolChoice:        &ToolChoiceRequired,
		ParallelToolCalls: Bool(false),
	}
	body, err := json.Marshal(request)
	if err != nil {
		t.Fatal(err)
	}
	want := `{"model":"chat-default","messages":[{"role":"user","content":"Weather?"},` +
		`{"content":null,"role":"assistant","tool_calls":[{"id":"call_1","type":"function","function":{"name":"get_weather","arguments":"{\"city\":\"Paris\"}"}}]},` +
		`{"role":"tool","content":"18C","tool_call_id":"call_1"}],` +
		`"tools":[{"type":"function","function":{"name":"get_weather","description":"Current weather","parameters":{"type":"object"}}}],` +
		`"tool_choice":"required","parallel_tool_calls":false}`
	if string(body) != want {
		t.Fatalf("body:\n%s\nwant:\n%s", body, want)
	}
	named, _ := json.Marshal(ToolChoiceFunction("get_weather"))
	if string(named) != `{"function":{"name":"get_weather"},"type":"function"}` {
		t.Fatalf("named choice: %s", named)
	}
}

func TestResponseFormatGoesOnTheWire(t *testing.T) {
	schema := json.RawMessage(`{"type":"object","properties":{"colour":{"type":"string"}}}`)
	format := JSONSchemaFormat("colour", "One colour", schema, Bool(true))
	request := ChatRequest{
		Model:          "chat-default",
		Messages:       []Message{{Role: RoleUser, Content: "Name a colour."}},
		ResponseFormat: &format,
	}
	body, err := json.Marshal(request)
	if err != nil {
		t.Fatal(err)
	}
	want := `{"model":"chat-default","messages":[{"role":"user","content":"Name a colour."}],` +
		`"response_format":{"type":"json_schema","json_schema":{"name":"colour","description":"One colour",` +
		`"schema":{"type":"object","properties":{"colour":{"type":"string"}}},"strict":true}}}`
	if string(body) != want {
		t.Fatalf("body:\n%s\nwant:\n%s", body, want)
	}
	minimal, _ := json.Marshal(JSONSchemaFormat("colour", "", json.RawMessage(`{"type":"object"}`), nil))
	if string(minimal) != `{"type":"json_schema","json_schema":{"name":"colour","schema":{"type":"object"}}}` {
		t.Fatalf("minimal format: %s", minimal)
	}
	text, _ := json.Marshal(ResponseFormatText)
	if string(text) != `{"type":"text"}` {
		t.Fatalf("text format: %s", text)
	}
	request.ResponseFormat = nil
	plain, _ := json.Marshal(request)
	if strings.Contains(string(plain), "response_format") {
		t.Fatalf("unset format sent: %s", plain)
	}
}

func TestReasoningEffortGoesOnTheWire(t *testing.T) {
	request := ChatRequest{
		Model:           "chat-default",
		Messages:        []Message{{Role: RoleUser, Content: "Think it through."}},
		ReasoningEffort: ReasoningEffortLow,
	}
	body, err := json.Marshal(request)
	if err != nil {
		t.Fatal(err)
	}
	want := `{"model":"chat-default","messages":[{"role":"user","content":"Think it through."}],` +
		`"reasoning_effort":"low"}`
	if string(body) != want {
		t.Fatalf("body:\n%s\nwant:\n%s", body, want)
	}
	request.ReasoningEffort = ""
	plain, _ := json.Marshal(request)
	if strings.Contains(string(plain), "reasoning_effort") {
		t.Fatalf("unset effort sent: %s", plain)
	}
}

func TestContentPartsGoOnTheWire(t *testing.T) {
	request := ChatRequest{
		Model: "chat-vision",
		Messages: []Message{
			{Role: RoleSystem, Content: "Be brief."},
			UserParts(TextPart("What is this?"), ImagePart("image/png", []byte("\x89PNG"), "low"), TextPart("")),
		},
	}
	body, err := json.Marshal(request)
	if err != nil {
		t.Fatal(err)
	}
	want := `{"model":"chat-vision","messages":[{"role":"system","content":"Be brief."},` +
		`{"content":[{"type":"text","text":"What is this?"},` +
		`{"type":"image_url","image_url":{"url":"data:image/png;base64,iVBORw==","detail":"low"}},` +
		`{"type":"text","text":""}],"role":"user"}]}`
	if string(body) != want {
		t.Fatalf("body:\n%s\nwant:\n%s", body, want)
	}
	var back ChatRequest
	if err := json.Unmarshal(body, &back); err != nil {
		t.Fatal(err)
	}
	if back.Messages[0].Content != "Be brief." || len(back.Messages[0].ContentParts) != 0 {
		t.Fatalf("string content read back: %+v", back.Messages[0])
	}
	parts := back.Messages[1].ContentParts
	if back.Messages[1].Content != "" || len(parts) != 3 || parts[0].Text != "What is this?" ||
		parts[1].ImageURL == nil || parts[1].ImageURL.URL != "data:image/png;base64,iVBORw==" || parts[1].ImageURL.Detail != "low" {
		t.Fatalf("parts read back: %+v", back.Messages[1])
	}
	plain, _ := json.Marshal(ImageURLPart("data:image/gif;base64,R0lG", ""))
	if string(plain) != `{"type":"image_url","image_url":{"url":"data:image/gif;base64,R0lG"}}` {
		t.Fatalf("image without detail: %s", plain)
	}
	var null Message
	if err := json.Unmarshal([]byte(`{"role":"assistant","content":null}`), &null); err != nil || null.Content != "" {
		t.Fatalf("null content: %+v %v", null, err)
	}
}

func TestImageGenerationsSendsTheRequestAndDecodesImages(t *testing.T) {
	var path, key string
	var body map[string]any
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		path, key = r.URL.Path, r.Header.Get("Idempotency-Key")
		json.NewDecoder(r.Body).Decode(&body)
		w.Header().Set("Content-Type", "application/json")
		w.Header().Set("X-Request-Id", "req-img")
		w.Write([]byte(`{"created":1764547200,"model":"image-default","data":[` +
			`{"b64_json":"iVBORw0KGgo=","revised_prompt":"a lighthouse"},{"b64_json":"/9j/"}],` +
			`"usage":{"input_tokens":null,"images":2,"quality":"exact","completeness":"complete"}}`))
	}))
	defer server.Close()
	client, _ := NewClient(server.URL, "gw_key")
	response, err := client.ImageGenerations(context.Background(), ImageGenerationRequest{
		Model: "image-default", Prompt: "A lighthouse", N: Int(2), OutputFormat: ImageFormatJPEG,
	}, WithIdempotencyKey("img-key"))
	if err != nil {
		t.Fatal(err)
	}
	if path != imagesPath || key != "img-key" {
		t.Fatalf("path %q key %q", path, key)
	}
	want := map[string]any{"model": "image-default", "prompt": "A lighthouse", "n": 2.0, "output_format": "jpeg"}
	if len(body) != len(want) {
		t.Fatalf("body %v", body)
	}
	for name, value := range want {
		if body[name] != value {
			t.Fatalf("body %v", body)
		}
	}
	if response.RequestID != "req-img" || response.Created != 1764547200 || len(response.Data) != 2 ||
		response.Data[0].RevisedPrompt != "a lighthouse" || response.Data[1].RevisedPrompt != "" {
		t.Fatalf("response %+v", response)
	}
	if response.Usage == nil || response.Usage.Images == nil || *response.Usage.Images != 2 || response.Usage.InputTokens != nil {
		t.Fatalf("usage %+v", response.Usage)
	}
	image, err := response.Data[0].Bytes()
	if err != nil || string(image) != "\x89PNG\r\n\x1a\n" {
		t.Fatalf("bytes %q %v", image, err)
	}
	if _, err := (ImageData{B64JSON: "not base64!"}).Bytes(); err == nil {
		t.Fatal("expected a decode error")
	}
}

func TestImageGenerationsSurfacesImageProblems(t *testing.T) {
	attempts := 0
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		attempts++
		w.Header().Set("Content-Type", "application/problem+json")
		w.WriteHeader(422)
		w.Write([]byte(`{"type":"about:blank","title":"Unprocessable","status":422,` +
			`"code":"image_options_unsupported","request_id":"req-422"}`))
	}))
	defer server.Close()
	client, _ := NewClient(server.URL, "gw_key")
	_, err := client.ImageGenerations(context.Background(), ImageGenerationRequest{Model: "image-default", Prompt: "x", Size: "9x9"})
	var problem *ProblemError
	if !errors.As(err, &problem) || problem.Code != "image_options_unsupported" || problem.Status != 422 || attempts != 1 {
		t.Fatalf("expected an unretried problem, got %v after %d attempts", err, attempts)
	}
}

func TestUsageImagesIsOmittedOutsideImageGeneration(t *testing.T) {
	body, err := json.Marshal(Usage{Quality: "exact", Completeness: "complete"})
	if err != nil || strings.Contains(string(body), "images") {
		t.Fatalf("%s %v", body, err)
	}
}
