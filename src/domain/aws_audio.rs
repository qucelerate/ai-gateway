//! Amazon's speech services, served through a Bedrock (AWS) connection
//! (D-038): Amazon Polly speaks, Amazon Transcribe hears. Neither is a
//! Bedrock model, so the Bedrock adapter lists them itself, under model
//! identifiers of the gateway's own ([`AWS_SPEECH_MODELS`]), in the
//! connection's region, signed with its credentials.
//!
//! - **Polly** (`SynthesizeSpeech`): each engine is a model of its own
//!   (`polly.standard`, `polly.neural`, `polly.long-form`,
//!   `polly.generative`), priced per character. `voice` is a Polly voice ID
//!   (`Joanna`, `Matthew`, ...); OpenAI's voice names are refused rather
//!   than mapped. `mp3` and `opus` (Ogg Opus at 48 kHz) are Polly's own;
//!   `pcm` and `wav` are Polly's 16 kHz PCM resampled to the gateway's
//!   24 kHz. `speed` becomes SSML `<prosody rate>` (20% to 200%), the input
//!   escaped; `instructions` have no equivalent and are refused.
//! - **Transcribe** (`TranscribeAudio`, `transcribe.standard`): the
//!   synchronous API, one request with the clip inline (base64, up to 25
//!   MB, 0.5 seconds to an hour) and the transcript in the response, with
//!   word timings. It takes every container the gateway reads (WAV, MP3,
//!   FLAC, Ogg, MP4/M4A, WebM). `language` is one of its base codes, or
//!   absent for automatic identification; it takes no prompt or
//!   temperature. Priced per second of audio and settled on the clip's
//!   measured duration, since Transcribe reports none: a clip whose
//!   duration the gateway can only bound by its size is refused.

use super::inference::{SpeechFormat, SpeechRequest, TranscriptionRequest};
use super::media::{AudioFormat, DurationSource};

/// Polly's model identifiers start with this.
pub const POLLY_PREFIX: &str = "polly.";
/// The Transcribe (`TranscribeAudio`) model's identifier.
pub const TRANSCRIBE_MODEL: &str = "transcribe.standard";

/// A Polly engine, each its own model and price.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum PollyEngine {
    Standard,
    Neural,
    LongForm,
    Generative,
}

impl PollyEngine {
    pub const ALL: [Self; 4] = [
        Self::Standard,
        Self::Neural,
        Self::LongForm,
        Self::Generative,
    ];

    /// The engine as `SynthesizeSpeech`'s `Engine` names it.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Standard => "standard",
            Self::Neural => "neural",
            Self::LongForm => "long-form",
            Self::Generative => "generative",
        }
    }

    /// The gateway's model identifier for the engine.
    pub const fn model(self) -> &'static str {
        match self {
            Self::Standard => "polly.standard",
            Self::Neural => "polly.neural",
            Self::LongForm => "polly.long-form",
            Self::Generative => "polly.generative",
        }
    }

    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Standard => "Amazon Polly (standard voices)",
            Self::Neural => "Amazon Polly (neural voices)",
            Self::LongForm => "Amazon Polly (long-form voices)",
            Self::Generative => "Amazon Polly (generative voices)",
        }
    }

    /// The list price in US dollars per million characters (the AWS Price
    /// List, `AmazonPolly`, US East (N. Virginia), December 2026); other
    /// regions may differ. Documentation for the admin who prices a
    /// deployment, not a price the gateway applies.
    pub const fn list_usd_per_million_characters(self) -> u32 {
        match self {
            Self::Standard => 4,
            Self::Neural => 16,
            Self::LongForm => 100,
            Self::Generative => 30,
        }
    }
}

/// An Amazon speech model a Bedrock connection serves.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AwsSpeechModel {
    Polly(PollyEngine),
    Transcribe,
}

impl AwsSpeechModel {
    /// The model `model` names, if it is one.
    pub fn of(model: &str) -> Option<Self> {
        if model == TRANSCRIBE_MODEL {
            return Some(Self::Transcribe);
        }
        PollyEngine::ALL
            .into_iter()
            .find(|engine| engine.model() == model)
            .map(Self::Polly)
    }

    /// The one catalog operation the model serves.
    pub fn operation(self) -> super::catalog::CatalogOperation {
        match self {
            Self::Polly(_) => super::catalog::CatalogOperation::Speech,
            Self::Transcribe => super::catalog::CatalogOperation::Transcription,
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::Polly(engine) => engine.display_name(),
            Self::Transcribe => "Amazon Transcribe",
        }
    }
}

