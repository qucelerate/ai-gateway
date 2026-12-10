package gateway

import (
	"encoding/base64"
	"encoding/json"
)

// Message roles of a chat request.
const (
	RoleSystem    = "system"
	RoleDeveloper = "developer"
	RoleUser      = "user"
	RoleAssistant = "assistant"
	RoleTool      = "tool"
)

// Message is one message of a chat request.
type Message struct {
	Role    string `json:"role"`
	Content string `json:"content"`
	// ToolCalls are an assistant message's calls, sent back unchanged
	// before their results; an empty Content is then sent as null.
	ToolCalls []ToolCall `json:"tool_calls,omitempty"`
	// ToolCallID is a tool message's: the id of the call it answers.
	ToolCallID string `json:"tool_call_id,omitempty"`
	// ContentParts are a user message's content as parts, text and
	// images (D-036), sent as the content array in place of Content when
	// not empty. See UserParts.
	ContentParts []ContentPart `json:"-"`
}

// UserParts is a user message made of parts: TextPart, ImagePart,
// ImageURLPart or InputAudioPart. A model alias whose deployments do not
// all take images refuses the request (images_unsupported); one whose
// deployments do not all take audio, audio_input_unsupported.
func UserParts(parts ...ContentPart) Message {
	return Message{Role: RoleUser, ContentParts: parts}
}

// MarshalJSON sends ContentParts as the content array when there are any,
// and an empty content as null on a message that only calls tools, as
// OpenAI documents.
func (m Message) MarshalJSON() ([]byte, error) {
	type plain Message
	if len(m.ContentParts) > 0 {
		return json.Marshal(struct {
			Content []ContentPart `json:"content"`
			plain
		}{m.ContentParts, plain(m)})
	}
	if m.Content == "" && len(m.ToolCalls) > 0 {
		return json.Marshal(struct {
			Content *string `json:"content"`
			plain
		}{nil, plain(m)})
	}
	return json.Marshal(plain(m))
}

// UnmarshalJSON reads content as a string, null (read as empty) or an
// array of content parts (into ContentParts).
func (m *Message) UnmarshalJSON(data []byte) error {
	type plain Message
	wire := struct {
		Content json.RawMessage `json:"content"`
		*plain
	}{plain: (*plain)(m)}
	if err := json.Unmarshal(data, &wire); err != nil {
		return err
	}
	m.Content, m.ContentParts = "", nil
	if len(wire.Content) > 0 && wire.Content[0] == '[' {
		return json.Unmarshal(wire.Content, &m.ContentParts)
	}
	if len(wire.Content) > 0 && string(wire.Content) != "null" {
		return json.Unmarshal(wire.Content, &m.Content)
	}
	return nil
}

// Content part types.
const (
	ContentPartText       = "text"
	ContentPartImage      = "image_url"
	ContentPartInputAudio = "input_audio"
)

// ContentPart is one part of a user message's content (D-036, D-038),
// OpenAI-shaped: text (Text), an image (ImageURL) or an audio clip
// (InputAudio). Text parts are joined with newlines. Build one with
// TextPart, ImagePart, ImageURLPart or InputAudioPart.
type ContentPart struct {
	Type       string      `json:"type"`
	Text       string      `json:"text,omitempty"`
	ImageURL   *ImageURL   `json:"image_url,omitempty"`
	InputAudio *InputAudio `json:"input_audio,omitempty"`
}

// MarshalJSON always sends a text part's text, even when empty.
func (p ContentPart) MarshalJSON() ([]byte, error) {
	if p.Type == ContentPartText {
		return json.Marshal(struct {
			Type string `json:"type"`
			Text string `json:"text"`
		}{p.Type, p.Text})
	}
	type plain ContentPart
	return json.Marshal(plain(p))
}

