//! OpenAI's streaming wire format (D-049): `stream: true` on
//! `/api/inference/v1/chat/completions` answers with server-sent
//! `chat.completion.chunk` objects ending with `data: [DONE]`, encoded from
//! the same accounted event stream the native stream sends, so reservation,
//! settlement, limits, traces, failover and the cache are those of the
//! native stream. Only the encoding differs.

use std::collections::HashSet;

use serde_json::{Map, Value, json};

use crate::domain::inference::{ChatStreamEvent, ProviderError, Usage};

/// The `data: [DONE]` record that ends a stream that completed.
pub(crate) const DONE: &str = "data: [DONE]\n\n";

/// Encodes one request's events as OpenAI chunks. Stateful: a choice's first
/// chunk carries `role`, and a tool call's first delta its `id`, `type` and
/// `function.name`, as OpenAI's clients expect.
pub(crate) struct OpenAiChunks {
    id: String,
    model: String,
    created: i64,
    include_usage: bool,
    /// The choices whose first chunk (with `role`) has been sent.
    started: HashSet<u32>,
    /// The tool calls, by choice and index, whose first delta has been sent.
    calls: HashSet<(u32, u32)>,
    /// The latest interim usage, used when the completion carries none.
    usage: Option<Usage>,
}

impl OpenAiChunks {
    pub(crate) fn new(request_id: &str, model: String, include_usage: bool) -> Self {
        Self {
            id: format!("chatcmpl-{request_id}"),
            model,
            created: chrono::Utc::now().timestamp(),
            include_usage,
            started: HashSet::new(),
            calls: HashSet::new(),
            usage: None,
        }
    }

    /// The records `event` makes: none, one chunk, or, for the completion,
    /// the usage chunk (when asked for) and `[DONE]`.
    pub(crate) fn event(&mut self, event: Result<ChatStreamEvent, ProviderError>) -> String {
        match event {
            Ok(ChatStreamEvent::ResponseStarted(_)) => {
                let mut delta = Map::new();
                delta.insert("content".into(), Value::String(String::new()));
                self.choice(0, delta, None)
            }
            Ok(ChatStreamEvent::ChoiceDelta(value)) => {
                let mut delta = Map::new();
                if let Some(content) = value.content_delta {
                    delta.insert("content".into(), Value::String(content));
                }
                if let Some(reasoning) = value.reasoning_delta {
                    delta.insert("reasoning_content".into(), Value::String(reasoning));
                }
                if let Some(refusal) = value.refusal_delta {
                    delta.insert("refusal".into(), Value::String(refusal));
                }
                if delta.is_empty() {
                    // Annotations alone: OpenAI's chunks carry none.
                    return String::new();
                }
                self.choice(value.choice_index, delta, None)
            }
            Ok(ChatStreamEvent::ToolCallDelta(value)) => {
                let mut function = Map::new();
                let mut call = Map::new();
                call.insert("index".into(), json!(value.tool_call_index));
                if self
                    .calls
                    .insert((value.choice_index, value.tool_call_index))
                {
                    // OpenAI's clients read a call's id and name from its
                    // first delta and refuse one without them.
                    let id = value.id.unwrap_or_else(|| {
                        format!("call_{}_{}", value.choice_index, value.tool_call_index)
                    });
                    call.insert("id".into(), Value::String(id));
                    call.insert("type".into(), Value::String("function".into()));
                    function.insert("name".into(), Value::String(value.name.unwrap_or_default()));
                }
                function.insert("arguments".into(), Value::String(value.arguments_delta));
                call.insert("function".into(), Value::Object(function));
                let mut delta = Map::new();
                delta.insert("tool_calls".into(), json!([call]));
                self.choice(value.choice_index, delta, None)
            }
            Ok(ChatStreamEvent::ChoiceFinished(value)) => self.choice(
                value.choice_index(),
                Map::new(),
                Some(finish_reason(value.finish_reason().as_str())),
            ),
            Ok(ChatStreamEvent::SafetyAnnotation(_)) => String::new(),
            Ok(ChatStreamEvent::Usage(snapshot)) => {
                self.usage = Some(snapshot.usage());
                String::new()
            }
            Ok(ChatStreamEvent::ResponseCompleted(completion)) => {
                let mut out = String::new();
                if self.include_usage {
                    let usage = completion
                        .usage()
                        .map(|snapshot| snapshot.usage())
                        .or(self.usage);
                    out.push_str(&self.chunk(
                        Value::Array(Vec::new()),
                        Some(usage.map_or(Value::Null, usage_value)),
                    ));
                }
                out.push_str(DONE);
                out
            }
            Err(error) => error_record(&error),
        }
    }

