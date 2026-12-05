use serde_json::{Value, json};

use super::*;

fn setup(setup: Value) -> Result<(String, Settings), Close> {
    parse_setup(&json!({ "setup": setup }).to_string())
}

/// A client set up with `config` on a GA session, its setup confirmed.
fn client(config: Value) -> LiveClient {
    let (_, settings) = setup(config).unwrap();
    let mut live = LiveClient::new(settings, Dialect::Ga);
    let mut out = Out::default();
    live.start(&mut out);
    for _ in 0..2 {
        live.session_event(&event("session.updated", json!({})), &mut out);
    }
    live
}

fn event(kind: &str, mut fields: Value) -> String {
    fields["type"] = json!(kind);
    fields.to_string()
}

fn sent(out: &Out) -> Vec<Value> {
    out.session
        .iter()
        .map(|text| serde_json::from_str(text).unwrap())
        .collect()
}

fn types(out: &Out) -> Vec<String> {
    sent(out)
        .iter()
        .map(|event| event["type"].as_str().unwrap().to_owned())
        .collect()
}

fn message(live: &mut LiveClient, message: Value) -> Out {
    let mut out = Out::default();
    live.client_message(&message.to_string(), &mut out);
    out
}

fn from_session(live: &mut LiveClient, kind: &str, fields: Value) -> Out {
    let mut out = Out::default();
    live.session_event(&event(kind, fields), &mut out);
    out
}

fn closed_with(out: &Out, code: u16, needle: &str) {
    let (close, reason) = out.close.clone().expect("closed");
    assert_eq!(close, code, "{reason}");
    assert!(reason.contains(needle), "{reason} lacks {needle}");
    assert!(reason.len() <= 123);
}

fn usage() -> Value {
    json!({"total_tokens": 180, "input_tokens": 100, "output_tokens": 80,
           "input_token_details": {"text_tokens": 40, "audio_tokens": 60, "cached_tokens": 30,
               "cached_tokens_details": {"text_tokens": 20, "audio_tokens": 10}},
           "output_token_details": {"text_tokens": 20, "audio_tokens": 60}})
}

#[test]
fn setup_becomes_one_session_update_answered_when_the_session_confirms_it() {
    let (alias, settings) = setup(json!({
        "model": "models/voice",
        "generationConfig": {
            "responseModalities": ["AUDIO"],
            "maxOutputTokens": 500,
            "speechConfig": {"voiceConfig": {"prebuiltVoiceConfig": {"voiceName": "Puck"}}},
        },
        "systemInstruction": {"parts": [{"text": "Be brief."}]},
        "tools": [{"functionDeclarations": [{
            "name": "weather", "description": "The weather",
            "parameters": {"type": "OBJECT", "properties": {"city": {"type": "STRING"}},
                           "required": ["city"]}}]}],
        "realtimeInputConfig": {
            "automaticActivityDetection": {"silenceDurationMs": 700, "prefixPaddingMs": 200},
            "activityHandling": "NO_INTERRUPTION",
        },
        "inputAudioTranscription": {},
        "outputAudioTranscription": {},
    }))
    .unwrap();
    assert_eq!(alias, "voice");
    let mut live = LiveClient::new(settings, Dialect::Ga);
    let mut out = Out::default();
    live.start(&mut out);
    assert!(live.setup_deadline().is_some());
    assert_eq!(
        sent(&out),
        vec![
            json!({"type": "session.update", "event_id": "gemini_live_setup", "session": {
                "type": "realtime",
                "output_modalities": ["audio"],
                "instructions": "Be brief.",
                "max_output_tokens": 500,
                "tools": [{"type": "function", "name": "weather", "description": "The weather",
                           "parameters": {"type": "object", "properties": {"city": {"type": "string"}},
                                          "required": ["city"]}}],
                "audio": {
                    "input": {"format": {"type": "audio/pcm", "rate": 24000},
                              "turn_detection": {"type": "server_vad", "create_response": true,
                                                 "interrupt_response": false,
                                                 "silence_duration_ms": 700,
                                                 "prefix_padding_ms": 200},
                              "transcription": {"model": "whisper-1"}},
                    "output": {"format": {"type": "audio/pcm", "rate": 24000}, "voice": "Puck"},
                },
            }})
        ]
    );
    // The session's own update (its output cap) first, then the client's.
    let out = from_session(&mut live, "session.created", json!({}));
    assert!(out.client.is_empty());
    let out = from_session(&mut live, "session.updated", json!({}));
    assert!(out.client.is_empty());
    let out = from_session(&mut live, "session.updated", json!({}));
    assert_eq!(out.client, vec![json!({"setupComplete": {}})]);
    assert!(live.setup_deadline().is_none());
    // Later updates are not answered again.
    assert!(
        from_session(&mut live, "session.updated", json!({}))
            .client
            .is_empty()
    );
}