// ImageURL is an image part's image. URL is a base64 data: URL (PNG, JPEG,
// GIF or WebP, at most 3.75 MB decoded and 8,000 pixels a side, at most 20
// per request); the gateway never fetches URLs. Detail is "auto", "low" or
// "high", read by OpenAI-family providers only; empty sends none.
type ImageURL struct {
	URL    string `json:"url"`
	Detail string `json:"detail,omitempty"`
}

// TextPart is a text content part.
func TextPart(text string) ContentPart {
	return ContentPart{Type: ContentPartText, Text: text}
}

// ImageURLPart is an image content part from a data: URL you built.
func ImageURLPart(url, detail string) ContentPart {
	return ContentPart{Type: ContentPartImage, ImageURL: &ImageURL{URL: url, Detail: detail}}
}

// ImagePart is an image content part from the image's bytes and media type
// (image/png, image/jpeg, image/gif or image/webp), sent as a base64 data:
// URL.
func ImagePart(mediaType string, data []byte, detail string) ContentPart {
	return ImageURLPart(ImageDataURL(mediaType, data), detail)
}

// ImageDataURL is data:<mediaType>;base64,<data>, the form an image part's
// URL takes.
func ImageDataURL(mediaType string, data []byte) string {
	return "data:" + mediaType + ";base64," + base64.StdEncoding.EncodeToString(data)
}

// Audio clip formats for InputAudio.Format.
const (
	AudioFormatWAV = "wav"
	AudioFormatMP3 = "mp3"
)

// InputAudio is an audio part's clip (D-038): Data is the clip in standard
// base64 (no data: prefix), Format is wav or mp3 and must match the bytes.
// A clip is at most 25 MB decoded, at most 4 per request.
type InputAudio struct {
	Data   string `json:"data"`
	Format string `json:"format"`
}

// InputAudioPart is an audio content part from the clip's bytes and format
// (AudioFormatWAV or AudioFormatMP3), sent base64-encoded.
func InputAudioPart(data []byte, format string) ContentPart {
	return ContentPart{Type: ContentPartInputAudio, InputAudio: &InputAudio{
		Data: base64.StdEncoding.EncodeToString(data), Format: format,
	}}
}

// ToolCall is a call the model made to one of the request's tools,
// OpenAI-shaped. Function.Arguments is a JSON object, serialized, as the
// model wrote it: validate it before acting on it.
type ToolCall struct {
	ID       string       `json:"id"`
	Type     string       `json:"type"`
	Function FunctionCall `json:"function"`
}

// FunctionCall is the function a ToolCall calls and its arguments.
type FunctionCall struct {
	Name      string `json:"name"`
	Arguments string `json:"arguments"`
}

// Tool is a function the model may call. Parameters is a JSON Schema
// whose type is object; nil sends none (the gateway takes an empty object).
type Tool struct {
	Type     string             `json:"type"`
	Function FunctionDefinition `json:"function"`
}

// FunctionDefinition names and describes a Tool's function.
type FunctionDefinition struct {
	Name        string          `json:"name"`
	Description string          `json:"description,omitempty"`
	Parameters  json.RawMessage `json:"parameters,omitempty"`
}

// FunctionTool is a Tool calling the function name.
func FunctionTool(name, description string, parameters json.RawMessage) Tool {
	return Tool{Type: "function", Function: FunctionDefinition{name, description, parameters}}
}

// ToolChoice says whether the model must call tools: ToolChoiceAuto,
// ToolChoiceNone, ToolChoiceRequired or ToolChoiceFunction(name).
type ToolChoice struct{ value any }

var (
	ToolChoiceAuto     = ToolChoice{"auto"}
	ToolChoiceNone     = ToolChoice{"none"}
	ToolChoiceRequired = ToolChoice{"required"}
)

// ToolChoiceFunction makes the model call the function name.
func ToolChoiceFunction(name string) ToolChoice {
	return ToolChoice{map[string]any{"type": "function", "function": map[string]string{"name": name}}}
}

func (c ToolChoice) MarshalJSON() ([]byte, error) { return json.Marshal(c.value) }