/// Every Amazon speech model, as a Bedrock connection lists them.
pub const AWS_SPEECH_MODELS: [AwsSpeechModel; 5] = [
    AwsSpeechModel::Polly(PollyEngine::Standard),
    AwsSpeechModel::Polly(PollyEngine::Neural),
    AwsSpeechModel::Polly(PollyEngine::LongForm),
    AwsSpeechModel::Polly(PollyEngine::Generative),
    AwsSpeechModel::Transcribe,
];

/// `TranscribeAudio`'s list price in US dollars per second ($0.0070 a
/// minute, billed per second with no minimum; announced 2026-11-20). The
/// streaming API's $0.01 a minute is not this path's.
pub const TRANSCRIBE_LIST_USD_PER_MINUTE: &str = "0.0070";

/// The most billed characters one `SynthesizeSpeech` takes.
pub const POLLY_MAX_BILLED_CHARACTERS: u64 = 3_000;
/// The most characters `SynthesizeSpeech`'s text may be, SSML included.
pub const POLLY_MAX_TEXT_CHARACTERS: usize = 6_000;
/// The speed range `<prosody rate>` takes: 20% to 200%.
pub const POLLY_MIN_SPEED: f32 = 0.2;
pub const POLLY_MAX_SPEED: f32 = 2.0;
/// Polly's PCM rate, which the gateway resamples to its own 24 kHz.
pub const POLLY_PCM_SAMPLE_RATE: u32 = 16_000;

/// OpenAI's voice names, refused by Polly speech: Polly's voices are its
/// own, and no mapping would sound like what was asked for.
const OPENAI_VOICES: [&str; 13] = [
    "alloy", "ash", "ballad", "cedar", "coral", "echo", "fable", "marin", "nova", "onyx", "sage",
    "shimmer", "verse",
];

/// Why a Polly deployment cannot speak `request` as asked, or `None`. Each
/// is the detail of `audio_options_unsupported`, refused before anything is
/// held.
pub fn polly_refusal(request: &SpeechRequest) -> Option<&'static str> {
    if matches!(
        request.response_format,
        SpeechFormat::Aac | SpeechFormat::Flac
    ) {
        return Some(
            "an Amazon Polly speech deployment this model alias routes to returns mp3, opus, wav or pcm only",
        );
    }
    if request.instructions.is_some() {
        return Some(
            "an Amazon Polly speech deployment this model alias routes to takes no instructions",
        );
    }
    if request
        .speed
        .is_some_and(|speed| !(POLLY_MIN_SPEED..=POLLY_MAX_SPEED).contains(&speed))
    {
        return Some(
            "an Amazon Polly speech deployment this model alias routes to takes a speed of at most 2",
        );
    }
    if OPENAI_VOICES.contains(&request.voice.to_ascii_lowercase().as_str())
        || request.voice.is_empty()
        || !request
            .voice
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-')
    {
        return Some(
            "an Amazon Polly speech deployment this model alias routes to takes a Polly voice ID such as Joanna",
        );
    }
    if request.characters() > POLLY_MAX_BILLED_CHARACTERS {
        return Some(
            "an Amazon Polly speech deployment this model alias routes to speaks at most 3000 characters a request",
        );
    }
    let (text, _) = polly_text(request);
    if text.chars().count() > POLLY_MAX_TEXT_CHARACTERS {
        return Some(
            "an Amazon Polly speech deployment this model alias routes to speaks at most 3000 characters a request",
        );
    }
    None
}

/// `SynthesizeSpeech`'s `Text` and `TextType`: the input as plain text, or,
/// with a speed, as SSML: the input escaped inside `<prosody rate>`.
pub fn polly_text(request: &SpeechRequest) -> (String, &'static str) {
    let Some(speed) = request.speed else {
        return (request.input.clone(), "text");
    };
    let percent = (speed * 100.0).round().clamp(20.0, 200.0) as u32;
    let mut escaped = String::with_capacity(request.input.len() + 64);
    for c in request.input.chars() {
        match c {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&apos;"),
            c => escaped.push(c),
        }
    }
    (
        format!("<speak><prosody rate=\"{percent}%\">{escaped}</prosody></speak>"),
        "ssml",
    )
}

/// `SynthesizeSpeech`'s `OutputFormat` and `SampleRate` for `format`, which
/// [`polly_refusal`] took: Polly's own for `mp3` and `opus`, its 16 kHz PCM
/// for `pcm` and `wav`.
pub fn polly_output(format: SpeechFormat) -> Option<(&'static str, &'static str)> {
    match format {
        SpeechFormat::Mp3 => Some(("mp3", "24000")),
        SpeechFormat::Opus => Some(("ogg_opus", "48000")),
        SpeechFormat::Pcm | SpeechFormat::Wav => Some(("pcm", "16000")),
        SpeechFormat::Aac | SpeechFormat::Flac => None,
    }
}