#[test]
fn setup_speaks_the_beta_dialect_to_a_preview_deployment() {
    let (_, settings) = setup(json!({
        "model": "voice",
        "generationConfig": {"responseModalities": ["TEXT"], "maxOutputTokens": 10},
        "realtimeInputConfig": {"automaticActivityDetection": {"disabled": true}},
        "inputAudioTranscription": {},
    }))
    .unwrap();
    let mut live = LiveClient::new(settings, Dialect::Beta);
    let mut out = Out::default();
    live.start(&mut out);
    assert_eq!(
        sent(&out)[0]["session"],
        json!({"modalities": ["text"], "input_audio_format": "pcm16",
               "output_audio_format": "pcm16", "turn_detection": null,
               "input_audio_transcription": {"model": "whisper-1"},
               "max_response_output_tokens": 10})
    );
    // A model turn's text is beta's `text` content.
    let out = message(
        &mut live,
        json!({"clientContent": {"turns": [{"role": "model", "parts": [{"text": "Hi"}]}]}}),
    );
    assert_eq!(sent(&out)[0]["item"]["content"][0]["type"], "text");
}

#[test]
fn what_setup_cannot_carry_is_refused_by_name() {
    for (config, needle) in [
        (json!({}), "setup.model"),
        (
            json!({"model": "v", "sessionResumption": {}}),
            "setup.sessionResumption",
        ),
        (
            json!({"model": "v", "contextWindowCompression": {"slidingWindow": {}}}),
            "setup.contextWindowCompression",
        ),
        (
            json!({"model": "v", "generationConfig": {"temperature": 0.5}}),
            "generationConfig.temperature",
        ),
        (
            json!({"model": "v", "generationConfig": {"responseModalities": ["AUDIO", "TEXT"]}}),
            "responseModalities",
        ),
        (
            json!({"model": "v", "generationConfig": {"speechConfig": {"languageCode": "de-DE"}}}),
            "speechConfig.languageCode",
        ),
        (
            json!({"model": "v", "tools": [{"googleSearch": {}}]}),
            "tools.googleSearch",
        ),
        (
            json!({"model": "v", "realtimeInputConfig": {"automaticActivityDetection":
                {"startOfSpeechSensitivity": "START_SENSITIVITY_LOW"}}}),
            "startOfSpeechSensitivity",
        ),
        (
            json!({"model": "v", "realtimeInputConfig": {"turnCoverage": "TURN_INCLUDES_ALL_INPUT"}}),
            "realtimeInputConfig.turnCoverage",
        ),
        (
            json!({"model": "v", "inputAudioTranscription": {"languageCodes": ["en"]}}),
            "inputAudioTranscription.languageCodes",
        ),
    ] {
        let (code, reason) = setup(config.clone())
            .err()
            .unwrap_or_else(|| panic!("{config}"));
        assert_eq!(code, CLOSE_INVALID);
        assert!(
            reason.starts_with("gemini_request_unsupported: "),
            "{reason}"
        );
        assert!(reason.contains(needle), "{reason} lacks {needle}");
    }
    assert!(parse_setup("{\"realtimeInput\": {}}").is_err());
    assert!(parse_setup("not json").is_err());
    // Python's snake_case is read as well.
    let (alias, settings) = parse_setup(
        &json!({"setup": {"model": "models/v", "generation_config": {"max_output_tokens": 5}}})
            .to_string(),
    )
    .unwrap();
    assert_eq!((alias.as_str(), settings.max_output_tokens), ("v", Some(5)));
}