    fn choice(&mut self, index: u32, delta: Map<String, Value>, finish: Option<&str>) -> String {
        let delta = if self.started.insert(index) {
            let mut first = Map::new();
            first.insert("role".into(), Value::String("assistant".into()));
            first.extend(delta);
            first
        } else {
            delta
        };
        self.chunk(
            json!([{"index": index, "delta": delta, "finish_reason": finish}]),
            None,
        )
    }

    fn chunk(&self, choices: Value, usage: Option<Value>) -> String {
        let mut chunk = json!({
            "id": self.id,
            "object": "chat.completion.chunk",
            "created": self.created,
            "model": self.model,
            "choices": choices,
        });
        if let Some(usage) = usage {
            chunk["usage"] = usage;
        }
        format!("data: {chunk}\n\n")
    }
}

/// A finish reason in OpenAI's terms: `stop`, `length`, `tool_calls` or
/// `content_filter`. Providers' own reasons (Claude's `end_turn`, Gemini's
/// `MAX_TOKENS`) are mapped; one with no OpenAI equivalent is `stop`.
pub(crate) fn finish_reason(reason: &str) -> &'static str {
    match reason {
        "length" | "max_tokens" | "MAX_TOKENS" | "model_context_window_exceeded" => "length",
        "tool_calls" | "tool_use" | "function_call" => "tool_calls",
        "content_filter"
        | "SAFETY"
        | "RECITATION"
        | "BLOCKLIST"
        | "PROHIBITED_CONTENT"
        | "SPII"
        | "IMAGE_SAFETY"
        | "guardrail_intervened"
        | "content_filtered"
        | "refusal" => "content_filter",
        _ => "stop",
    }
}

/// The usage chunk's `usage` in OpenAI's terms. `completion_tokens` counts
/// reasoning, as OpenAI's does; the gateway counts reasoning apart.
fn usage_value(usage: Usage) -> Value {
    let value = |counter: Option<crate::domain::inference::TokenCounter>| {
        counter.and_then(|counter| counter.value())
    };
    // OpenAI's prompt_tokens is the whole prompt. The gateway's input counts
    // cache reads but not cache writes, which Anthropic and Bedrock report as
    // the `other` counter (charged at the cache write price), so they are
    // added back here: a client's token count then matches what was billed.
    let prompt = value(usage.input_tokens())
        .unwrap_or(0)
        .saturating_add(value(usage.other_tokens()).unwrap_or(0));
    let reasoning = value(usage.reasoning_tokens());
    let completion = value(usage.output_tokens())
        .unwrap_or(0)
        .saturating_add(reasoning.unwrap_or(0));
    let mut out = json!({
        "prompt_tokens": prompt,
        "completion_tokens": completion,
        "total_tokens": prompt.saturating_add(completion),
    });
    if let Some(reasoning) = reasoning {
        out["completion_tokens_details"] = json!({"reasoning_tokens": reasoning});
    }
    if let Some(cached) = value(usage.cached_input_tokens()) {
        out["prompt_tokens_details"] = json!({"cached_tokens": cached});
    }
    out
}

