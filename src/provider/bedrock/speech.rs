//! Amazon Polly and Amazon Transcribe through a Bedrock (AWS) connection
//! (D-038; the rules are `domain::aws_audio`'s): its region, its
//! credentials, each service's own SigV4 signing name.
//!
//! - **Polly** `SynthesizeSpeech` (`POST /v1/speech`, service `polly`): the
//!   body is the audio, and `x-amzn-RequestCharacters` the characters
//!   billed, which settle the call.
//! - **Transcribe** `TranscribeAudio` (`POST /`, JSON 1.1,
//!   `X-Amz-Target: Transcribe.TranscribeAudio`, service `transcribe`): the
//!   synchronous API, the clip inline as `Media.MediaBytes` (base64) and the
//!   transcript in the response, with each word's timing, which make
//!   `verbose_json`'s segments. Its response states no duration, so the
//!   gateway charges the clip's measured seconds.

use reqwest::header;
use serde_json::{Value, json};

use super::{BedrockAdapter, bounded_bytes, internal_error, protocol_error, send_with_timeout};
use crate::{
    domain::{
        aws_audio::{self, AwsSpeechModel, PollyEngine},
        discovery::{DiscoveredModel, ModelListBuilder},
        inference::{
            AudioCounters, ProviderError, SpeechFormat, SpeechRequest, SpeechResponse,
            TokenCounter, TranscriptSegment, TranscriptionRequest, TranscriptionResponse, Usage,
            UsageSnapshot,
        },
    },
    provider::audio,
};

const POLLY_SERVICE: &str = "polly";
const TRANSCRIBE_SERVICE: &str = "transcribe";
const CHARACTERS_HEADER: &str = "x-amzn-requestcharacters";
const TRANSCRIBE_TARGET: &str = "Transcribe.TranscribeAudio";
const JSON_1_1: &str = "application/x-amz-json-1.1";

/// The Amazon speech models, listed with the connection's Bedrock models
/// (they are not Bedrock's, but the connection's region and credentials
/// serve them): Polly's engines everywhere, Transcribe where
/// `TranscribeAudio` is offered. Never probed: a call costs, and a
/// transcription needs audio.
pub(super) fn push_speech_models(
    models: &mut ModelListBuilder,
    region: &str,
) -> Result<(), ProviderError> {
    for model in aws_audio::AWS_SPEECH_MODELS {
        let id = match model {
            AwsSpeechModel::Polly(engine) => engine.model(),
            AwsSpeechModel::Transcribe => {
                if !aws_audio::TRANSCRIBE_AUDIO_REGIONS.contains(&region) {
                    continue;
                }
                aws_audio::TRANSCRIBE_MODEL
            }
        };
        let listed = DiscoveredModel::new(id, Some(model.display_name()))
            .ok_or_else(internal_error)?
            .with_operations(&[model.operation()]);
        models
            .push_model(listed)
            .map_err(|_| super::super::model_list::too_many_pages())?;
    }
    Ok(())
}

/// `SynthesizeSpeech`'s body for `engine`.
fn polly_body(engine: PollyEngine, request: &SpeechRequest) -> Result<Value, ProviderError> {
    if aws_audio::polly_refusal(request).is_some() {
        return Err(audio::unsupported());
    }
    let (output, rate) =
        aws_audio::polly_output(request.response_format).ok_or_else(audio::unsupported)?;
    let (text, text_type) = aws_audio::polly_text(request);
    Ok(json!({
        "Engine": engine.as_str(),
        "OutputFormat": output,
        "SampleRate": rate,
        "Text": text,
        "TextType": text_type,
        "VoiceId": request.voice,
    }))
}

/// Polly's audio as the format asked for, and the characters it billed.
fn polly_speech(
    body: Vec<u8>,
    characters: Option<u64>,
    request_id: Option<String>,
    model: &str,
    format: SpeechFormat,
) -> Result<SpeechResponse, ProviderError> {
    let audio = match format {
        SpeechFormat::Mp3 | SpeechFormat::Opus => body,
        SpeechFormat::Pcm | SpeechFormat::Wav => {
            if !body.len().is_multiple_of(2) {
                return Err(protocol_error());
            }
            let pcm = aws_audio::resample_16k_to_24k(&body);
            if format == SpeechFormat::Wav {
                audio::wav_from_pcm(&pcm)
            } else {
                pcm
            }
        }
        SpeechFormat::Aac | SpeechFormat::Flac => return Err(protocol_error()),
    };
    let usage = characters
        .map(|characters| {
            UsageSnapshot::final_(Usage::audio(
                None,
                None,
                AudioCounters {
                    characters: Some(TokenCounter::exact(characters)),
                    ..AudioCounters::default()
                },
            ))
        })
        .transpose()
        .map_err(|_| protocol_error())?;
    SpeechResponse::new(request_id, model.to_owned(), format, audio.into(), usage)
        .map_err(|_| protocol_error())
}