#[test]
fn audio_is_resampled_to_24_khz_and_split_into_appends() {
    let mut live = client(json!({"model": "v"}));
    // 100 ms of 16 kHz PCM16: 1,600 samples.
    let pcm: Vec<u8> = (0..1_600_i16)
        .flat_map(|sample| (sample % 200).to_le_bytes())
        .collect();
    let data = base64::engine::general_purpose::STANDARD.encode(&pcm);
    let out = message(
        &mut live,
        json!({"realtimeInput": {"audio": {"data": data, "mimeType": "audio/pcm;rate=16000"}}}),
    );
    let events = sent(&out);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["type"], "input_audio_buffer.append");
    let appended = base64::engine::general_purpose::STANDARD
        .decode(events[0]["audio"].as_str().unwrap())
        .unwrap();
    // About one and a half times the samples (the resampler holds back the
    // last few for continuity).
    let samples = appended.len() / 2;
    assert!((2_380..=2_400).contains(&samples), "{samples}");
    // 24 kHz passes as it is; the old mediaChunks form is read too; a
    // large append is split under the session's event bound.
    let big = vec![0_u8; MAX_APPEND_BYTES + 10];
    let out = message(
        &mut live,
        json!({"realtimeInput": {"mediaChunks": [{"mimeType": "audio/pcm;rate=24000",
            "data": base64::engine::general_purpose::STANDARD.encode(&big)}]}}),
    );
    let events = sent(&out);
    assert_eq!(events.len(), 2);
    for event in &events {
        assert!(event.to_string().len() < 1024 * 1024);
    }
    // Images, video and other audio formats are refused by name.
    for (input, needle) in [
        (
            json!({"mediaChunks": [{"mimeType": "image/jpeg", "data": "AAAA"}]}),
            "image/jpeg",
        ),
        (
            json!({"video": {"mimeType": "image/jpeg", "data": "AAAA"}}),
            "realtimeInput.video",
        ),
        (
            json!({"audio": {"mimeType": "audio/pcm", "data": "!!"}}),
            "base64",
        ),
        (json!({"bogus": 1}), "realtimeInput.bogus"),
    ] {
        let mut live = client(json!({"model": "v"}));
        let out = message(&mut live, json!({ "realtimeInput": input }));
        closed_with(&out, CLOSE_INVALID, needle);
        // Nothing more is read once closed.
        assert!(
            message(&mut live, json!({"realtimeInput": {"text": "hi"}}))
                .session
                .is_empty()
        );
    }
}

#[test]
fn text_and_turns_become_items_and_a_response() {
    let mut live = client(json!({"model": "v"}));
    let out = message(&mut live, json!({"realtimeInput": {"text": "Hello"}}));
    assert_eq!(
        sent(&out),
        vec![
            json!({"type": "conversation.item.create", "item": {"type": "message", "role": "user",
                   "content": [{"type": "input_text", "text": "Hello"}]}}),
            json!({"type": "response.create", "event_id": "gemini_live_create"}),
        ]
    );
    // While that response is asked for, more text waits for it, and
    // interrupts it once it starts.
    let out = message(
        &mut live,
        json!({"clientContent": {"turns": [
            {"role": "user", "parts": [{"text": "Earlier"}]},
            {"role": "model", "parts": [{"text": "Noted"}]}], "turnComplete": true}}),
    );
    assert_eq!(
        types(&out),
        vec!["conversation.item.create", "conversation.item.create"]
    );
    assert_eq!(sent(&out)[1]["item"]["role"], "assistant");
    assert_eq!(sent(&out)[1]["item"]["content"][0]["type"], "output_text");
    let out = from_session(
        &mut live,
        "response.created",
        json!({"response": {"id": "r1"}}),
    );
    assert_eq!(types(&out), vec!["response.cancel"]);
    let out = from_session(
        &mut live,
        "response.done",
        json!({"response": {"id": "r1", "status": "cancelled"}}),
    );
    assert_eq!(types(&out), vec!["response.create"]);
    assert_eq!(
        out.client,
        vec![
            json!({"serverContent": {"interrupted": true}}),
            json!({"serverContent": {"turnComplete": true}}),
        ]
    );
    // Context alone asks for nothing.
    let mut live = client(json!({"model": "v"}));
    let out = message(
        &mut live,
        json!({"clientContent": {"turns": [{"parts": [{"text": "Context"}]}], "turnComplete": false}}),
    );
    assert_eq!(types(&out), vec!["conversation.item.create"]);
    // Parts other than text are refused.
    let out = message(
        &mut live,
        json!({"clientContent": {"turns": [{"parts": [{"inlineData": {"mimeType": "image/png", "data": ""}}]}]}}),
    );
    closed_with(&out, CLOSE_INVALID, "clientContent.turns.parts.inlineData");
}

