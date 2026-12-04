use super::*;
use sha2::{Digest, Sha256};

fn sonic() -> Sonic {
    Sonic::new("amazon.nova-2-sonic-v1:0")
}

fn client(sonic: &mut Sonic, event: Value) -> Outbox {
    let mut out = Outbox::default();
    sonic.client_event(&event.to_string(), &mut out);
    out
}

fn upstream(sonic: &mut Sonic, name: &str, body: Value) -> Outbox {
    let mut out = Outbox::default();
    sonic.upstream_event(json!({"event": {name: body}}), &mut out);
    out
}

fn events(out: &Outbox) -> Vec<Value> {
    out.client
        .iter()
        .map(|text| serde_json::from_str(text).unwrap())
        .collect()
}

fn kinds(out: &Outbox) -> Vec<String> {
    events(out)
        .iter()
        .map(|event| event["type"].as_str().unwrap().to_owned())
        .collect()
}

fn names(out: &Outbox) -> Vec<String> {
    out.upstream
        .iter()
        .map(|event| match event {
            Value::Null => "end".to_owned(),
            event => event["event"]
                .as_object()
                .unwrap()
                .keys()
                .next()
                .unwrap()
                .clone(),
        })
        .collect()
}

fn capped(sonic: &mut Sonic) {
    client(
        sonic,
        json!({"type": "session.update",
               "session": {"type": "realtime", "max_output_tokens": 1000}}),
    );
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[test]
fn sessions_go_to_the_models_region() {
    let base = Url::parse("https://bedrock-runtime.us-east-2.amazonaws.com/").unwrap();
    let (id, region, url) = target(&base, "us-east-2", "amazon.nova-2-sonic-v1:0").unwrap();
    assert_eq!(
        (id.as_str(), region.as_str()),
        ("amazon.nova-2-sonic-v1:0", "us-east-2")
    );
    assert_eq!(
        url.as_str(),
        "https://bedrock-runtime.us-east-2.amazonaws.com/model/amazon.nova-2-sonic-v1%3A0/invoke-with-bidirectional-stream"
    );
    // A foundation-model ARN in another region goes to that region.
    let (id, region, url) = target(
        &base,
        "us-east-2",
        "arn:aws:bedrock:us-east-1::foundation-model/amazon.nova-2-sonic-v1:0",
    )
    .unwrap();
    assert_eq!(
        (id.as_str(), region.as_str()),
        ("amazon.nova-2-sonic-v1:0", "us-east-1")
    );
    assert_eq!(
        url.host_str(),
        Some("bedrock-runtime.us-east-1.amazonaws.com")
    );
    // In the adapter's own region, the id alone.
    let (id, region, _) = target(
        &base,
        "us-east-2",
        "arn:aws:bedrock:us-east-2::foundation-model/amazon.nova-2-sonic-v1:0",
    )
    .unwrap();
    assert_eq!(
        (id.as_str(), region.as_str()),
        ("amazon.nova-2-sonic-v1:0", "us-east-2")
    );
    // An endpoint override serves its own region only.
    let vpc = Url::parse("https://vpce-1.bedrock-runtime.us-east-2.vpce.amazonaws.com/").unwrap();
    let error = target(
        &vpc,
        "us-east-2",
        "arn:aws:bedrock:us-east-1::foundation-model/amazon.nova-2-sonic-v1:0",
    )
    .unwrap_err();
    assert!(error.was_not_sent());
    // Other ARNs (inference profiles) are model ids, as for chat.
    let profile =
        "arn:aws:bedrock:us-east-2:123456789012:inference-profile/us.amazon.nova-2-sonic-v1:0";
    let (id, region, _) = target(&base, "us-east-2", profile).unwrap();
    assert_eq!((id.as_str(), region.as_str()), (profile, "us-east-2"));
    assert!(target(&base, "us-east-2", "bad model").is_err());
}

#[test]
fn event_frames_encode_as_aws_signs_them() {
    // aws-sigv4's event-stream vector: a message with one string header and
    // "test payload", signed at 123456789 s.
    let message = encode_message(
        &encode_headers(&[("some-header", HeaderValue::String("value"))]),
        b"test payload",
    );
    assert_eq!(
        hex(&Sha256::digest(&message)),
        "f2eba0f2e95967ee9fbc6db5e678d2fd599229c0d04b11e4fc8e0f2a02a806c6"
    );
    let date = encode_headers(&[(":date", HeaderValue::Timestamp(123_456_789_000))]);
    assert_eq!(
        hex(&Sha256::digest(&date)),
        "0c0e3b3bf66b59b976181bd7d401927bbd624107303c713fd1e5f3d3c8dd1b1e"
    );
    // And the decoder reads what the encoder writes.
    let frame = chunk(&json!({"event": {"sessionEnd": {}}}));
    let (decoded, used) = decode(&frame, None).unwrap().unwrap();
    assert_eq!(used, frame.len());
    assert_eq!(decoded, Some(json!({"event": {"sessionEnd": {}}})));
    assert!(decode(&frame[..frame.len() - 1], None).unwrap().is_none());
}

/// SigV4's key for `date`, derived here apart from the signer.
fn key(secret: &str, date: &str, region: &str) -> Vec<u8> {
    use hmac::{Hmac, KeyInit, Mac};
    let mac = |key: &[u8], data: &[u8]| {
        let mut mac = Hmac::<Sha256>::new_from_slice(key).unwrap();
        mac.update(data);
        mac.finalize().into_bytes().to_vec()
    };
    let k = mac(format!("AWS4{secret}").as_bytes(), date.as_bytes());
    let k = mac(&k, region.as_bytes());
    let k = mac(&k, b"bedrock");
    mac(&k, b"aws4_request")
}

fn hmac(key: &[u8], data: &[u8]) -> Vec<u8> {
    use hmac::{Hmac, KeyInit, Mac};
    let mut mac = Hmac::<Sha256>::new_from_slice(key).unwrap();
    mac.update(data);
    mac.finalize().into_bytes().to_vec()
}

#[test]
fn each_event_is_signed_chained_to_the_one_before() {
    // A secret made for this run, not a constant: the test needs only that
    // the signatures chain from whatever key it is given.
    let secret = uuid::Uuid::new_v4().simple().to_string();
    let credentials = crate::aws::AwsCredentials {
        access_key_id: "AKIDEXAMPLE".into(),
        secret_access_key: zeroize::Zeroizing::new(secret.clone()),
        session_token: None,
    };
    let url = Url::parse(
        "https://bedrock-runtime.us-east-1.amazonaws.com/model/m/invoke-with-bidirectional-stream",
    )
    .unwrap();
    let request = SignedRequest {
        method: "POST",
        url: &url,
        headers: &[
            ("content-type", "application/vnd.amazon.eventstream"),
            ("x-amz-content-sha256", STREAMING_EVENTS),
        ],
        body: b"",
    };
    // Without the streaming payload hash, nothing is signed.
    assert!(
        crate::aws::sign_streaming(
            &credentials,
            "us-east-1",
            "bedrock",
            &SignedRequest {
                headers: &[],
                ..request
            },
            "20261202T120000Z"
        )
        .is_err()
    );
    let (headers, mut signer) = crate::aws::sign_streaming(
        &credentials,
        "us-east-1",
        "bedrock",
        &SignedRequest {
            method: "POST",
            url: &url,
            headers: &[
                ("content-type", "application/vnd.amazon.eventstream"),
                ("x-amz-content-sha256", STREAMING_EVENTS),
            ],
            body: b"",
        },
        "20261202T120000Z",
    )
    .unwrap();
    let authorization = headers[0].1.to_str().unwrap().to_owned();
    assert!(
        authorization.contains("SignedHeaders=content-type;host;x-amz-content-sha256;x-amz-date")
    );
    let seed = authorization
        .rsplit("Signature=")
        .next()
        .unwrap()
        .to_owned();
    let seconds = 1_796_212_800; // 2026-12-02T12:00:00Z
    let mut previous = seed;
    for message in [chunk(&json!({"event": {"sessionEnd": {}}})), Vec::new()] {
        let frame = sign_event_at(&mut signer, seconds, &message);
        // The frame wraps the message whole, after its signature and date.
        let (decoded_headers, payload) = {
            let headers_len = u32::from_be_bytes(frame[4..8].try_into().unwrap()) as usize;
            (
                frame[12..12 + headers_len].to_vec(),
                frame[12 + headers_len..frame.len() - 4].to_vec(),
            )
        };
        assert_eq!(payload, message);
        let signature = &decoded_headers[1 + 16 + 1 + 2..1 + 16 + 1 + 2 + 32];
        let date = encode_headers(&[(":date", HeaderValue::Timestamp(seconds * 1000))]);
        let string_to_sign = format!(
            "AWS4-HMAC-SHA256-PAYLOAD\n20261202T120000Z\n20261202/us-east-1/bedrock/aws4_request\n{previous}\n{}\n{}",
            hex(&Sha256::digest(&date)),
            hex(&Sha256::digest(&message))
        );
        let expected = hmac(
            &key(&secret, "20261202", "us-east-1"),
            string_to_sign.as_bytes(),
        );
        assert_eq!(signature, expected.as_slice());
        previous = hex(signature);
    }
}

#[test]
fn bedrock_exceptions_end_the_stream_with_their_category() {
    let frame = encode_message(
        &encode_headers(&[
            (":message-type", HeaderValue::String("exception")),
            (
                ":exception-type",
                HeaderValue::String("throttlingException"),
            ),
            (":content-type", HeaderValue::String("application/json")),
        ]),
        br#"{"message":"slow down"}"#,
    );
    let error = decode(&frame, Some("req-1")).unwrap_err();
    assert_eq!(error.category(), ProviderErrorCategory::RateLimited);
    let mut corrupt = chunk(&json!({}));
    let last = corrupt.len() - 1;
    corrupt[last] ^= 1;
    assert!(decode(&corrupt, None).is_err());
}

#[test]
fn the_session_starts_once_with_its_settings_and_the_users_audio() {
    let mut sonic = sonic();
    let mut out = Outbox::default();
    sonic.opened(&mut out);
    assert_eq!(kinds(&out), ["session.created"]);
    capped(&mut sonic);
    let out = client(
        &mut sonic,
        json!({"type": "session.update", "session": {"instructions": "Be brief.",
               "audio": {"output": {"voice": "Tiffany"}},
               "tools": [{"type": "function", "name": "clock", "description": "the time",
                          "parameters": {"type": "object"}}]}}),
    );
    assert_eq!(kinds(&out), ["session.updated"]);
    assert!(out.upstream.is_empty());
    let audio = base64::engine::general_purpose::STANDARD.encode(vec![0_u8; 20_000]);
    let out = client(
        &mut sonic,
        json!({"type": "input_audio_buffer.append", "audio": audio}),
    );
    assert_eq!(
        names(&out),
        [
            "sessionStart",
            "promptStart",
            "contentStart",
            "textInput",
            "contentEnd",
            "contentStart",
            "audioInput",
            "audioInput"
        ]
    );
    let start = &out.upstream[0]["event"]["sessionStart"];
    assert_eq!(start["inferenceConfiguration"]["maxTokens"], 1000);
    let prompt = &out.upstream[1]["event"]["promptStart"];
    assert_eq!(prompt["audioOutputConfiguration"]["voiceId"], "tiffany");
    assert_eq!(
        prompt["audioOutputConfiguration"]["sampleRateHertz"],
        24_000
    );
    assert_eq!(
        prompt["toolConfiguration"]["tools"][0]["toolSpec"]["inputSchema"]["json"],
        r#"{"type":"object"}"#
    );
    assert_eq!(out.upstream[2]["event"]["contentStart"]["role"], "SYSTEM");
    assert_eq!(
        out.upstream[3]["event"]["textInput"]["content"],
        "Be brief."
    );
    let audio_start = &out.upstream[5]["event"]["contentStart"];
    assert_eq!(audio_start["type"], "AUDIO");
    assert_eq!(
        audio_start["audioInputConfiguration"]["sampleRateHertz"],
        24_000
    );
    // Every content names the prompt.
    let prompt_name = prompt["promptName"].clone();
    assert!(out.upstream[2..].iter().all(|event| {
        event["event"].as_object().unwrap().values().next().unwrap()["promptName"] == prompt_name
    }));
    // More audio goes in the same content.
    let out = client(
        &mut sonic,
        json!({"type": "input_audio_buffer.append", "audio": "AAAA"}),
    );
    assert_eq!(names(&out), ["audioInput"]);
    // A change after the start is refused; closing ends it all.
    let out = client(
        &mut sonic,
        json!({"type": "session.update", "session": {"instructions": "Be long."}}),
    );
    assert_eq!(
        events(&out)[0]["error"]["code"],
        "realtime_option_unsupported"
    );
    let mut out = Outbox::default();
    sonic.closing(&mut out);
    assert_eq!(
        names(&out),
        ["contentEnd", "promptEnd", "sessionEnd", "end"]
    );
}

fn usage_event(input_speech: u64, input_text: u64, output_speech: u64, output_text: u64) -> Value {
    json!({"details": {
        "delta": {},
        "total": {"input": {"speechTokens": input_speech, "textTokens": input_text},
                  "output": {"speechTokens": output_speech, "textTokens": output_text}}},
        "totalInputTokens": input_speech + input_text,
        "totalOutputTokens": output_speech + output_text})
}

/// The `response.done` the grace after a response's end gives.
async fn after_grace(sonic: &mut Sonic) -> Value {
    tokio::time::advance(ga::USAGE_GRACE).await;
    let mut out = Outbox::default();
    sonic.on_deadline(&mut out);
    let done = events(&out).pop().expect("the response finished");
    assert_eq!(done["type"], "response.done");
    done
}

#[tokio::test(start_paused = true)]
async fn a_turn_settles_at_what_the_running_totals_added_around_it() {
    let mut sonic = sonic();
    capped(&mut sonic);
    client(
        &mut sonic,
        json!({"type": "session.update",
               "session": {"audio": {"input": {"transcription": {"model": "x"}}}}}),
    );
    client(
        &mut sonic,
        json!({"type": "input_audio_buffer.append", "audio": "AAAA"}),
    );
    // The user's words, transcribed, and counted before the answer starts.
    upstream(
        &mut sonic,
        "contentStart",
        json!({"contentId": "u1", "type": "TEXT", "role": "USER",
               "additionalModelFields": "{\"generationStage\":\"FINAL\"}"}),
    );
    let out = upstream(
        &mut sonic,
        "textOutput",
        json!({"contentId": "u1", "content": "what time is it", "role": "USER"}),
    );
    assert_eq!(
        kinds(&out),
        ["conversation.item.input_audio_transcription.delta"]
    );
    let out = upstream(
        &mut sonic,
        "contentEnd",
        json!({"contentId": "u1", "stopReason": "END_TURN"}),
    );
    assert_eq!(events(&out)[0]["transcript"], "what time is it");
    assert!(
        upstream(&mut sonic, "usageEvent", usage_event(40, 10, 0, 0))
            .client
            .is_empty()
    );
    // The answer: planned text, then speech.
    let out = upstream(
        &mut sonic,
        "contentStart",
        json!({"contentId": "a1", "type": "TEXT", "role": "ASSISTANT",
               "additionalModelFields": "{\"generationStage\":\"SPECULATIVE\"}"}),
    );
    assert_eq!(kinds(&out), ["response.created"]);
    upstream(
        &mut sonic,
        "textOutput",
        json!({"contentId": "a1", "content": "It is noon."}),
    );
    upstream(
        &mut sonic,
        "contentEnd",
        json!({"contentId": "a1", "stopReason": "PARTIAL_TURN"}),
    );
    upstream(
        &mut sonic,
        "contentStart",
        json!({"contentId": "a2", "type": "AUDIO", "role": "ASSISTANT"}),
    );
    let out = upstream(
        &mut sonic,
        "audioOutput",
        json!({"contentId": "a2", "content": "AAAA"}),
    );
    assert!(kinds(&out).contains(&"response.output_audio.delta".to_owned()));
    // The speech ends the turn; its output is reported after, with the
    // user's next words (the next turn's input).
    let out = upstream(
        &mut sonic,
        "contentEnd",
        json!({"contentId": "a2", "stopReason": "END_TURN"}),
    );
    assert!(out.client.is_empty());
    let out = upstream(&mut sonic, "usageEvent", usage_event(47, 10, 60, 15));
    assert!(out.client.is_empty());
    let done = after_grace(&mut sonic).await;
    let reported = &done["response"]["usage"];
    assert_eq!(reported["input_tokens"], 50);
    assert_eq!(reported["input_token_details"]["audio_tokens"], 40);
    assert_eq!(reported["output_tokens"], 75);
    assert_eq!(reported["output_token_details"]["audio_tokens"], 60);
    assert_eq!(
        done["response"]["output"][0]["content"][0]["transcript"],
        "It is noon."
    );

    // The next turn: speech ending PARTIAL_TURN, and only the settled text
    // ending the turn, still ends the response.
    upstream(
        &mut sonic,
        "contentStart",
        json!({"contentId": "u2", "type": "TEXT", "role": "USER",
               "additionalModelFields": "{\"generationStage\":\"FINAL\"}"}),
    );
    upstream(
        &mut sonic,
        "contentEnd",
        json!({"contentId": "u2", "stopReason": "END_TURN"}),
    );
    upstream(
        &mut sonic,
        "contentStart",
        json!({"contentId": "a3", "type": "AUDIO", "role": "ASSISTANT"}),
    );
    upstream(
        &mut sonic,
        "audioOutput",
        json!({"contentId": "a3", "content": "AAAA"}),
    );
    upstream(
        &mut sonic,
        "contentEnd",
        json!({"contentId": "a3", "stopReason": "PARTIAL_TURN"}),
    );
    upstream(
        &mut sonic,
        "contentStart",
        json!({"contentId": "a4", "type": "TEXT", "role": "ASSISTANT",
               "additionalModelFields": "{\"generationStage\":\"FINAL\"}"}),
    );
    upstream(
        &mut sonic,
        "textOutput",
        json!({"contentId": "a4", "content": "Noon, still."}),
    );
    upstream(&mut sonic, "usageEvent", usage_event(47, 10, 90, 20));
    upstream(
        &mut sonic,
        "contentEnd",
        json!({"contentId": "a4", "stopReason": "END_TURN"}),
    );
    let done = after_grace(&mut sonic).await;
    let reported = &done["response"]["usage"];
    // The 7 input tokens reported after the first response ended are this
    // one's; the output, what the totals added since.
    assert_eq!(reported["input_tokens"], 7);
    assert_eq!(reported["output_tokens"], 35);
    assert_eq!(
        done["response"]["output"][0]["content"][0]["transcript"],
        "Noon, still."
    );

    // Output reported once its response finished is never free: it waits
    // for the next response (Nova counts an answer's first tokens before
    // the answer starts), and with input left when Nova's session ends, is
    // settled as a response of its own.
    let out = upstream(&mut sonic, "usageEvent", usage_event(47, 10, 95, 20));
    assert!(out.client.is_empty());
    upstream(&mut sonic, "usageEvent", usage_event(50, 10, 95, 20));
    let mut out = Outbox::default();
    sonic.upstream_closed(&mut out);
    assert_eq!(kinds(&out), ["response.created", "response.done"]);
    assert_eq!(events(&out)[1]["response"]["usage"]["input_tokens"], 3);
    assert_eq!(events(&out)[1]["response"]["usage"]["output_tokens"], 5);
}

#[test]
fn tools_are_called_and_answered_as_contents() {
    let mut sonic = sonic();
    capped(&mut sonic);
    client(
        &mut sonic,
        json!({"type": "input_audio_buffer.append", "audio": "AAAA"}),
    );
    upstream(
        &mut sonic,
        "contentStart",
        json!({"contentId": "t1", "type": "TOOL", "role": "TOOL"}),
    );
    let out = upstream(
        &mut sonic,
        "toolUse",
        json!({"contentId": "t1", "toolUseId": "tu1", "toolName": "clock",
               "content": "{\"tz\":\"UTC\"}"}),
    );
    let call = events(&out)
        .into_iter()
        .find(|e| e["type"] == "response.function_call_arguments.done")
        .unwrap();
    assert_eq!(call["call_id"], "tu1");
    assert_eq!(call["arguments"], "{\"tz\":\"UTC\"}");
    upstream(
        &mut sonic,
        "contentEnd",
        json!({"contentId": "t1", "stopReason": "TOOL_USE"}),
    );
    let out = client(
        &mut sonic,
        json!({"type": "conversation.item.create", "item": {"type": "function_call_output",
               "call_id": "tu1", "output": "noon"}}),
    );
    assert_eq!(names(&out), ["contentStart", "toolResult", "contentEnd"]);
    let start = &out.upstream[0]["event"]["contentStart"];
    assert_eq!(start["toolResultInputConfiguration"]["toolUseId"], "tu1");
    assert_eq!(out.upstream[1]["event"]["toolResult"]["content"], "noon");
    // Nova answers by itself; response.create sends nothing.
    assert!(
        client(&mut sonic, json!({"type": "response.create"}))
            .upstream
            .is_empty()
    );
    // Text sent with response.create is the user's turn.
    client(
        &mut sonic,
        json!({"type": "conversation.item.create", "item": {"type": "message", "role": "user",
               "content": [{"type": "input_text", "text": "and the date?"}]}}),
    );
    let out = client(&mut sonic, json!({"type": "response.create"}));
    assert_eq!(names(&out), ["contentStart", "textInput", "contentEnd"]);
    assert_eq!(
        out.upstream[0]["event"]["contentStart"]["interactive"],
        true
    );
    assert_eq!(
        out.upstream[1]["event"]["textInput"]["content"],
        "and the date?"
    );
}

#[tokio::test(start_paused = true)]
async fn a_barge_in_cancels_the_response() {
    let mut sonic = sonic();
    capped(&mut sonic);
    client(
        &mut sonic,
        json!({"type": "input_audio_buffer.append", "audio": "AAAA"}),
    );
    upstream(
        &mut sonic,
        "contentStart",
        json!({"contentId": "a1", "type": "AUDIO", "role": "ASSISTANT"}),
    );
    upstream(
        &mut sonic,
        "audioOutput",
        json!({"contentId": "a1", "content": "AAAA"}),
    );
    let out = upstream(
        &mut sonic,
        "textOutput",
        json!({"contentId": "x", "content": "{ \"interrupted\" : true }"}),
    );
    assert_eq!(kinds(&out), ["input_audio_buffer.speech_started"]);
    upstream(
        &mut sonic,
        "usageEvent",
        json!({"details": {"total": {"input": {"speechTokens": 3}, "output": {"speechTokens": 2}}}}),
    );
    let done = after_grace(&mut sonic).await;
    assert_eq!(done["response"]["status"], "cancelled");
    assert_eq!(done["response"]["usage"]["output_tokens"], 2);
}

#[test]
fn what_nova_cannot_do_is_refused_before_anything_is_sent() {
    let mut sonic = sonic();
    for session in [
        json!({"audio": {"input": {"turn_detection": null}}}),
        json!({"audio": {"output": {"voice": "Kore"}}}),
        json!({"audio": {"input": {"format": {"type": "audio/pcm", "rate": 16000}}}}),
        json!({"output_modalities": ["text"]}),
    ] {
        let out = client(
            &mut sonic,
            json!({"type": "session.update", "session": session}),
        );
        assert_eq!(
            events(&out)[0]["error"]["code"],
            "realtime_option_unsupported"
        );
        assert!(out.upstream.is_empty());
    }
    let out = client(
        &mut sonic,
        json!({"type": "conversation.item.create", "item": {"type": "message", "role": "system",
               "content": [{"type": "input_text", "text": "x"}]}}),
    );
    assert_eq!(
        events(&out)[0]["error"]["code"],
        "realtime_option_unsupported"
    );
    // Uncapped, nothing starts: the session ends.
    let out = client(
        &mut sonic,
        json!({"type": "input_audio_buffer.append", "audio": "AAAA"}),
    );
    assert!(out.upstream.is_empty());
    assert!(out.failure.is_some());
    // An OpenAI voice is Nova's default.
    let mut sonic = super::Sonic::new("m");
    client(
        &mut sonic,
        json!({"type": "session.update",
               "session": {"max_output_tokens": 10, "audio": {"output": {"voice": "alloy"}}}}),
    );
    let out = client(
        &mut sonic,
        json!({"type": "input_audio_buffer.append", "audio": "AAAA"}),
    );
    assert_eq!(
        out.upstream[1]["event"]["promptStart"]["audioOutputConfiguration"]["voiceId"],
        DEFAULT_VOICE
    );
}

#[tokio::test(start_paused = true)]
async fn the_users_next_turn_in_the_grace_leaves_each_response_its_usage() {
    let mut sonic = sonic();
    capped(&mut sonic);
    client(
        &mut sonic,
        json!({"type": "input_audio_buffer.append", "audio": "AAAA"}),
    );
    let speech = |sonic: &mut Sonic, id: &str| {
        upstream(
            sonic,
            "contentStart",
            json!({"contentId": id, "type": "AUDIO", "role": "ASSISTANT"}),
        );
        upstream(
            sonic,
            "audioOutput",
            json!({"contentId": id, "content": "AAAA"}),
        );
        upstream(
            sonic,
            "contentEnd",
            json!({"contentId": id, "stopReason": "END_TURN"}),
        )
    };
    // The first answer ends before Nova reported anything.
    upstream(&mut sonic, "usageEvent", usage_event(30, 0, 0, 0));
    assert!(
        speech(&mut sonic, "a1")
            .client
            .iter()
            .all(|e| !e.contains("response.done"))
    );
    // The user speaks again within its grace; the next answer starts.
    upstream(
        &mut sonic,
        "contentStart",
        json!({"contentId": "u2", "type": "TEXT", "role": "USER",
               "additionalModelFields": "{\"generationStage\":\"FINAL\"}"}),
    );
    upstream(
        &mut sonic,
        "contentStart",
        json!({"contentId": "a2", "type": "AUDIO", "role": "ASSISTANT"}),
    );
    // The first answer's output, then the user's words, reported now.
    upstream(&mut sonic, "usageEvent", usage_event(30, 0, 40, 5));
    upstream(&mut sonic, "usageEvent", usage_event(55, 0, 40, 5));
    upstream(
        &mut sonic,
        "audioOutput",
        json!({"contentId": "a2", "content": "AAAA"}),
    );
    upstream(&mut sonic, "usageEvent", usage_event(55, 0, 70, 9));
    upstream(
        &mut sonic,
        "contentEnd",
        json!({"contentId": "a2", "stopReason": "END_TURN"}),
    );
    tokio::time::advance(ga::USAGE_GRACE).await;
    let mut out = Outbox::default();
    sonic.on_deadline(&mut out);
    let done: Vec<Value> = events(&out)
        .into_iter()
        .filter(|e| e["type"] == "response.done")
        .collect();
    assert_eq!(done.len(), 2);
    let usage = |e: &Value| {
        (
            e["response"]["usage"]["input_tokens"].as_u64().unwrap(),
            e["response"]["usage"]["output_tokens"].as_u64().unwrap(),
        )
    };
    assert_eq!(usage(&done[0]), (30, 45));
    assert_eq!(usage(&done[1]), (25, 34));
}

#[test]
fn audio_heard_already_is_not_cleared_and_options_are_not_dropped() {
    let mut sonic = sonic();
    capped(&mut sonic);
    let out = client(&mut sonic, json!({"type": "input_audio_buffer.clear"}));
    assert_eq!(kinds(&out), ["input_audio_buffer.cleared"]);
    client(
        &mut sonic,
        json!({"type": "input_audio_buffer.append", "audio": "AAAA"}),
    );
    let out = client(&mut sonic, json!({"type": "input_audio_buffer.clear"}));
    assert_eq!(
        events(&out)[0]["error"]["code"],
        "realtime_option_unsupported"
    );
    assert!(out.upstream.is_empty());
    client(&mut sonic, json!({"type": "input_audio_buffer.commit"}));
    let out = client(&mut sonic, json!({"type": "input_audio_buffer.clear"}));
    assert_eq!(kinds(&out), ["input_audio_buffer.cleared"]);
    for response in [
        json!({"max_output_tokens": 10}),
        json!({"tool_choice": "none"}),
        json!({"instructions": "Shout."}),
    ] {
        let out = client(
            &mut sonic,
            json!({"type": "response.create", "response": response}),
        );
        assert_eq!(
            events(&out)[0]["error"]["code"],
            "realtime_option_unsupported"
        );
        assert!(out.upstream.is_empty());
    }
    // The cap the session fills in is the session's: fine.
    let out = client(
        &mut sonic,
        json!({"type": "response.create", "response": {"max_output_tokens": 1000}}),
    );
    assert!(out.client.is_empty());
}