func (c *ToolChoice) UnmarshalJSON(data []byte) error { return json.Unmarshal(data, &c.value) }

// ResponseFormat asks for structured output (D-040): JSONSchemaFormat makes
// the reply's text JSON matching a schema; ResponseFormatText asks for no
// constraint. A bad format is refused (response_format_invalid), and a model
// alias whose route does not take structured output refuses the request
// (structured_output_unsupported). The answer comes back as the message's
// ordinary text.
type ResponseFormat struct {
	Type       string      `json:"type"`
	JSONSchema *JSONSchema `json:"json_schema,omitempty"`
}

// JSONSchema is a ResponseFormat's schema. Name is 1 to 64 of A-Z, a-z,
// 0-9, _ and -; Schema is a JSON Schema whose type is object. Strict nil is
// not sent.
type JSONSchema struct {
	Name        string          `json:"name"`
	Description string          `json:"description,omitempty"`
	Schema      json.RawMessage `json:"schema"`
	Strict      *bool           `json:"strict,omitempty"`
}

// ResponseFormatText asks for plain text, no constraint.
var ResponseFormatText = ResponseFormat{Type: "text"}

// JSONSchemaFormat is a json_schema ResponseFormat named name; description
// may be empty and strict nil.
func JSONSchemaFormat(name, description string, schema json.RawMessage, strict *bool) ResponseFormat {
	return ResponseFormat{Type: "json_schema", JSONSchema: &JSONSchema{name, description, schema, strict}}
}

// ChatRequest is the body of a chat call. Temperature (0 to 2) and
// MaxTokens (1 to 1048576) are optional; use Float and Int to set them.
type ChatRequest struct {
	Model       string    `json:"model"`
	Messages    []Message `json:"messages"`
	Temperature *float64  `json:"temperature,omitempty"`
	MaxTokens   *int      `json:"max_tokens,omitempty"`
	// Tools the model may call. A model alias that cannot take tools
	// refuses them (tools_unsupported), never drops them.
	Tools      []Tool      `json:"tools,omitempty"`
	ToolChoice *ToolChoice `json:"tool_choice,omitempty"`
	// ParallelToolCalls false asks for at most one call per response.
	ParallelToolCalls *bool `json:"parallel_tool_calls,omitempty"`
	// ResponseFormat asks for structured output; nil sends none.
	ResponseFormat *ResponseFormat `json:"response_format,omitempty"`
	// ReasoningEffort says how hard a reasoning model thinks; empty sends
	// none, the provider's default.
	ReasoningEffort ReasoningEffort `json:"reasoning_effort,omitempty"`
}

// ReasoningEffort is how hard a reasoning model thinks before it answers
// (D-041). A model alias whose route does not take the level refuses the
// request (reasoning_effort_unsupported); a level not listed here is refused
// as reasoning_effort_invalid.
type ReasoningEffort string

// The reasoning efforts a request may name.
const (
	ReasoningEffortNone    ReasoningEffort = "none"
	ReasoningEffortMinimal ReasoningEffort = "minimal"
	ReasoningEffortLow     ReasoningEffort = "low"
	ReasoningEffortMedium  ReasoningEffort = "medium"
	ReasoningEffortHigh    ReasoningEffort = "high"
	ReasoningEffortXHigh   ReasoningEffort = "xhigh"
	ReasoningEffortMax     ReasoningEffort = "max"
)

// EmbeddingRequest is the body of an embeddings call: 1 to 128 non-empty
// strings.
type EmbeddingRequest struct {
	Model string   `json:"model"`
	Input []string `json:"input"`
}

// Image output formats for ImageGenerationRequest.OutputFormat.
const (
	ImageFormatPNG  = "png"
	ImageFormatJPEG = "jpeg"
	ImageFormatWebP = "webp"
)