/// `TranscribeAudio`'s body: the clip inline, and the language asked for
/// or automatic identification.
fn transcribe_body(request: &TranscriptionRequest) -> Result<Value, ProviderError> {
    if aws_audio::transcribe_refusal(request).is_some() {
        return Err(audio::unsupported());
    }
    let language = aws_audio::transcribe_language(request.language.as_deref())
        .map_err(|_| audio::unsupported())?;
    let mut body = json!({"Media": {"MediaBytes": request.audio.base64()}});
    match language {
        Some(language) => body["Language"] = json!(language),
        None => body["LanguageDetectionMode"] = json!("IDENTIFY_LANGUAGE"),
    }
    Ok(body)
}

/// Sentence ends, after which a segment closes.
const SENTENCE_ENDS: [&str; 6] = [".", "?", "!", "\u{3002}", "\u{ff1f}", "\u{ff01}"];

/// `TranscribeAudio`'s answer: the transcript, segments built from its
/// words (each sentence a segment, timed from its first word's start to
/// its last word's end), and the language (identified, else asked).
fn transcribe_response(
    value: &Value,
    request_id: Option<String>,
    model: &str,
    asked: Option<String>,
) -> Result<TranscriptionResponse, ProviderError> {
    let transcript = value.get("TranscriptResponse").ok_or_else(protocol_error)?;
    let language = transcript
        .get("Metadata")
        .and_then(|metadata| metadata.get("LanguageCode"))
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or(asked);
    let results = transcript.get("Results");
    let text = results
        .and_then(|results| results.get("Transcript"))
        .map(|text| text.as_str().ok_or_else(protocol_error))
        .transpose()?
        .unwrap_or_default();
    let items = results
        .and_then(|results| results.get("Items"))
        .map(|items| items.as_array().ok_or_else(protocol_error))
        .transpose()?
        .map(Vec::as_slice)
        .unwrap_or_default();
    // Chinese and Japanese words are written without spaces between them.
    let spaced = !language
        .as_deref()
        .is_some_and(|language| language.starts_with("zh") || language.starts_with("ja"));
    let mut segments = Vec::new();
    let mut current: Option<TranscriptSegment> = None;
    for item in items {
        let content = item
            .get("Content")
            .and_then(Value::as_str)
            .ok_or_else(protocol_error)?;
        let time = |name: &str| {
            item.get(name)
                .map(|time| {
                    time.as_f64()
                        .filter(|seconds| seconds.is_finite() && *seconds >= 0.0)
                        .ok_or_else(protocol_error)
                })
                .transpose()
        };
        match (time("StartTime")?, time("EndTime")?) {
            // A word.
            (Some(start), Some(end)) => {
                let segment = current.get_or_insert_with(|| TranscriptSegment {
                    start,
                    end,
                    text: String::new(),
                });
                if spaced && !segment.text.is_empty() {
                    segment.text.push(' ');
                }
                segment.text.push_str(content);
                segment.end = end;
            }
            // Punctuation: it follows its word, and may end a sentence.
            (None, None) => {
                if let Some(segment) = current.as_mut() {
                    segment.text.push_str(content);
                }
                if SENTENCE_ENDS.contains(&content)
                    && let Some(segment) = current.take()
                {
                    segments.push(segment);
                }
            }
            _ => return Err(protocol_error()),
        }
    }
    segments.extend(current);
    Ok(
        TranscriptionResponse::new(request_id, model.to_owned(), text.trim().to_owned(), None)
            .map_err(|_| protocol_error())?
            .with_segments(segments, language),
    )
}