#[test]
fn a_response_becomes_model_turn_parts_transcripts_and_usage() {
    let mut live = client(json!({"model": "v", "outputAudioTranscription": {},
                                 "inputAudioTranscription": {}}));
    from_session(
        &mut live,
        "response.created",
        json!({"response": {"id": "r1"}}),
    );
    let out = from_session(
        &mut live,
        "response.output_audio.delta",
        json!({"delta": "QUJD"}),
    );
    assert_eq!(
        out.client,
        vec![json!({"serverContent": {"modelTurn": {"parts": [
            {"inlineData": {"mimeType": "audio/pcm;rate=24000", "data": "QUJD"}}]}}})]
    );
    let out = from_session(
        &mut live,
        "response.output_audio_transcript.delta",
        json!({"delta": "it is"}),
    );
    assert_eq!(
        out.client,
        vec![json!({"serverContent": {"outputTranscription": {"text": "it is"}}})]
    );
    let out = from_session(
        &mut live,
        "response.output_text.delta",
        json!({"delta": "x"}),
    );
    assert_eq!(
        out.client,
        vec![json!({"serverContent": {"modelTurn": {"parts": [{"text": "x"}]}}})]
    );
    // The user's transcript: in pieces where they come so, else whole.
    let out = from_session(
        &mut live,
        "conversation.item.input_audio_transcription.delta",
        json!({"item_id": "i1", "delta": "what"}),
    );
    assert_eq!(
        out.client,
        vec![json!({"serverContent": {"inputTranscription": {"text": "what"}}})]
    );
    let out = from_session(
        &mut live,
        "conversation.item.input_audio_transcription.completed",
        json!({"item_id": "i1", "transcript": "what time"}),
    );
    assert!(out.client.is_empty());
    let out = from_session(
        &mut live,
        "conversation.item.input_audio_transcription.completed",
        json!({"item_id": "i2", "transcript": "is it"}),
    );
    assert_eq!(
        out.client,
        vec![json!({"serverContent": {"inputTranscription": {"text": "is it"}}})]
    );
    let out = from_session(
        &mut live,
        "response.done",
        json!({"response": {"id": "r1", "status": "completed", "usage": usage()}}),
    );
    assert_eq!(
        out.client,
        vec![
            json!({"serverContent": {"generationComplete": true}}),
            json!({"serverContent": {"turnComplete": true}, "usageMetadata": {
                "promptTokenCount": 100, "responseTokenCount": 80, "totalTokenCount": 180,
                "cachedContentTokenCount": 30,
                "promptTokensDetails": [{"modality": "TEXT", "tokenCount": 40},
                                        {"modality": "AUDIO", "tokenCount": 60}],
                "responseTokensDetails": [{"modality": "TEXT", "tokenCount": 20},
                                          {"modality": "AUDIO", "tokenCount": 60}],
                "cacheTokensDetails": [{"modality": "TEXT", "tokenCount": 20},
                                       {"modality": "AUDIO", "tokenCount": 10}]}}),
        ]
    );
    // Without transcription asked for, transcripts are not sent; the
    // beta dialect's names are read too.
    let mut live = client(json!({"model": "v"}));
    assert!(
        from_session(
            &mut live,
            "response.audio_transcript.delta",
            json!({"delta": "x"})
        )
        .client
        .is_empty()
    );
    assert_eq!(
        from_session(&mut live, "response.audio.delta", json!({"delta": "QQ=="}))
            .client
            .len(),
        1
    );
}

