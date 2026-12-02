package gateway

import (
	"bytes"
	"crypto/rand"
	"encoding/hex"
	"net/http"
	"strconv"
	"strings"
)

// newBoundary is a multipart boundary of 32 random hex characters.
func newBoundary() string {
	var raw [16]byte
	_, _ = rand.Read(raw[:])
	return "----gateway-" + hex.EncodeToString(raw[:])
}

// fileNameEscaper escapes a form's file name as the HTML standard's
// multipart/form-data encoding does.
var fileNameEscaper = strings.NewReplacer(`"`, "%22", "\r", "%0D", "\n", "%0A")

// transcriptionForm is the request's multipart form and its Content-Type.
// boundary is called until it returns one that occurs in no part.
func transcriptionForm(request TranscriptionRequest, boundary func() string) (string, []byte) {
	fields := [][2]string{{"model", request.Model}}
	if request.Language != "" {
		fields = append(fields, [2]string{"language", request.Language})
	}
	if request.Prompt != "" {
		fields = append(fields, [2]string{"prompt", request.Prompt})
	}
	if request.Temperature != nil {
		fields = append(fields, [2]string{"temperature", strconv.FormatFloat(*request.Temperature, 'f', -1, 64)})
	}
	if request.User != "" {
		fields = append(fields, [2]string{"user", request.User})
	}
	fields = append(fields, [2]string{"response_format", "json"})
	name := request.FileName
	if name == "" {
		name = "audio"
	}
	name = fileNameEscaper.Replace(name)

	b := boundary()
	for occurs(b, request.File, fields) {
		b = boundary()
	}
	var body bytes.Buffer
	for _, field := range fields {
		body.WriteString("--" + b + "\r\nContent-Disposition: form-data; name=\"" + field[0] + "\"\r\n\r\n")
		body.WriteString(field[1])
		body.WriteString("\r\n")
	}
	body.WriteString("--" + b + "\r\nContent-Disposition: form-data; name=\"file\"; filename=\"" + name +
		"\"\r\nContent-Type: application/octet-stream\r\n\r\n")
	body.Write(request.File)
	body.WriteString("\r\n--" + b + "--\r\n")
	return "multipart/form-data; boundary=" + b, body.Bytes()
}

func occurs(boundary string, file []byte, fields [][2]string) bool {
	if bytes.Contains(file, []byte(boundary)) {
		return true
	}
	for _, field := range fields {
		if strings.Contains(field[1], boundary) {
			return true
		}
	}
	return false
}

// usageFromHeaders reads a speech call's X-Gateway-Usage-* headers. A
// header that does not parse counts as absent; usage is nil when none is
// left.
func usageFromHeaders(header http.Header) *Usage {
	var usage Usage
	found := false
	count := func(name string) *int64 {
		values, ok := header[http.CanonicalHeaderKey("X-Gateway-Usage-"+name)]
		if !ok || len(values) == 0 {
			return nil
		}
		value, err := strconv.ParseInt(strings.TrimSpace(values[0]), 10, 64)
		if err != nil || value < 0 {
			return nil
		}
		found = true
		return &value
	}
	text := func(name string) string {
		values, ok := header[http.CanonicalHeaderKey("X-Gateway-Usage-"+name)]
		if !ok || len(values) == 0 {
			return ""
		}
		value := strings.TrimSpace(values[0])
		found = found || value != ""
		return value
	}
	usage.InputTokens = count("Input-Tokens")
	usage.OutputTokens = count("Output-Tokens")
	usage.AudioOutputTokens = count("Audio-Output-Tokens")
	usage.Characters = count("Characters")
	usage.Quality = text("Quality")
	usage.Completeness = text("Completeness")
	if !found {
		return nil
	}
	return &usage
}
