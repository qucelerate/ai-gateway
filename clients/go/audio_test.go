package gateway

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"io"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
	"time"
)

func TestTranscriptionFormShape(t *testing.T) {
	clip := []byte("RIFF\x00\x01\xff\r\n--\r\n\x80binary")
	contentType, body := transcriptionForm(TranscriptionRequest{
		File: clip, FileName: "a\"b\r\nc é.wav", Model: "m", Temperature: Float(0.25),
	}, func() string { return "B" })
	if contentType != "multipart/form-data; boundary=B" {
		t.Fatalf("content type %q", contentType)
	}
	want := "--B\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\nm\r\n" +
		"--B\r\nContent-Disposition: form-data; name=\"temperature\"\r\n\r\n0.25\r\n" +
		"--B\r\nContent-Disposition: form-data; name=\"response_format\"\r\n\r\njson\r\n" +
		"--B\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a%22b%0D%0Ac é.wav\"\r\n" +
		"Content-Type: application/octet-stream\r\n\r\n" + string(clip) + "\r\n--B--\r\n"
	if string(body) != want {
		t.Fatalf("body\n%q\nwant\n%q", body, want)
	}
}

func TestTranscriptionFormDefaultsAndNumbers(t *testing.T) {
	for temperature, text := range map[float64]string{0: "0", 1: "1", 0.5: "0.5", 0.1: "0.1"} {
		_, body := transcriptionForm(TranscriptionRequest{File: []byte{1}, Model: "m", Temperature: Float(temperature)}, newBoundary)
		if !strings.Contains(string(body), "name=\"temperature\"\r\n\r\n"+text+"\r\n") {
			t.Fatalf("temperature %v: %q", temperature, body)
		}
		if !strings.Contains(string(body), `filename="audio"`) {
			t.Fatalf("default file name: %q", body)
		}
	}
}

func TestTranscriptionBoundaryIsRandomAndAvoidsTheClip(t *testing.T) {
	first, _ := transcriptionForm(TranscriptionRequest{File: []byte{1}, Model: "m"}, newBoundary)
	second, _ := transcriptionForm(TranscriptionRequest{File: []byte{1}, Model: "m"}, newBoundary)
	if first == second || len(strings.TrimPrefix(first, "multipart/form-data; boundary=----gateway-")) != 32 {
		t.Fatalf("boundaries %q %q", first, second)
	}
	candidates := []string{"in-clip", "in-prompt", "fresh"}
	calls := 0
	next := func() string { calls++; return candidates[calls-1] }
	contentType, _ := transcriptionForm(TranscriptionRequest{
		File: []byte("xx in-clip xx"), Model: "m", Prompt: "say in-prompt",
	}, next)
	if contentType != "multipart/form-data; boundary=fresh" || calls != 3 {
		t.Fatalf("%q after %d tries", contentType, calls)
	}
}

func TestAudioTranscriptionsSendsTheFormAndDecodes(t *testing.T) {
	var bodies [][]byte
	var types, keys []string
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		body, _ := io.ReadAll(r.Body)
		bodies, types, keys = append(bodies, body), append(types, r.Header.Get("Content-Type")), append(keys, r.Header.Get("Idempotency-Key"))
		if len(bodies) == 1 {
			w.Header().Set("Content-Type", "application/problem+json")
			w.WriteHeader(429)
			w.Write([]byte(`{"code":"rate_limit_exceeded","status":429}`))
			return
		}
		w.Header().Set("Content-Type", "application/json")
		w.Header().Set("X-Request-Id", "req-tr")
		w.Write([]byte(`{"text":"hi","usage":{"input_tokens":null,"audio_seconds":4,"quality":"exact","completeness":"complete"}}`))
	}))
	defer server.Close()
	client, _ := NewClient(server.URL, "gw_key")
	client.sleep = func(context.Context, time.Duration) error { return nil }
	response, err := client.AudioTranscriptions(context.Background(), TranscriptionRequest{File: []byte("\x00\xff"), Model: "m"})
	if err != nil {
		t.Fatal(err)
	}
	if len(bodies) != 2 || !bytes.Equal(bodies[0], bodies[1]) || types[0] != types[1] || keys[0] == "" || keys[0] != keys[1] {
		t.Fatalf("the retry changed: %q %q %v", bodies, types, keys)
	}
	if !strings.HasPrefix(types[0], "multipart/form-data; boundary=") || !bytes.Contains(bodies[0], []byte("\r\n\r\n\x00\xff\r\n")) {
		t.Fatalf("%q %q", types[0], bodies[0])
	}
	if response.Text != "hi" || response.RequestID != "req-tr" || response.Usage == nil ||
		response.Usage.AudioSeconds == nil || *response.Usage.AudioSeconds != 4 || response.Usage.Characters != nil {
		t.Fatalf("%+v %+v", response, response.Usage)
	}
}