#[test]
fn a_tool_call_round_trips_by_id() {
    let mut live = client(json!({"model": "v"}));
    message(&mut live, json!({"realtimeInput": {"text": "Weather?"}}));
    from_session(
        &mut live,
        "response.created",
        json!({"response": {"id": "r1"}}),
    );
    from_session(
        &mut live,
        "response.output_item.done",
        json!({"item": {"type": "function_call", "call_id": "call_1", "name": "weather",
                        "arguments": "{\"city\":\"Paris\"}"}}),
    );
    let out = from_session(
        &mut live,
        "response.done",
        json!({"response": {"id": "r1", "status": "completed", "usage": usage(), "output": [
            {"type": "function_call", "call_id": "call_1", "name": "weather",
             "arguments": "{\"city\":\"Paris\"}"}]}}),
    );
    // One call, though both events name it; no turnComplete: the turn goes
    // on with the response.
    assert_eq!(out.client.len(), 1);
    assert_eq!(
        out.client[0]["toolCall"],
        json!({"functionCalls": [{"id": "call_1", "name": "weather", "args": {"city": "Paris"}}]})
    );
    assert_eq!(out.client[0]["usageMetadata"]["promptTokenCount"], 100);
    // An id no call has is refused; the call's own is answered.
    let mut other = client(json!({"model": "v"}));
    let out = message(
        &mut other,
        json!({"toolResponse": {"functionResponses": [{"id": "call_1", "name": "weather",
                                                        "response": {}}]}}),
    );
    closed_with(&out, CLOSE_INVALID, "call_1");
    let out = message(
        &mut live,
        json!({"toolResponse": {"functionResponses": [{"id": "call_1", "name": "weather",
                                                        "response": {"temp": 21}}]}}),
    );
    assert_eq!(
        sent(&out),
        vec![
            json!({"type": "conversation.item.create", "item": {"type": "function_call_output",
                   "call_id": "call_1", "output": "{\"temp\":21}"}}),
            json!({"type": "response.create", "event_id": "gemini_live_create"}),
        ]
    );
    // Answered once.
    let out = message(
        &mut live,
        json!({"toolResponse": {"functionResponses": [{"id": "call_1", "response": {}}]}}),
    );
    closed_with(&out, CLOSE_INVALID, "call_1");
}

#[test]
fn speech_over_the_model_interrupts_it() {
    let mut live = client(json!({"model": "v"}));
    from_session(
        &mut live,
        "response.created",
        json!({"response": {"id": "r1"}}),
    );
    let out = from_session(&mut live, "input_audio_buffer.speech_started", json!({}));
    assert_eq!(
        out.client,
        vec![json!({"serverContent": {"interrupted": true}})]
    );
    // The session cancels the response: not told twice.
    let out = from_session(
        &mut live,
        "response.done",
        json!({"response": {"id": "r1", "status": "cancelled"}}),
    );
    assert_eq!(
        out.client,
        vec![json!({"serverContent": {"turnComplete": true}})]
    );
    // Speech with nothing said is no interruption.
    let out = from_session(&mut live, "input_audio_buffer.speech_started", json!({}));
    assert!(out.client.is_empty());
}

#[test]
fn manual_turns_commit_on_activity_end() {
    let mut live = client(json!({"model": "v", "realtimeInputConfig":
        {"automaticActivityDetection": {"disabled": true}}}));
    let audio = base64::engine::general_purpose::STANDARD.encode(vec![0_u8; 9_600]);
    let out = message(&mut live, json!({"realtimeInput": {"activityStart": {}}}));
    assert!(out.session.is_empty());
    message(
        &mut live,
        json!({"realtimeInput": {"audio": {"mimeType": "audio/pcm;rate=24000", "data": audio}}}),
    );
    let out = message(&mut live, json!({"realtimeInput": {"activityEnd": {}}}));
    assert_eq!(
        types(&out),
        vec!["input_audio_buffer.commit", "response.create"]
    );
    // Too short a turn is not committed; begun before the response asked
    // for started, it cancels that response as it starts.
    message(&mut live, json!({"realtimeInput": {"activityStart": {}}}));
    let out = message(&mut live, json!({"realtimeInput": {"activityEnd": {}}}));
    assert!(out.session.is_empty());
    let out = from_session(
        &mut live,
        "response.created",
        json!({"response": {"id": "r1"}}),
    );
    assert_eq!(types(&out), vec!["response.cancel"]);
    from_session(
        &mut live,
        "response.done",
        json!({"response": {"id": "r1", "status": "cancelled"}}),
    );
    // A new turn over the model's answer cancels it.
    from_session(
        &mut live,
        "response.created",
        json!({"response": {"id": "r2"}}),
    );
    let out = message(&mut live, json!({"realtimeInput": {"activityStart": {}}}));
    assert_eq!(types(&out), vec!["response.cancel"]);
    // With automatic detection, activity signals are refused.
    let mut automatic = client(json!({"model": "v"}));
    let out = message(
        &mut automatic,
        json!({"realtimeInput": {"activityStart": {}}}),
    );
    closed_with(&out, CLOSE_INVALID, "activityStart");
}