/// An error after the stream started, in OpenAI's shape. The stream closes
/// after it, without `[DONE]`; the request is settled as the native stream's
/// is.
fn error_record(error: &ProviderError) -> String {
    let (code, status) = super::inference::provider_event_code(error.category());
    let kind = match status {
        429 => "rate_limit_error",
        422 => "invalid_request_error",
        _ => "server_error",
    };
    let message = match code {
        "provider_rate_limited" => "the provider is rate limiting requests; retry later",
        "provider_unavailable" => "the provider is unavailable; retry later",
        "provider_timeout" => "the provider did not answer in time",
        "provider_invalid_request" => "the provider refused the request as invalid",
        _ => "the provider failed while streaming the answer",
    };
    let record = json!({"error": {
        "message": message,
        "type": kind,
        "code": code,
        "param": null,
        "status": status,
    }});
    format!("data: {record}\n\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::inference::{
        ChoiceFinished, FinishReason, ProviderErrorCategory, ResponseCompletion, ResponseStarted,
        SafeMetadata, StreamChoiceDelta, TokenCounter, ToolCallDelta, UsageSnapshot,
    };

    fn records(text: &str) -> Vec<Value> {
        text.split("\n\n")
            .filter(|record| !record.is_empty())
            .map(|record| {
                let data = record.strip_prefix("data: ").expect("a data record");
                if data == "[DONE]" {
                    Value::String("[DONE]".into())
                } else {
                    serde_json::from_str(data).unwrap()
                }
            })
            .collect()
    }

    fn started() -> Result<ChatStreamEvent, ProviderError> {
        Ok(ChatStreamEvent::ResponseStarted(
            ResponseStarted::new(None, "model".into(), SafeMetadata::default()).unwrap(),
        ))
    }

    fn delta(
        content: Option<&str>,
        reasoning: Option<&str>,
    ) -> Result<ChatStreamEvent, ProviderError> {
        Ok(ChatStreamEvent::ChoiceDelta(StreamChoiceDelta {
            choice_index: 0,
            content_delta: content.map(str::to_owned),
            refusal_delta: None,
            reasoning_delta: reasoning.map(str::to_owned),
            annotations: Vec::new(),
        }))
    }

    fn call(
        id: Option<&str>,
        name: Option<&str>,
        arguments: &str,
    ) -> Result<ChatStreamEvent, ProviderError> {
        Ok(ChatStreamEvent::ToolCallDelta(ToolCallDelta {
            choice_index: 0,
            tool_call_index: 0,
            id: id.map(str::to_owned),
            name: name.map(str::to_owned),
            arguments_delta: arguments.to_owned(),
        }))
    }

    fn finished(reason: &str) -> Result<ChatStreamEvent, ProviderError> {
        Ok(ChatStreamEvent::ChoiceFinished(
            ChoiceFinished::new(0, FinishReason::new(reason)).unwrap(),
        ))
    }

    fn usage() -> Usage {
        Usage::complete(
            TokenCounter::exact(12),
            TokenCounter::exact(5),
            Some(TokenCounter::exact(4)),
            Some(TokenCounter::exact(3)),
            None,
        )
        .unwrap()
    }

    fn completed(usage: Option<Usage>) -> Result<ChatStreamEvent, ProviderError> {
        Ok(ChatStreamEvent::ResponseCompleted(
            ResponseCompletion::new(
                None,
                "model".into(),
                usage.map(|usage| UsageSnapshot::final_(usage).unwrap()),
            )
            .unwrap(),
        ))
    }

    fn encode(
        include_usage: bool,
        events: Vec<Result<ChatStreamEvent, ProviderError>>,
    ) -> Vec<Value> {
        let mut chunks = OpenAiChunks::new("req-1", "chat-default".into(), include_usage);
        let text: String = events
            .into_iter()
            .map(|event| chunks.event(event))
            .collect();
        records(&text)
    }

    #[test]
    fn text_streams_as_chunks_ending_with_done() {
        let out = encode(
            false,
            vec![
                started(),
                delta(Some("Hel"), None),
                delta(Some("lo"), None),
                finished("stop"),
                completed(None),
            ],
        );
        assert_eq!(out.len(), 5);
        for chunk in &out[..4] {
            assert_eq!(chunk["object"], "chat.completion.chunk");
            assert_eq!(chunk["id"], "chatcmpl-req-1");
            assert_eq!(chunk["model"], "chat-default");
            assert!(chunk["created"].is_i64());
            assert!(chunk.get("usage").is_none());
        }
        assert_eq!(
            out[0]["choices"][0]["delta"],
            json!({"role": "assistant", "content": ""})
        );
        assert_eq!(out[0]["choices"][0]["finish_reason"], Value::Null);
        assert_eq!(out[1]["choices"][0]["delta"], json!({"content": "Hel"}));
        assert_eq!(out[2]["choices"][0]["delta"], json!({"content": "lo"}));
        assert_eq!(out[3]["choices"][0]["delta"], json!({}));
        assert_eq!(out[3]["choices"][0]["finish_reason"], "stop");
        assert_eq!(out[4], "[DONE]");
    }

    #[test]
    fn reasoning_streams_as_reasoning_content() {
        let out = encode(
            false,
            vec![
                started(),
                delta(None, Some("think")),
                delta(Some("ok"), None),
                finished("stop"),
                completed(None),
            ],
        );
        assert_eq!(
            out[1]["choices"][0]["delta"],
            json!({"reasoning_content": "think"})
        );
        assert_eq!(out[2]["choices"][0]["delta"], json!({"content": "ok"}));
    }

    #[test]
    fn a_tool_call_streams_in_fragments_with_its_id_and_name_first() {
        let out = encode(
            false,
            vec![
                started(),
                call(Some("call_abc"), Some("get_weather"), ""),
                call(None, None, "{\"city\":"),
                call(None, None, "\"Paris\"}"),
                finished("tool_use"),
                completed(None),
            ],
        );
        assert_eq!(
            out[1]["choices"][0]["delta"]["tool_calls"],
            json!([{"index": 0, "id": "call_abc", "type": "function", "function": {"name": "get_weather", "arguments": ""}}])
        );
        assert_eq!(
            out[2]["choices"][0]["delta"]["tool_calls"],
            json!([{"index": 0, "function": {"arguments": "{\"city\":"}}])
        );
        let arguments: String = out[1..4]
            .iter()
            .map(|chunk| {
                chunk["choices"][0]["delta"]["tool_calls"][0]["function"]["arguments"]
                    .as_str()
                    .unwrap()
                    .to_owned()
            })
            .collect();
        assert_eq!(arguments, "{\"city\":\"Paris\"}");
        assert_eq!(out[4]["choices"][0]["finish_reason"], "tool_calls");
        assert_eq!(out[5], "[DONE]");
    }

    #[test]
    fn a_call_without_an_id_gets_one_and_a_choice_without_started_gets_its_role() {
        let mut chunks = OpenAiChunks::new("r", "m".into(), false);
        let out = records(&chunks.event(call(None, Some("f"), "{}")));
        let delta = &out[0]["choices"][0]["delta"];
        assert_eq!(delta["role"], "assistant");
        assert_eq!(delta["tool_calls"][0]["id"], "call_0_0");
        assert_eq!(delta["tool_calls"][0]["type"], "function");
    }

    #[test]
    fn usage_is_a_last_chunk_only_when_asked_for() {
        let events = || {
            vec![
                started(),
                delta(Some("ok"), None),
                finished("stop"),
                completed(Some(usage())),
            ]
        };
        let out = encode(true, events());
        let last = &out[out.len() - 2];
        assert_eq!(last["choices"], json!([]));
        assert_eq!(
            last["usage"],
            json!({
                "prompt_tokens": 12,
                "completion_tokens": 8,
                "total_tokens": 20,
                "completion_tokens_details": {"reasoning_tokens": 3},
                "prompt_tokens_details": {"cached_tokens": 4},
            })
        );
        assert_eq!(out[out.len() - 1], "[DONE]");
        let out = encode(false, events());
        assert!(out.iter().all(|chunk| chunk.get("usage").is_none()));
    }

    #[test]
    fn prompt_tokens_count_cache_writes() {
        // 30 ordinary input tokens, 1,000 cache reads, 200 cache writes and
        // 12 output tokens, as the Anthropic and Bedrock adapters report them.
        let usage = Usage::complete(
            TokenCounter::exact(1_030),
            TokenCounter::exact(12),
            Some(TokenCounter::exact(1_000)),
            None,
            Some(TokenCounter::exact(200)),
        )
        .unwrap();
        let out = encode(
            true,
            vec![started(), finished("stop"), completed(Some(usage))],
        );
        let usage = &out[out.len() - 2]["usage"];
        assert_eq!(usage["prompt_tokens"], 1_230);
        assert_eq!(usage["total_tokens"], 1_242);
        assert_eq!(usage["prompt_tokens_details"]["cached_tokens"], 1_000);
    }

    #[test]
    fn usage_falls_back_to_the_latest_interim_snapshot() {
        let out = encode(
            true,
            vec![
                started(),
                Ok(ChatStreamEvent::Usage(UsageSnapshot::interim(usage()))),
                finished("stop"),
                completed(None),
            ],
        );
        assert_eq!(out[out.len() - 2]["usage"]["prompt_tokens"], 12);
    }

    #[test]
    fn an_error_after_the_start_is_an_openai_error_without_done() {
        let out = encode(
            false,
            vec![
                started(),
                delta(Some("par"), None),
                Err(ProviderError::new(ProviderErrorCategory::Timeout)),
            ],
        );
        assert_eq!(out.len(), 3);
        assert_eq!(out[2]["error"]["code"], "provider_timeout");
        assert_eq!(out[2]["error"]["type"], "server_error");
        assert!(out[2]["error"]["message"].is_string());
        assert!(!out.contains(&Value::String("[DONE]".into())));
    }

    #[test]
    fn finish_reasons_are_openais() {
        for (reason, expected) in [
            ("stop", "stop"),
            ("end_turn", "stop"),
            ("STOP", "stop"),
            ("length", "length"),
            ("max_tokens", "length"),
            ("MAX_TOKENS", "length"),
            ("tool_calls", "tool_calls"),
            ("content_filter", "content_filter"),
            ("SAFETY", "content_filter"),
            ("something_new", "stop"),
        ] {
            assert_eq!(finish_reason(reason), expected, "{reason}");
        }
    }
}