// ImageGenerationRequest is the body of an image generation call (D-037).
// Prompt is 1 to 32,000 characters. N is 1 to 4 (1 when nil). Size and
// Quality are in the provider's terms ("1024x1024", "16:9"; "high", "2K")
// and must be ones the model alias's route lists; empty means the route's
// default. OutputFormat is png (the default when empty), jpeg or webp. User
// names the end user where the Gateway-End-User header is not sent.
type ImageGenerationRequest struct {
	Model        string `json:"model"`
	Prompt       string `json:"prompt"`
	N            *int   `json:"n,omitempty"`
	Size         string `json:"size,omitempty"`
	Quality      string `json:"quality,omitempty"`
	OutputFormat string `json:"output_format,omitempty"`
	User         string `json:"user,omitempty"`
}

// TranscriptionRequest is a transcription call (D-038), sent as a
// multipart form. File is the clip (FLAC, MP3, MP4/M4A, Ogg, WAV or WebM, at
// most 25 MB), sent exactly as given; the gateway recognises it by its
// bytes. FileName is the form's file name ("audio" when empty). Language is
// an ISO-639-1 code such as "en"; Prompt (at most 4,096 characters) guides
// the transcript's style or vocabulary; Temperature is 0 to 1. Empty and nil
// fields are not sent. User names the end user where the Gateway-End-User
// header is not sent. The client always asks for the json response format.
type TranscriptionRequest struct {
	File        []byte   `json:"-"`
	FileName    string   `json:"-"`
	Model       string   `json:"model"`
	Language    string   `json:"language,omitempty"`
	Prompt      string   `json:"prompt,omitempty"`
	Temperature *float64 `json:"temperature,omitempty"`
	User        string   `json:"user,omitempty"`
}

// Speech response formats for SpeechRequest.ResponseFormat.
const (
	SpeechFormatMP3  = "mp3"
	SpeechFormatOpus = "opus"
	SpeechFormatAAC  = "aac"
	SpeechFormatFLAC = "flac"
	SpeechFormatWAV  = "wav"
	SpeechFormatPCM  = "pcm"
)

// SpeechRequest is the body of a speech call (D-038). Input is 1 to 4,096
// characters; Voice is one of the provider's ("alloy", "nova"; "Kore").
// Instructions say how to speak (gpt-4o-mini-tts only). Speed is 0.25 to 4
// (OpenAI only). ResponseFormat is mp3 (the default when empty), opus, aac,
// flac, wav or pcm; Gemini deployments return wav or pcm only. Deployments
// that cannot honour an option refuse it (audio_options_unsupported). User
// names the end user where the Gateway-End-User header is not sent.
type SpeechRequest struct {
	Model          string   `json:"model"`
	Input          string   `json:"input"`
	Voice          string   `json:"voice"`
	Instructions   string   `json:"instructions,omitempty"`
	Speed          *float64 `json:"speed,omitempty"`
	ResponseFormat string   `json:"response_format,omitempty"`
	User           string   `json:"user,omitempty"`
}

// Float returns a pointer to v, for optional request fields.
func Float(v float64) *float64 { return &v }

// Int returns a pointer to v, for optional request fields.
func Int(v int) *int { return &v }

// Bool returns a pointer to v, for optional request fields.
func Bool(v bool) *bool { return &v }

// Usage reports tokens. A counter the provider did not report is nil, never
// 0. ReasoningTokens is counted apart from OutputTokens; nil means the
// provider does not report reasoning, which is then inside OutputTokens.
// Quality is exact, estimated or unknown; Completeness is complete, partial
// or unavailable.
type Usage struct {
	InputTokens       *int64 `json:"input_tokens"`
	OutputTokens      *int64 `json:"output_tokens"`
	CachedInputTokens *int64 `json:"cached_input_tokens"`
	ReasoningTokens   *int64 `json:"reasoning_tokens"`
	OtherTokens       *int64 `json:"other_tokens"`
	Quality           string `json:"quality"`
	Completeness      string `json:"completeness"`
	// Images is how many images an image generation call returned; nil on
	// every other operation.
	Images *int64 `json:"images,omitempty"`
	// AudioInputTokens are those of InputTokens that were audio; nil where
	// none were counted.
	AudioInputTokens *int64 `json:"audio_input_tokens,omitempty"`
	// AudioOutputTokens are those of OutputTokens that were audio (speech
	// from a model priced by tokens); nil where none were counted.
	AudioOutputTokens *int64 `json:"audio_output_tokens,omitempty"`
	// AudioSeconds is the seconds of audio a transcription heard, rounded
	// up; nil on every other operation.
	AudioSeconds *int64 `json:"audio_seconds,omitempty"`
	// Characters is the characters of input a speech call spoke (Unicode
	// scalar values); nil on every other operation.
	Characters *int64 `json:"characters,omitempty"`
}