#[test]
fn an_audio_stream_that_ends_mid_speech_ends_the_turn() {
    let mut live = client(json!({"model": "v"}));
    let audio = base64::engine::general_purpose::STANDARD.encode(vec![0_u8; 9_600]);
    message(
        &mut live,
        json!({"realtimeInput": {"audio": {"mimeType": "audio/pcm;rate=24000", "data": audio}}}),
    );
    // Not speaking: nothing to end.
    let out = message(
        &mut live,
        json!({"realtimeInput": {"audioStreamEnd": true}}),
    );
    assert!(out.session.is_empty());
    from_session(&mut live, "input_audio_buffer.speech_started", json!({}));
    let out = message(
        &mut live,
        json!({"realtimeInput": {"audioStreamEnd": true}}),
    );
    assert_eq!(
        types(&out),
        vec!["input_audio_buffer.commit", "response.create"]
    );
}

#[test]
fn errors_close_the_socket_with_googles_codes() {
    for (code, close) in [
        ("realtime_output_cap_exceeded", CLOSE_INVALID),
        ("tools_unsupported", CLOSE_INVALID),
        ("realtime_option_unsupported", CLOSE_INVALID),
        ("provider_failure", CLOSE_ERROR),
        ("realtime_session_expired", CLOSE_NORMAL),
        ("budget_exceeded", CLOSE_POLICY),
    ] {
        let mut live = client(json!({"model": "v"}));
        let out = from_session(
            &mut live,
            "error",
            json!({"error": {"type": "invalid_request_error", "code": code,
                             "message": "x".repeat(300)}}),
        );
        closed_with(&out, close, code);
        // The session's own close after it changes nothing.
        let mut again = Out::default();
        live.session_closed(Some((1008, "budget".into())), &mut again);
        assert!(again.close.is_none());
    }
    // A refusal of the setup says so.
    let (_, settings) = setup(json!({"model": "v"})).unwrap();
    let mut live = LiveClient::new(settings, Dialect::Ga);
    let mut out = Out::default();
    live.start(&mut out);
    let out = from_session(
        &mut live,
        "error",
        json!({"error": {"code": "tools_unsupported", "message": "no tools",
                         "event_id": "gemini_live_setup"}}),
    );
    closed_with(&out, CLOSE_INVALID, "tools_unsupported: setup: no tools");
    // A cancel that came too late is no error.
    let mut live = client(json!({"model": "v"}));
    let out = from_session(
        &mut live,
        "error",
        json!({"error": {"code": "response_cancel_not_active", "event_id": "gemini_live_cancel"}}),
    );
    assert!(out.close.is_none());
    // A failed response is a failure.
    from_session(
        &mut live,
        "response.created",
        json!({"response": {"id": "r1"}}),
    );
    let out = from_session(
        &mut live,
        "response.done",
        json!({"response": {"status": "failed",
                            "status_details": {"error": {"message": "upstream broke"}}}}),
    );
    closed_with(&out, CLOSE_ERROR, "upstream broke");
    // The session's close, passed on.
    let mut live = client(json!({"model": "v"}));
    let mut out = Out::default();
    live.session_closed(Some((1000, "provider closed the session".into())), &mut out);
    assert_eq!(
        out.close,
        Some((1000, "provider closed the session".to_owned()))
    );
}

#[test]
fn client_messages_it_cannot_read_are_refused() {
    for (text, needle) in [
        ("[]".to_owned(), "JSON object"),
        (
            json!({"setup": {"model": "v"}}).to_string(),
            "setup is sent once",
        ),
        (json!({"bogus": {}}).to_string(), "message.bogus"),
        (
            json!({"toolResponse": {"functionResponses": []}}).to_string(),
            "functionResponses",
        ),
    ] {
        let mut live = client(json!({"model": "v"}));
        let mut out = Out::default();
        live.client_message(&text, &mut out);
        closed_with(&out, CLOSE_INVALID, needle);
    }
    // Python's snake_case top-level names are read.
    let mut live = client(json!({"model": "v"}));
    let out = message(&mut live, json!({"realtime_input": {"text": "Hi"}}));
    assert_eq!(
        types(&out),
        vec!["conversation.item.create", "response.create"]
    );
}