/// 16 kHz 16-bit mono PCM as 24 kHz, by linear interpolation: each output
/// sample `j` is read at input position `j * 2 / 3`.
pub fn resample_16k_to_24k(pcm: &[u8]) -> Vec<u8> {
    let input: Vec<i32> = pcm
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| i32::from(i16::from_le_bytes([pair[0], pair[1]])))
        .collect();
    if input.is_empty() {
        return Vec::new();
    }
    let outputs = input.len() * 3 / 2;
    let mut out = Vec::with_capacity(outputs * 2);
    for j in 0..outputs {
        let position = j * 2;
        let (index, fraction) = (position / 3, (position % 3) as i32);
        let a = input[index];
        let b = *input.get(index + 1).unwrap_or(&a);
        let sample = (a * (3 - fraction) + b * fraction) / 3;
        out.extend_from_slice(&(sample as i16).to_le_bytes());
    }
    out
}

/// The regions `TranscribeAudio` is offered in (announced 2026-11-20): a
/// Bedrock connection elsewhere does not list `transcribe.standard`.
pub const TRANSCRIBE_AUDIO_REGIONS: [&str; 13] = [
    "us-east-1",
    "us-east-2",
    "us-west-2",
    "ca-central-1",
    "eu-west-1",
    "eu-west-2",
    "eu-central-1",
    "ap-south-1",
    "ap-southeast-1",
    "ap-southeast-2",
    "ap-northeast-1",
    "ap-northeast-2",
    "sa-east-1",
];

/// The shortest and longest clips `TranscribeAudio` takes.
pub const TRANSCRIBE_MIN_DURATION_MS: u64 = 500;
pub const TRANSCRIBE_MAX_DURATION_MS: u64 = 3_600_000;

/// `TranscribeAudio`'s `Language` for `language`, or `None` (no language
/// asked: `LanguageDetectionMode` `IDENTIFY_LANGUAGE`), or why it cannot
/// be. Transcribe takes base codes (`en`, `es`, `fr`, `it`, `de`, `ja`,
/// `pt`, `ko`) and three Chinese locales; a code with a region is taken as
/// its base (`en-GB` as `en`), and bare `zh` as `zh-CN`.
pub fn transcribe_language(language: Option<&str>) -> Result<Option<String>, &'static str> {
    const BASE: [&str; 8] = ["en", "es", "fr", "it", "de", "ja", "pt", "ko"];
    const CHINESE: [&str; 3] = ["zh-CN", "zh-TW", "zh-HK"];
    let unknown = "an Amazon Transcribe deployment this model alias routes to takes English, Spanish, French, Italian, German, Japanese, Portuguese, Korean or Chinese (zh-CN, zh-TW, zh-HK) only";
    let Some(language) = language else {
        return Ok(None);
    };
    let (base, region) = match language.split_once('-') {
        Some((base, region)) => (base, Some(region)),
        None => (language, None),
    };
    if base.eq_ignore_ascii_case("zh") {
        let locale = match region {
            None => "zh-CN",
            Some(region) => CHINESE
                .into_iter()
                .find(|locale| locale[3..].eq_ignore_ascii_case(region))
                .ok_or(unknown)?,
        };
        return Ok(Some(locale.to_owned()));
    }
    BASE.into_iter()
        .find(|code| code.eq_ignore_ascii_case(base))
        .filter(|_| {
            region.is_none_or(|region| {
                region.len() == 2 && region.chars().all(|c| c.is_ascii_alphabetic())
            })
        })
        .map(|code| Some(code.to_owned()))
        .ok_or(unknown)
}

/// Why a Transcribe deployment cannot transcribe `request` as asked, or
/// `None`: Transcribe takes no prompt and no temperature, only its
/// languages, and clips from half a second to an hour (where the
/// container states the duration). A clip whose duration the gateway can
/// only bound by its size (an MP4 or WebM whose tracks it cannot read, an
/// Ogg of another codec) is refused: Transcribe reports no duration, so it
/// would be charged at that bound, well above what it lasts.
pub fn transcribe_refusal(request: &TranscriptionRequest) -> Option<&'static str> {
    if request.prompt.is_some() {
        return Some("an Amazon Transcribe deployment this model alias routes to takes no prompt");
    }
    if request.temperature.is_some() {
        return Some(
            "an Amazon Transcribe deployment this model alias routes to takes no temperature",
        );
    }
    if let Err(why) = transcribe_language(request.language.as_deref()) {
        return Some(why);
    }
    if request.audio.duration_source() != DurationSource::Container {
        return Some(
            "an Amazon Transcribe deployment this model alias routes to needs a clip whose file states its duration",
        );
    }
    {
        let duration = request.audio.duration_ms();
        if duration < TRANSCRIBE_MIN_DURATION_MS {
            return Some(
                "an Amazon Transcribe deployment this model alias routes to takes clips of at least half a second",
            );
        }
        if duration > TRANSCRIBE_MAX_DURATION_MS {
            return Some(
                "an Amazon Transcribe deployment this model alias routes to takes clips of at most an hour",
            );
        }
    }
    None
}