// MessageResponse is the assistant message of a choice. Content is empty
// when the model returned only tool calls or a refusal.
type MessageResponse struct {
	Role       string  `json:"role"`
	Content    string  `json:"content"`
	Name       *string `json:"name"`
	ToolCallID *string `json:"tool_call_id"`
	// ToolCalls are the calls the model made; empty when it made none.
	ToolCalls []ToolCall `json:"tool_calls,omitempty"`
}

// ToMessage is this response as the assistant message that continues the
// conversation, its tool calls included.
func (m MessageResponse) ToMessage() Message {
	return Message{Role: "assistant", Content: m.Content, ToolCalls: m.ToolCalls}
}

// Choice is one choice of a chat response. FinishReason is an open string
// (stop, length, tool_calls, ...): handle values you do not know.
type Choice struct {
	Index        int               `json:"index"`
	Message      MessageResponse   `json:"message"`
	FinishReason *string           `json:"finish_reason"`
	ToolCalls    []json.RawMessage `json:"tool_calls"`
	Refusal      *string           `json:"refusal"`
	Safety       []json.RawMessage `json:"safety"`
	Annotations  []json.RawMessage `json:"annotations"`
}

// ChatResponse is a chat completion. RequestID is the X-Request-Id response
// header: quote it when reporting a problem.
type ChatResponse struct {
	ID        string   `json:"id"`
	Model     string   `json:"model"`
	Choices   []Choice `json:"choices"`
	Usage     *Usage   `json:"usage"`
	RequestID string   `json:"request_id,omitempty"`
}

// Content is the first choice's message content, the usual answer.
func (r *ChatResponse) Content() string {
	if len(r.Choices) == 0 {
		return ""
	}
	return r.Choices[0].Message.Content
}

// Embedding is one embedding vector.
type Embedding struct {
	Object    string    `json:"object"`
	Index     int       `json:"index"`
	Embedding []float32 `json:"embedding"`
}

// EmbeddingResponse holds one vector per input, in input order.
type EmbeddingResponse struct {
	Object    string      `json:"object"`
	Model     string      `json:"model"`
	Data      []Embedding `json:"data"`
	Usage     *Usage      `json:"usage"`
	RequestID string      `json:"request_id,omitempty"`
}

// ImageData is one generated image. B64JSON is the image in standard base64;
// RevisedPrompt is the prompt the model drew from, where it rewrote the
// request's (empty otherwise).
type ImageData struct {
	B64JSON       string `json:"b64_json"`
	RevisedPrompt string `json:"revised_prompt,omitempty"`
}

// Bytes decodes the image.
func (d ImageData) Bytes() ([]byte, error) {
	return base64.StdEncoding.DecodeString(d.B64JSON)
}

// ImageGenerationResponse holds the generated images. Created is when they
// were made, in Unix seconds.
type ImageGenerationResponse struct {
	Created   int64       `json:"created"`
	Model     string      `json:"model"`
	Data      []ImageData `json:"data"`
	Usage     *Usage      `json:"usage"`
	RequestID string      `json:"request_id,omitempty"`
}