#[test]
fn a_setup_not_confirmed_in_time_fails() {
    let (_, settings) = setup(json!({"model": "v"})).unwrap();
    let mut live = LiveClient::new(settings, Dialect::Ga);
    let mut out = Out::default();
    live.start(&mut out);
    let mut out = Out::default();
    live.setup_timed_out(&mut out);
    closed_with(&out, CLOSE_ERROR, "not set up in time");
}

#[test]
fn close_reasons_fit_a_frame() {
    assert_eq!(close_reason("short"), "short");
    let long = "é".repeat(100);
    let cut = close_reason(&long);
    assert!(cut.len() <= 123 && long.starts_with(&cut));
}

#[test]
fn the_model_answers_once_every_call_is_answered() {
    let mut live = client(json!({"model": "v"}));
    message(&mut live, json!({"realtimeInput": {"text": "Weather?"}}));
    from_session(
        &mut live,
        "response.created",
        json!({"response": {"id": "r1"}}),
    );
    from_session(
        &mut live,
        "response.done",
        json!({"response": {"id": "r1", "status": "completed", "output": [
            {"type": "function_call", "call_id": "a", "name": "weather", "arguments": "{}"},
            {"type": "function_call", "call_id": "b", "name": "weather", "arguments": "{}"}]}}),
    );
    // The first answer goes to the session, and the model waits on.
    let out = message(
        &mut live,
        json!({"toolResponse": {"functionResponses": [{"id": "a", "response": {}}]}}),
    );
    assert_eq!(types(&out), vec!["conversation.item.create"]);
    let out = message(
        &mut live,
        json!({"toolResponse": {"functionResponses": [{"id": "b", "response": {}}]}}),
    );
    assert_eq!(
        types(&out),
        vec!["conversation.item.create", "response.create"]
    );
}

#[test]
fn each_response_carries_the_clients_output_limit() {
    let mut live = client(json!({"model": "v", "generationConfig": {"maxOutputTokens": 50}}));
    let out = message(&mut live, json!({"realtimeInput": {"text": "Hi"}}));
    let create = sent(&out).pop().unwrap();
    assert_eq!(create["type"], "response.create");
    assert_eq!(create["response"]["max_output_tokens"], 50);
    // Without one, the session's cap applies as it fills it in.
    let mut unlimited = client(json!({"model": "v"}));
    let out = message(&mut unlimited, json!({"realtimeInput": {"text": "Hi"}}));
    assert!(sent(&out).pop().unwrap().get("response").is_none());
}

#[test]
fn a_turn_of_exactly_100_ms_at_16_khz_commits() {
    let mut live = client(json!({"model": "v", "realtimeInputConfig":
        {"automaticActivityDetection": {"disabled": true}}}));
    // 1,600 samples at 16 kHz: 100 ms, which the resampler makes 2 bytes
    // short of 100 ms at 24 kHz.
    let audio = base64::engine::general_purpose::STANDARD.encode(vec![0_u8; 3_200]);
    message(&mut live, json!({"realtimeInput": {"activityStart": {}}}));
    let out = message(
        &mut live,
        json!({"realtimeInput": {"audio": {"mimeType": "audio/pcm;rate=16000", "data": audio}}}),
    );
    let appended: usize = sent(&out)
        .iter()
        .map(|event| {
            base64::engine::general_purpose::STANDARD
                .decode(event["audio"].as_str().unwrap())
                .unwrap()
                .len()
        })
        .sum();
    assert!(appended < MIN_COMMIT_BYTES, "{appended}");
    let out = message(&mut live, json!({"realtimeInput": {"activityEnd": {}}}));
    assert_eq!(
        types(&out),
        vec![
            "input_audio_buffer.append",
            "input_audio_buffer.commit",
            "response.create"
        ]
    );
    let padded = base64::engine::general_purpose::STANDARD
        .decode(sent(&out)[0]["audio"].as_str().unwrap())
        .unwrap();
    assert_eq!(appended + padded.len(), MIN_COMMIT_BYTES);
    assert!(padded.iter().all(|byte| *byte == 0));
    // 99 ms is still too short.
    message(&mut live, json!({"realtimeInput": {"activityStart": {}}}));
    let short = base64::engine::general_purpose::STANDARD.encode(vec![0_u8; 3_168]);
    message(
        &mut live,
        json!({"realtimeInput": {"audio": {"mimeType": "audio/pcm;rate=16000", "data": short}}}),
    );
    let out = message(&mut live, json!({"realtimeInput": {"activityEnd": {}}}));
    assert!(out.session.is_empty());
}