func TestAudioSpeechWithoutUsageHeadersHasNilUsage(t *testing.T) {
	audio := []byte("\xff\xfb\x90\x00\r\n")
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		var body map[string]any
		json.NewDecoder(r.Body).Decode(&body)
		if r.Header.Get("Content-Type") != "application/json" || body["voice"] != "alloy" || body["speed"] != 1.5 || len(body) != 4 {
			t.Errorf("request %v %q", body, r.Header.Get("Content-Type"))
		}
		w.Header().Set("Content-Type", "audio/mpeg")
		w.Write(audio)
	}))
	defer server.Close()
	client, _ := NewClient(server.URL, "gw_key")
	response, err := client.AudioSpeech(context.Background(), SpeechRequest{Model: "m", Input: "hi", Voice: "alloy", Speed: Float(1.5)})
	if err != nil {
		t.Fatal(err)
	}
	if !bytes.Equal(response.Audio, audio) || response.ContentType != "audio/mpeg" || response.Usage != nil {
		t.Fatalf("%+v", response)
	}
}

func TestSpeechUsageHeaders(t *testing.T) {
	header := http.Header{}
	header.Set("X-Gateway-Usage-Characters", "12")
	header.Set("X-Gateway-Usage-Input-Tokens", "many")
	header.Set("X-Gateway-Usage-Output-Tokens", "-1")
	usage := usageFromHeaders(header)
	if usage == nil || usage.Characters == nil || *usage.Characters != 12 || usage.InputTokens != nil ||
		usage.OutputTokens != nil || usage.AudioOutputTokens != nil || usage.Quality != "" {
		t.Fatalf("%+v", usage)
	}
	unparsable := http.Header{}
	unparsable.Set("X-Gateway-Usage-Characters", "x")
	if usage := usageFromHeaders(unparsable); usage != nil {
		t.Fatalf("%+v", usage)
	}
}

func TestAudioSpeechProblemIsNotAudio(t *testing.T) {
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Content-Type", "application/problem+json")
		w.WriteHeader(422)
		w.Write([]byte(`{"code":"audio_request_invalid","status":422,"request_id":"req-1"}`))
	}))
	defer server.Close()
	client, _ := NewClient(server.URL, "gw_key")
	response, err := client.AudioSpeech(context.Background(), SpeechRequest{Model: "m", Input: "hi", Voice: "v"})
	var problem *ProblemError
	if response != nil || !errors.As(err, &problem) || problem.Code != "audio_request_invalid" || problem.Status != 422 {
		t.Fatalf("%+v %v", response, err)
	}
}

func TestInputAudioPartGoesOnTheWire(t *testing.T) {
	body, err := json.Marshal(UserParts(TextPart("hi"), InputAudioPart([]byte("RIFF"), AudioFormatWAV)))
	want := `{"content":[{"type":"text","text":"hi"},{"type":"input_audio","input_audio":{"data":"UklGRg==","format":"wav"}}],"role":"user"}`
	if err != nil || string(body) != want {
		t.Fatalf("%s %v", body, err)
	}
}

func TestUsageAudioFieldsAreOmittedWhenNil(t *testing.T) {
	body, err := json.Marshal(Usage{Quality: "exact", Completeness: "complete"})
	if err != nil || strings.Contains(string(body), "audio") || strings.Contains(string(body), "characters") {
		t.Fatalf("%s %v", body, err)
	}
}