// TranscriptionResponse is a transcript. Usage is nil when the gateway
// counted nothing.
type TranscriptionResponse struct {
	Text      string `json:"text"`
	Usage     *Usage `json:"usage"`
	RequestID string `json:"request_id,omitempty"`
}

// SpeechResponse is generated speech: Audio is the body's bytes as the
// gateway sent them, ContentType their media type (audio/mpeg, audio/ogg,
// audio/aac, audio/flac, audio/wav or audio/pcm). Usage is read from the
// X-Gateway-Usage-* response headers: nil when none was sent, else only
// the counts sent are set.
type SpeechResponse struct {
	Audio       []byte `json:"audio"`
	ContentType string `json:"content_type"`
	Usage       *Usage `json:"usage"`
	RequestID   string `json:"request_id,omitempty"`
}

// Event is an event of a chat stream. Events this version does not know are
// skipped; a terminal error event ends the stream with a *StreamError.
type Event interface {
	// EventName is the SSE event name.
	EventName() string
}

// ResponseStarted is the first event of a stream.
type ResponseStarted struct {
	Model string `json:"model"`
}

// ChoiceDelta carries more content or refusal text for a choice.
type ChoiceDelta struct {
	ChoiceIndex  int               `json:"choice_index"`
	ContentDelta *string           `json:"content_delta"`
	RefusalDelta *string           `json:"refusal_delta"`
	Annotations  []json.RawMessage `json:"annotations"`
}

// ToolCallDelta is part of a tool call; ID and Name arrive in its first
// delta only.
type ToolCallDelta struct {
	ChoiceIndex    int     `json:"choice_index"`
	ToolCallIndex  int     `json:"tool_call_index"`
	ID             *string `json:"id"`
	Name           *string `json:"name"`
	ArgumentsDelta string  `json:"arguments_delta"`
}

// ChoiceFinished says a choice is complete.
type ChoiceFinished struct {
	ChoiceIndex  int    `json:"choice_index"`
	FinishReason string `json:"finish_reason"`
}

// SafetyAnnotation is a provider safety signal for a choice.
type SafetyAnnotation struct {
	ChoiceIndex int    `json:"choice_index"`
	Category    string `json:"category"`
	Blocked     bool   `json:"blocked"`
}

// UsageEvent is the usage event.
type UsageEvent struct{ Usage }

// ResponseCompleted is the last event of a successful stream.
type ResponseCompleted struct {
	Model string `json:"model"`
	Usage *Usage `json:"usage"`
}

func (ResponseStarted) EventName() string   { return "response.started" }
func (ChoiceDelta) EventName() string       { return "choice.delta" }
func (ToolCallDelta) EventName() string     { return "tool_call.delta" }
func (ChoiceFinished) EventName() string    { return "choice.finished" }
func (SafetyAnnotation) EventName() string  { return "safety.annotation" }
func (UsageEvent) EventName() string        { return "usage" }
func (ResponseCompleted) EventName() string { return "response.completed" }

// decodeEvent returns the typed event, or nil for an event this version does
// not know.
func decodeEvent(name string, data []byte) (Event, error) {
	var event Event
	var err error
	switch name {
	case "response.started":
		var value ResponseStarted
		err = json.Unmarshal(data, &value)
		event = value
	case "choice.delta":
		var value ChoiceDelta
		err = json.Unmarshal(data, &value)
		event = value
	case "tool_call.delta":
		var value ToolCallDelta
		err = json.Unmarshal(data, &value)
		event = value
	case "choice.finished":
		var value ChoiceFinished
		err = json.Unmarshal(data, &value)
		event = value
	case "safety.annotation":
		var value SafetyAnnotation
		err = json.Unmarshal(data, &value)
		event = value
	case "usage":
		var value UsageEvent
		err = json.Unmarshal(data, &value.Usage)
		event = value
	case "response.completed":
		var value ResponseCompleted
		err = json.Unmarshal(data, &value)
		event = value
	default:
		return nil, nil
	}
	if err != nil {
		return nil, err
	}
	return event, nil
}