/// Why a Gemini deployment cannot transcribe `request`, or `None`: Gemini
/// takes WAV, MP3, FLAC and Ogg (as `audio/wav`, `audio/mp3`, `audio/flac`
/// and `audio/ogg`), not MP4 or WebM, inline up to
/// [`GEMINI_MAX_INLINE_AUDIO_BYTES`]; a `temperature` is passed on as its
/// generation temperature. Partner models and endpoints (`publisher/model`)
/// are called for chat only.
pub fn gemini_transcription_refusal(request: &TranscriptionRequest) -> Option<&'static str> {
    if matches!(request.audio.format(), AudioFormat::Mp4 | AudioFormat::Webm) {
        return Some(
            "a Gemini transcription deployment this model alias routes to takes WAV, MP3, FLAC or Ogg audio only",
        );
    }
    if request.audio.bytes() > GEMINI_MAX_INLINE_AUDIO_BYTES {
        return Some(
            "a Gemini transcription deployment this model alias routes to takes clips of at most 14 MB",
        );
    }
    None
}

/// The largest clip sent to Gemini inline: its request is at most 20 MB,
/// and base64 makes the clip a third larger.
pub const GEMINI_MAX_INLINE_AUDIO_BYTES: u64 = 14_000_000;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::media::AudioInput;

    fn speech(format: SpeechFormat, voice: &str) -> SpeechRequest {
        SpeechRequest {
            input: "Tom & Jerry <say> \"hi\"".into(),
            voice: voice.into(),
            instructions: None,
            speed: None,
            response_format: format,
            priced_by_character: true,
        }
    }

    fn wav(channels: u16, bits: u16, tag: u16, rate: u32, frames: &[Vec<u8>]) -> Vec<u8> {
        let data: Vec<u8> = frames.concat();
        let align = channels * bits / 8;
        let mut wav = b"RIFF".to_vec();
        wav.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&tag.to_le_bytes());
        wav.extend_from_slice(&channels.to_le_bytes());
        wav.extend_from_slice(&rate.to_le_bytes());
        wav.extend_from_slice(&(rate * u32::from(align)).to_le_bytes());
        wav.extend_from_slice(&align.to_le_bytes());
        wav.extend_from_slice(&bits.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&(data.len() as u32).to_le_bytes());
        wav.extend_from_slice(&data);
        wav
    }

    #[test]
    fn models_name_their_engines_and_operations() {
        assert_eq!(
            AwsSpeechModel::of("polly.long-form"),
            Some(AwsSpeechModel::Polly(PollyEngine::LongForm))
        );
        assert_eq!(
            AwsSpeechModel::of("transcribe.standard").map(AwsSpeechModel::operation),
            Some(super::super::catalog::CatalogOperation::Transcription)
        );
        assert_eq!(AwsSpeechModel::of("amazon.nova-pro-v1:0"), None);
        for model in AWS_SPEECH_MODELS {
            let id = match model {
                AwsSpeechModel::Polly(engine) => engine.model(),
                AwsSpeechModel::Transcribe => TRANSCRIBE_MODEL,
            };
            assert_eq!(AwsSpeechModel::of(id), Some(model));
            assert!(super::super::catalog::is_audio_model(id), "{id}");
        }
    }

    #[test]
    fn polly_refuses_what_it_cannot_speak() {
        assert_eq!(polly_refusal(&speech(SpeechFormat::Mp3, "Joanna")), None);
        assert_eq!(polly_refusal(&speech(SpeechFormat::Opus, "Joanna")), None);
        assert_eq!(polly_refusal(&speech(SpeechFormat::Wav, "Joanna")), None);
        assert!(polly_refusal(&speech(SpeechFormat::Aac, "Joanna")).is_some());
        assert!(polly_refusal(&speech(SpeechFormat::Flac, "Joanna")).is_some());
        assert!(polly_refusal(&speech(SpeechFormat::Mp3, "alloy")).is_some());
        assert!(polly_refusal(&speech(SpeechFormat::Mp3, "Jo anna")).is_some());
        let mut request = speech(SpeechFormat::Mp3, "Joanna");
        request.instructions = Some("calmly".into());
        assert!(polly_refusal(&request).is_some());
        let mut request = speech(SpeechFormat::Mp3, "Joanna");
        for (speed, refused) in [(0.19, true), (0.2, false), (2.0, false), (2.5, true)] {
            request.speed = Some(speed);
            assert_eq!(polly_refusal(&request).is_some(), refused, "{speed}");
        }
        let mut request = speech(SpeechFormat::Mp3, "Joanna");
        request.input = "a".repeat(3_001);
        assert!(polly_refusal(&request).is_some());
        request.input = "a".repeat(3_000);
        assert!(polly_refusal(&request).is_none());
    }

    #[test]
    fn speed_is_ssml_prosody_with_the_input_escaped() {
        let mut request = speech(SpeechFormat::Mp3, "Joanna");
        assert_eq!(polly_text(&request), (request.input.clone(), "text"));
        request.speed = Some(1.25);
        assert_eq!(
            polly_text(&request),
            (
                "<speak><prosody rate=\"125%\">Tom &amp; Jerry &lt;say&gt; &quot;hi&quot;</prosody></speak>"
                    .to_owned(),
                "ssml"
            )
        );
        request.input = "</prosody><break time=\"10s\"/>".into();
        let (text, _) = polly_text(&request);
        assert!(!text.contains("<break"));
        assert_eq!(text.matches('<').count(), 4);
    }

    #[test]
    fn pcm_is_resampled_to_24_khz() {
        let input: Vec<u8> = [0i16, 300, 600, 900]
            .iter()
            .flat_map(|s| s.to_le_bytes())
            .collect();
        let out = resample_16k_to_24k(&input);
        let samples: Vec<i16> = out
            .as_chunks::<2>()
            .0
            .iter()
            .map(|b| i16::from_le_bytes([b[0], b[1]]))
            .collect();
        assert_eq!(samples, vec![0, 200, 400, 600, 800, 900]);
        // A second at 16 kHz is a second at 24 kHz.
        assert_eq!(resample_16k_to_24k(&vec![0u8; 32_000]).len(), 48_000);
        assert!(resample_16k_to_24k(&[]).is_empty());
        assert_eq!(polly_output(SpeechFormat::Wav), Some(("pcm", "16000")));
        assert_eq!(
            polly_output(SpeechFormat::Opus),
            Some(("ogg_opus", "48000"))
        );
        assert_eq!(polly_output(SpeechFormat::Aac), None);
    }

    #[test]
    fn languages_are_base_codes_or_identified() {
        assert_eq!(transcribe_language(None).unwrap(), None);
        assert_eq!(
            transcribe_language(Some("en")).unwrap().as_deref(),
            Some("en")
        );
        assert_eq!(
            transcribe_language(Some("DE")).unwrap().as_deref(),
            Some("de")
        );
        assert_eq!(
            transcribe_language(Some("en-gb")).unwrap().as_deref(),
            Some("en")
        );
        assert_eq!(
            transcribe_language(Some("zh")).unwrap().as_deref(),
            Some("zh-CN")
        );
        assert_eq!(
            transcribe_language(Some("zh-tw")).unwrap().as_deref(),
            Some("zh-TW")
        );
        assert!(transcribe_language(Some("zh-SG")).is_err());
        assert!(transcribe_language(Some("nl")).is_err());
        assert!(transcribe_language(Some("en-1")).is_err());
    }

    #[test]
    fn transcribe_refuses_prompts_languages_and_lengths_it_cannot_take() {
        let clip = |ms: u32| {
            AudioInput::new(wav(1, 16, 1, 16_000, &[vec![0; (32 * ms) as usize]]), None).unwrap()
        };
        let request = TranscriptionRequest {
            audio: clip(1000),
            language: Some("en".into()),
            prompt: None,
            temperature: None,
        };
        assert_eq!(transcribe_refusal(&request), None);
        for refused in [
            TranscriptionRequest {
                prompt: Some("names".into()),
                ..request.clone()
            },
            TranscriptionRequest {
                temperature: Some(0.2),
                ..request.clone()
            },
            TranscriptionRequest {
                language: Some("klingon".into()),
                ..request.clone()
            },
            TranscriptionRequest {
                audio: clip(400),
                ..request.clone()
            },
        ] {
            assert!(transcribe_refusal(&refused).is_some());
        }
        assert_eq!(
            transcribe_refusal(&TranscriptionRequest {
                language: None,
                ..request.clone()
            }),
            None
        );
        assert_eq!(gemini_transcription_refusal(&request), None);
    }
}