impl BedrockAdapter {
    /// Speech from Polly (D-038).
    pub(super) async fn polly_speak(
        &self,
        engine: PollyEngine,
        model: &str,
        request: &SpeechRequest,
    ) -> Result<SpeechResponse, ProviderError> {
        let body =
            serde_json::to_vec(&polly_body(engine, request)?).map_err(|_| internal_error())?;
        let url = self
            .polly_base_url
            .join("v1/speech")
            .map_err(|_| internal_error())?;
        let credentials = self.credentials().await?;
        let amz_date = crate::aws::amz_date_now();
        let signed = crate::aws::sign(
            &credentials,
            &self.region,
            POLLY_SERVICE,
            &crate::aws::SignedRequest {
                method: "POST",
                url: &url,
                headers: &[("content-type", "application/json")],
                body: &body,
            },
            &amz_date,
        )
        .map_err(|_| internal_error())?;
        let mut builder = self
            .client
            .post(url)
            .header(header::CONTENT_TYPE, "application/json")
            .body(body);
        for (name, value) in signed {
            builder = builder.header(name, value);
        }
        let response = send_with_timeout(builder, self.request_timeout).await?;
        if !response.status().is_success() {
            return Err(self.response_error(response).await);
        }
        let header = |name: &str| {
            response
                .headers()
                .get(name)
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned)
        };
        let request_id = header("x-amzn-requestid");
        let characters = match header(CHARACTERS_HEADER) {
            Some(value) => Some(value.trim().parse::<u64>().map_err(|_| protocol_error())?),
            None => None,
        };
        let body = bounded_bytes(
            response,
            audio::response_limit(self.max_response_bytes),
            self.idle_read_timeout,
        )
        .await?;
        polly_speech(body, characters, request_id, model, request.response_format)
    }

    /// A transcript from Transcribe's `TranscribeAudio` (D-038).
    pub(super) async fn transcribe_audio(
        &self,
        model: &str,
        request: &TranscriptionRequest,
    ) -> Result<TranscriptionResponse, ProviderError> {
        let body = transcribe_body(request)?;
        let asked = body
            .get("Language")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let body = serde_json::to_vec(&body).map_err(|_| internal_error())?;
        let url = self.transcribe_base_url.clone();
        let credentials = self.credentials().await?;
        let amz_date = crate::aws::amz_date_now();
        let headers = [
            ("content-type", JSON_1_1),
            ("x-amz-target", TRANSCRIBE_TARGET),
        ];
        let signed = crate::aws::sign(
            &credentials,
            &self.region,
            TRANSCRIBE_SERVICE,
            &crate::aws::SignedRequest {
                method: "POST",
                url: &url,
                headers: &headers,
                body: &body,
            },
            &amz_date,
        )
        .map_err(|_| internal_error())?;
        let mut builder = self.client.post(url).body(body);
        for (name, value) in headers {
            builder = builder.header(name, value);
        }
        for (name, value) in signed {
            builder = builder.header(name, value);
        }
        let response = send_with_timeout(builder, self.request_timeout).await?;
        if !response.status().is_success() {
            return Err(self.response_error(response).await);
        }
        let request_id = response
            .headers()
            .get("x-amzn-requestid")
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        let bytes =
            bounded_bytes(response, self.max_response_bytes, self.idle_read_timeout).await?;
        let value: Value = serde_json::from_slice(&bytes).map_err(|_| protocol_error())?;
        transcribe_response(&value, request_id, model, asked)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::inference::ProviderErrorCategory;
    use crate::domain::media::AudioInput;
    use axum::{Router, body::Body, extract::State, http::HeaderMap, response::Response};
    use std::{
        sync::{Arc, Mutex},
        time::Duration,
    };

    fn credentials() -> crate::aws::AwsCredentials {
        crate::aws::AwsCredentials {
            access_key_id: "AKIDSPEECH".into(),
            secret_access_key: zeroize::Zeroizing::new("speech-secret".into()),
            session_token: None,
        }
    }

    fn adapter(polly: &str, transcribe: &str) -> BedrockAdapter {
        BedrockAdapter::new(&crate::config::BedrockConfig {
            base_url: "http://127.0.0.1:9".into(),
            control_base_url: "http://127.0.0.1:9".into(),
            region: "us-west-2".into(),
            credentials: crate::aws_credentials::AwsCredentialSource::fixed(credentials()),
            sts_endpoint: None,
            s3_base_url: None,
            polly_base_url: Some(polly.into()),
            mantle_base_url: None,
            transcribe_base_url: Some(transcribe.into()),
            request_timeout: Duration::from_secs(5),
            connect_timeout: Duration::from_secs(1),
            max_response_bytes: 1024 * 1024,
        })
        .unwrap()
    }

    fn speech(format: SpeechFormat, speed: Option<f32>) -> SpeechRequest {
        SpeechRequest {
            input: "Hello & bye".into(),
            voice: "Joanna".into(),
            instructions: None,
            speed,
            response_format: format,
            priced_by_character: true,
        }
    }

    /// `ms` of 24 kHz 16-bit mono silence as WAV.
    fn wav(ms: u32) -> Vec<u8> {
        audio::wav_from_pcm(&vec![0u8; (48 * ms) as usize])
    }

    #[derive(Clone, Default)]
    struct Seen(Arc<Mutex<Vec<(HeaderMap, Vec<u8>)>>>);

    async fn serve(app: Router) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        format!("http://{address}")
    }

    #[test]
    fn polly_bodies_name_the_engine_format_and_text() {
        let body = polly_body(PollyEngine::Neural, &speech(SpeechFormat::Mp3, None)).unwrap();
        assert_eq!(
            body,
            json!({"Engine": "neural", "OutputFormat": "mp3", "SampleRate": "24000",
                   "Text": "Hello & bye", "TextType": "text", "VoiceId": "Joanna"})
        );
        let body = polly_body(
            PollyEngine::Generative,
            &speech(SpeechFormat::Pcm, Some(0.5)),
        )
        .unwrap();
        assert_eq!(body["OutputFormat"], "pcm");
        assert_eq!(body["SampleRate"], "16000");
        assert_eq!(body["TextType"], "ssml");
        assert_eq!(
            body["Text"],
            "<speak><prosody rate=\"50%\">Hello &amp; bye</prosody></speak>"
        );
        let opus = polly_body(PollyEngine::Standard, &speech(SpeechFormat::Opus, None)).unwrap();
        assert_eq!(opus["OutputFormat"], "ogg_opus");
        let refused = polly_body(PollyEngine::Standard, &speech(SpeechFormat::Aac, None));
        assert!(refused.unwrap_err().was_not_sent());
    }

    #[tokio::test]
    async fn polly_is_signed_and_settled_on_its_billed_characters() {
        let seen = Seen::default();
        async fn handle(
            State(seen): State<Seen>,
            headers: HeaderMap,
            body: axum::body::Bytes,
        ) -> Response {
            seen.0.lock().unwrap().push((headers, body.to_vec()));
            Response::builder()
                .header("content-type", "audio/pcm")
                .header("x-amzn-RequestCharacters", "11")
                .header("x-amzn-RequestId", "polly-request")
                .body(Body::from(vec![0u8; 32_000]))
                .unwrap()
        }
        let base = serve(
            Router::new()
                .route("/v1/speech", axum::routing::post(handle))
                .with_state(seen.clone()),
        )
        .await;
        let adapter = adapter(&base, "http://127.0.0.1:9");
        let response = adapter
            .polly_speak(
                PollyEngine::Neural,
                "polly.neural",
                &speech(SpeechFormat::Wav, None),
            )
            .await
            .unwrap();
        // A second of 16 kHz PCM, as 24 kHz WAV.
        assert_eq!(response.audio().len(), 44 + 48_000);
        assert_eq!(response.duration_ms(), Some(1000));
        assert_eq!(response.provider_request_id(), Some("polly-request"));
        let usage = response.usage().unwrap().usage();
        assert_eq!(usage.characters(), Some(TokenCounter::exact(11)));
        let (headers, body) = seen.0.lock().unwrap().pop().unwrap();
        let authorization = headers["authorization"].to_str().unwrap();
        assert!(authorization.starts_with("AWS4-HMAC-SHA256 Credential=AKIDSPEECH/"));
        assert!(authorization.contains("/us-west-2/polly/aws4_request"));
        assert!(authorization.contains("SignedHeaders=content-type;host;x-amz-date"));
        let body: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(body["VoiceId"], "Joanna");
    }

    #[tokio::test]
    async fn polly_errors_keep_their_category() {
        async fn handle() -> Response {
            Response::builder()
                .status(400)
                .header("x-amzn-ErrorType", "TextLengthExceededException")
                .body(Body::from(r#"{"message":"too long"}"#))
                .unwrap()
        }
        let base = serve(Router::new().route("/v1/speech", axum::routing::post(handle))).await;
        let error = adapter(&base, "http://127.0.0.1:9")
            .polly_speak(
                PollyEngine::Standard,
                "polly.standard",
                &speech(SpeechFormat::Mp3, None),
            )
            .await
            .unwrap_err();
        assert_eq!(error.http_status(), Some(400));
        assert!(!error.was_not_sent());
    }

    fn transcription(clip: Vec<u8>, language: Option<&str>) -> TranscriptionRequest {
        TranscriptionRequest {
            audio: AudioInput::new(clip, None).unwrap(),
            language: language.map(str::to_owned),
            prompt: None,
            temperature: None,
        }
    }

    /// A fake `TranscribeAudio` answering every call with `answer`.
    async fn fake_transcribe(status: u16, answer: Value) -> (String, Seen) {
        #[derive(Clone)]
        struct Fake {
            seen: Seen,
            status: u16,
            answer: Value,
        }
        async fn handle(
            State(fake): State<Fake>,
            headers: HeaderMap,
            body: axum::body::Bytes,
        ) -> Response {
            fake.seen.0.lock().unwrap().push((headers, body.to_vec()));
            let mut response = Response::builder()
                .status(fake.status)
                .header("content-type", JSON_1_1)
                .header("x-amzn-RequestId", "transcribe-request");
            if let Some(kind) = fake.answer.get("__type").and_then(Value::as_str) {
                response = response.header("x-amzn-ErrorType", kind);
            }
            response.body(Body::from(fake.answer.to_string())).unwrap()
        }
        let seen = Seen::default();
        let base = serve(
            Router::new()
                .route("/", axum::routing::post(handle))
                .with_state(Fake {
                    seen: seen.clone(),
                    status,
                    answer,
                }),
        )
        .await;
        (base, seen)
    }

    /// `TranscribeAudio`'s answer, as its API reference shapes it.
    fn answer() -> Value {
        json!({"TranscriptResponse": {
            "Metadata": {"LanguageCode": "en-US", "MediaFormat": "wav",
                         "MediaSampleRateHertz": 24000},
            "Results": {
                "Transcript": "Hello there. Bye!",
                "Items": [
                    {"Id": 0, "Content": "Hello", "StartTime": 0.1, "EndTime": 0.4},
                    {"Id": 1, "Content": "there", "StartTime": 0.4, "EndTime": 0.7},
                    {"Id": 2, "Content": "."},
                    {"Id": 3, "Content": "Bye", "StartTime": 1.2, "EndTime": 1.5},
                    {"Id": 4, "Content": "!"}
                ]
            }
        }})
    }

    #[tokio::test]
    async fn transcribe_audio_is_signed_and_timed_by_its_words() {
        let (base, seen) = fake_transcribe(200, answer()).await;
        let adapter = adapter("http://127.0.0.1:9", &base);
        let clip = wav(1500);
        let response = adapter
            .transcribe_audio("transcribe.standard", &transcription(clip.clone(), None))
            .await
            .unwrap();
        assert_eq!(response.text(), "Hello there. Bye!");
        assert_eq!(
            response.segments(),
            [
                TranscriptSegment {
                    start: 0.1,
                    end: 0.7,
                    text: "Hello there.".into()
                },
                TranscriptSegment {
                    start: 1.2,
                    end: 1.5,
                    text: "Bye!".into()
                },
            ]
        );
        // Identified, since none was asked.
        assert_eq!(response.language(), Some("en-US"));
        assert_eq!(response.provider_request_id(), Some("transcribe-request"));
        // No duration in the answer: the gateway charges what it measured.
        assert!(response.usage().is_none());
        let (headers, body) = seen.0.lock().unwrap().pop().unwrap();
        assert_eq!(headers["x-amz-target"], "Transcribe.TranscribeAudio");
        assert_eq!(headers["content-type"], "application/x-amz-json-1.1");
        let authorization = headers["authorization"].to_str().unwrap();
        assert!(authorization.contains("/us-west-2/transcribe/aws4_request"));
        assert!(authorization.contains("SignedHeaders=content-type;host;x-amz-date;x-amz-target"));
        let body: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(
            body,
            json!({"Media": {"MediaBytes": base64::Engine::encode(
                       &base64::engine::general_purpose::STANDARD, &clip)},
                   "LanguageDetectionMode": "IDENTIFY_LANGUAGE"})
        );

        // A language asked is sent as its base code, and kept as given back.
        let mut asked = answer();
        asked["TranscriptResponse"]["Metadata"]
            .as_object_mut()
            .unwrap()
            .remove("LanguageCode");
        let (base, seen) = fake_transcribe(200, asked).await;
        let response = adapter_for(&base)
            .transcribe_audio(
                "transcribe.standard",
                &transcription(wav(1500), Some("en-GB")),
            )
            .await
            .unwrap();
        assert_eq!(response.language(), Some("en"));
        let (_, body) = seen.0.lock().unwrap().pop().unwrap();
        let body: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(body["Language"], "en");
        assert!(body.get("LanguageDetectionMode").is_none());
    }

    fn adapter_for(transcribe: &str) -> BedrockAdapter {
        adapter("http://127.0.0.1:9", transcribe)
    }

    #[test]
    fn chinese_and_japanese_words_are_not_spaced_and_silence_is_empty() {
        let value = json!({"TranscriptResponse": {
            "Metadata": {"LanguageCode": "ja-JP"},
            "Results": {"Transcript": "こんにちは。", "Items": [
                {"Content": "こん", "StartTime": 0.0, "EndTime": 0.2},
                {"Content": "にちは", "StartTime": 0.2, "EndTime": 0.6},
                {"Content": "\u{3002}"}
            ]}
        }});
        let response = transcribe_response(&value, None, "transcribe.standard", None).unwrap();
        assert_eq!(response.segments()[0].text, "こんにちは。");
        let silent = json!({"TranscriptResponse": {"Results": {"Transcript": "", "Items": []}}});
        let response = transcribe_response(&silent, None, "m", Some("en".into())).unwrap();
        assert_eq!(response.text(), "");
        assert!(response.segments().is_empty());
        // An answer without a transcript, or a word timed at one end only,
        // is not Transcribe's.
        assert!(transcribe_response(&json!({}), None, "m", None).is_err());
        let half = json!({"TranscriptResponse": {"Results": {"Transcript": "a",
            "Items": [{"Content": "a", "StartTime": 0.0}]}}});
        assert!(transcribe_response(&half, None, "m", None).is_err());
    }

    #[tokio::test]
    async fn transcribe_errors_keep_their_category() {
        for (status, kind, category) in [
            (
                400,
                "BadRequestException",
                ProviderErrorCategory::InvalidRequest,
            ),
            (
                400,
                "LimitExceededException",
                ProviderErrorCategory::RateLimited,
            ),
            (
                500,
                "InternalFailureException",
                ProviderErrorCategory::Unavailable,
            ),
        ] {
            let (base, _) = fake_transcribe(
                status,
                json!({"__type": kind, "Message": "no", "Reason": "invalidAudio"}),
            )
            .await;
            let error = adapter_for(&base)
                .transcribe_audio("transcribe.standard", &transcription(wav(1000), None))
                .await
                .unwrap_err();
            assert_eq!(error.category(), category, "{kind}");
            assert!(!error.was_not_sent());
        }
    }

    #[tokio::test]
    async fn transcribe_refuses_unsent_what_it_cannot_take() {
        let adapter = adapter_for("http://127.0.0.1:9");
        let mut request = transcription(wav(1000), None);
        request.prompt = Some("names".into());
        let error = adapter
            .transcribe_audio("transcribe.standard", &request)
            .await
            .unwrap_err();
        assert!(error.was_not_sent());
        assert_eq!(error.category(), ProviderErrorCategory::UnsupportedFeature);
        // Too short for Transcribe.
        let error = adapter
            .transcribe_audio("transcribe.standard", &transcription(wav(300), None))
            .await
            .unwrap_err();
        assert!(error.was_not_sent());
    }

    #[test]
    fn speech_models_are_listed_with_their_operations() {
        let mut models = ModelListBuilder::default();
        push_speech_models(&mut models, "us-west-2").unwrap();
        let models = models.finish();
        assert_eq!(models.len(), 5);
        let transcribe = models
            .iter()
            .find(|model| model.model == "transcribe.standard")
            .unwrap();
        assert_eq!(
            transcribe.operations.as_deref(),
            Some(&[crate::domain::catalog::CatalogOperation::Transcription][..])
        );
        assert!(models.iter().any(|model| model.model == "polly.generative"));
        // Where TranscribeAudio is not offered, Polly alone.
        let mut models = ModelListBuilder::default();
        push_speech_models(&mut models, "af-south-1").unwrap();
        let models = models.finish();
        assert_eq!(models.len(), 4);
        assert!(models.iter().all(|model| model.model.starts_with("polly.")));
    }
}
