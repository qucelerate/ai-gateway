//! Image generation wire formats (D-037), shared by the adapters that call
//! them: OpenAI's `images/generations` (OpenAI and Azure OpenAI), Google's
//! Imagen `:predict` and Gemini image models' `generateContent` (the Gemini
//! API and Agent Platform), and Bedrock's Nova Canvas and Titan Image
//! Generator `InvokeModel` bodies.
//!
//! A request's size and quality are the catalog option's, in the provider's
//! own terms: `1024x1024` and `high` for `gpt-image-1`, an aspect ratio
//! (`16:9`) or `WxH` and `1K`/`2K` for Google, `WxH` and `standard`/`premium`
//! for Bedrock. A request the model cannot honour (more images than it makes
//! in one call, a format it cannot write) is refused before any network
//! request, so nothing is billed.
//!
//! Every response carries the images as base64 only: no adapter asks for or
//! follows URLs.

use serde_json::{Value, json};

use crate::domain::inference::{
    GeneratedImage, ImageFormat, ImageGenerationRequest, ImageGenerationResponse, ProviderError,
    ProviderErrorCategory, TokenCounter, Usage, UsageSnapshot,
};

/// The most an image response may be. Up to four images of a few megabytes
/// each, base64-encoded, exceed the adapters' usual bound for JSON, so image
/// calls read up to this much whatever that bound is.
pub(crate) const MAX_IMAGE_RESPONSE_BYTES: usize = 64 * 1024 * 1024;

/// The bound an image response is read to: the adapter's, raised to
/// [`MAX_IMAGE_RESPONSE_BYTES`].
pub(crate) fn response_limit(configured: usize) -> usize {
    configured.max(MAX_IMAGE_RESPONSE_BYTES)
}

/// A request the model cannot honour, refused before anything is sent. The
/// adapters' `validate_image_request` runs these checks before anything is
/// reserved; a fallback that refuses is skipped.
fn unsupported() -> ProviderError {
    ProviderError::not_sent(ProviderErrorCategory::UnsupportedFeature)
}

fn protocol_error() -> ProviderError {
    ProviderError::new(ProviderErrorCategory::Protocol)
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

/// `WIDTHxHEIGHT` as numbers.
pub(crate) fn dimensions(size: &str) -> Option<(u32, u32)> {
    let (width, height) = size.split_once(['x', 'X'])?;
    let width: u32 = width.trim().parse().ok()?;
    let height: u32 = height.trim().parse().ok()?;
    (width > 0 && height > 0).then_some((width, height))
}

/// A size as Google's aspect ratio: `16:9` as given, `1024x576` reduced.
pub(crate) fn aspect_ratio(size: &str) -> Option<String> {
    if let Some((width, height)) = size.split_once(':') {
        let valid = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
        return (valid(width) && valid(height)).then(|| size.to_owned());
    }
    let (width, height) = dimensions(size)?;
    fn gcd(a: u32, b: u32) -> u32 {
        if b == 0 { a } else { gcd(b, a % b) }
    }
    let divisor = gcd(width, height);
    Some(format!("{}:{}", width / divisor, height / divisor))
}

/// Which of OpenAI's image models a deployment is: on OpenAI by its model
/// name, on Azure (where a deployment's name is the tenant's own) by the
/// quality the request takes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum OpenAiImageModel {
    /// `gpt-image-1` and its kin: base64 always, any format, token usage.
    GptImage,
    /// DALL·E 3: one image per call, PNG, `response_format` required.
    DallE3,
    /// DALL·E 2: PNG, one quality, `response_format` required.
    DallE2,
}

impl OpenAiImageModel {
    /// On Azure, which offers DALL·E 3 but not DALL·E 2: DALL·E 3 where the
    /// quality is one of its own, `standard` or `hd`, which the GPT image
    /// models do not take (they take `low`, `medium`, `high` and `auto`).
    /// So a deployment's catalog options say what it is, whatever it is
    /// called.
    pub(crate) fn on_azure(quality: &str) -> Self {
        if matches!(quality.to_ascii_lowercase().as_str(), "standard" | "hd") {
            Self::DallE3
        } else {
            Self::GptImage
        }
    }

    pub(crate) fn of(model: &str) -> Self {
        let model = model.to_ascii_lowercase();
        if model.contains("dall-e-3") {
            Self::DallE3
        } else if model.contains("dall-e") {
            Self::DallE2
        } else {
            Self::GptImage
        }
    }
}

/// The `images/generations` body. `model` is sent on OpenAI and Azure alike
/// (Azure ignores it in favour of the deployment in the path).
///
/// DALL·E 3 makes one image per call: a request for more is refused here
/// rather than split into several billable calls, so a request is one
/// provider call wherever it goes. DALL·E writes PNG only.
pub(crate) fn openai_body(
    model: &str,
    request: &ImageGenerationRequest,
) -> Result<Value, ProviderError> {
    openai_body_for(OpenAiImageModel::of(model), model, request)
}

/// [`openai_body`] for a model of a known kind (Azure's, by its quality).
pub(crate) fn openai_body_for(
    kind: OpenAiImageModel,
    model: &str,
    request: &ImageGenerationRequest,
) -> Result<Value, ProviderError> {
    let mut body = json!({
        "model": model,
        "prompt": request.prompt,
        "n": request.n,
        "size": request.size,
    });
    match kind {
        OpenAiImageModel::GptImage => {
            body["quality"] = json!(request.quality);
            body["output_format"] = json!(request.output_format.as_str());
        }
        OpenAiImageModel::DallE3 | OpenAiImageModel::DallE2 => {
            if request.output_format != ImageFormat::Png
                || (kind == OpenAiImageModel::DallE3 && request.n > 1)
            {
                return Err(unsupported());
            }
            if kind == OpenAiImageModel::DallE3 {
                body["quality"] = json!(request.quality);
            }
            body["response_format"] = json!("b64_json");
        }
    }
    Ok(body)
}

/// An `images/generations` response: `data[].b64_json` (a URL is refused),
/// `revised_prompt` where DALL·E 3 rewrote the prompt, and the token usage
/// the GPT image models report.
pub(crate) fn parse_openai(
    value: Value,
    request_id: Option<String>,
    model: &str,
    requested: u32,
) -> Result<ImageGenerationResponse, ProviderError> {
    let data = value
        .get("data")
        .and_then(Value::as_array)
        .ok_or_else(protocol_error)?;
    let images = data
        .iter()
        .map(|item| {
            let b64 = item
                .get("b64_json")
                .and_then(Value::as_str)
                .ok_or_else(protocol_error)?;
            let revised = item
                .get("revised_prompt")
                .and_then(Value::as_str)
                .map(str::to_owned);
            GeneratedImage::from_base64(b64.to_owned(), revised).map_err(|_| protocol_error())
        })
        .collect::<Result<Vec<_>, _>>()?;
    let usage = value.get("usage");
    let counter = |name: &str| {
        usage
            .and_then(|usage| usage.get(name))
            .and_then(Value::as_u64)
            .map(TokenCounter::exact)
    };
    let created = value
        .get("created")
        .and_then(Value::as_i64)
        .unwrap_or_else(now);
    response(
        request_id,
        model,
        created,
        images,
        requested,
        counter("input_tokens"),
        counter("output_tokens"),
    )
}

/// Imagen's `:predict` body: `sampleCount` images at the option's aspect
/// ratio and, where its quality names one (`1K`, `2K`), image size. Imagen
/// writes PNG and JPEG.
pub(crate) fn imagen_body(request: &ImageGenerationRequest) -> Result<Value, ProviderError> {
    let mime = match request.output_format {
        ImageFormat::Png | ImageFormat::Jpeg => request.output_format.media_type(),
        ImageFormat::Webp => return Err(unsupported()),
    };
    let mut parameters = json!({
        "sampleCount": request.n,
        "aspectRatio": aspect_ratio(&request.size).ok_or_else(unsupported)?,
        "outputOptions": {"mimeType": mime},
    });
    if let Some(size) = google_image_size(&request.quality) {
        parameters["sampleImageSize"] = json!(size);
    }
    Ok(json!({
        "instances": [{"prompt": request.prompt}],
        "parameters": parameters,
    }))
}

/// A quality that names Google's image size (`1K`, `2K`, `4K`); any other
/// (`standard`) leaves the model's default.
fn google_image_size(quality: &str) -> Option<&str> {
    matches!(quality, "1K" | "2K" | "4K").then_some(quality)
}

/// Imagen's `:predict` response: `predictions[].bytesBase64Encoded`, with
/// the prompt Imagen rewrote where it did. A prediction filtered for safety
/// carries no image and is skipped; Imagen reports no tokens.
pub(crate) fn parse_imagen(
    value: Value,
    model: &str,
    requested: u32,
) -> Result<ImageGenerationResponse, ProviderError> {
    let predictions = value
        .get("predictions")
        .and_then(Value::as_array)
        .ok_or_else(protocol_error)?;
    let images = predictions
        .iter()
        .filter_map(|prediction| {
            let b64 = prediction.get("bytesBase64Encoded")?.as_str()?;
            let revised = prediction
                .get("prompt")
                .and_then(Value::as_str)
                .map(str::to_owned);
            Some(GeneratedImage::from_base64(b64.to_owned(), revised).map_err(|_| protocol_error()))
        })
        .collect::<Result<Vec<_>, _>>()?;
    response(None, model, now(), images, requested, None, None)
}

/// A Gemini image model's `generateContent` body: the prompt, image output
/// only, at the option's aspect ratio and, where named, image size. One
/// image per call, written as PNG.
pub(crate) fn gemini_image_body(request: &ImageGenerationRequest) -> Result<Value, ProviderError> {
    if request.n != 1 || request.output_format != ImageFormat::Png {
        return Err(unsupported());
    }
    let mut image_config = json!({
        "aspectRatio": aspect_ratio(&request.size).ok_or_else(unsupported)?,
    });
    if let Some(size) = google_image_size(&request.quality) {
        image_config["imageSize"] = json!(size);
    }
    Ok(json!({
        "contents": [{"role": "user", "parts": [{"text": request.prompt}]}],
        "generationConfig": {
            "responseModalities": ["IMAGE"],
            "imageConfig": image_config,
        },
    }))
}

/// A Gemini image model's `generateContent` response: the images are the
/// candidates' `inlineData` parts (`inline_data` on some versions), and
/// `usageMetadata` reports prompt and output tokens, which price them.
pub(crate) fn parse_gemini_image(
    value: Value,
    model: &str,
    requested: u32,
) -> Result<ImageGenerationResponse, ProviderError> {
    let candidates = value
        .get("candidates")
        .and_then(Value::as_array)
        .ok_or_else(protocol_error)?;
    let images = candidates
        .iter()
        .filter_map(|candidate| candidate.pointer("/content/parts")?.as_array())
        .flatten()
        .filter_map(|part| part.get("inlineData").or_else(|| part.get("inline_data")))
        .filter(|data| {
            data.get("mimeType")
                .or_else(|| data.get("mime_type"))
                .and_then(Value::as_str)
                .is_none_or(|mime| mime.starts_with("image/"))
        })
        .map(|data| {
            let b64 = data
                .get("data")
                .and_then(Value::as_str)
                .ok_or_else(protocol_error)?;
            GeneratedImage::from_base64(b64.to_owned(), None).map_err(|_| protocol_error())
        })
        .collect::<Result<Vec<_>, _>>()?;
    let usage = value.get("usageMetadata");
    let count = |name: &str| {
        usage
            .and_then(|usage| usage.get(name))
            .and_then(Value::as_u64)
    };
    let counter = |name: &str| count(name).map(TokenCounter::exact);
    // Thinking image models bill thoughts as output.
    let output = count("candidatesTokenCount").map(|output| {
        TokenCounter::exact(output.saturating_add(count("thoughtsTokenCount").unwrap_or(0)))
    });
    response(
        None,
        model,
        now(),
        images,
        requested,
        counter("promptTokenCount"),
        output,
    )
}

/// Whether a Google model is Imagen (`:predict`) rather than a Gemini image
/// model (`generateContent`).
pub(crate) fn is_imagen(model: &str) -> bool {
    model.to_ascii_lowercase().starts_with("imagen-")
}

/// Which of Bedrock's image models a deployment is.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum BedrockImageModel {
    NovaCanvas,
    TitanImage,
}

impl BedrockImageModel {
    /// A model ID, or an inference profile naming one (`us.amazon.…`).
    pub(crate) fn of(model: &str) -> Option<Self> {
        let model = model.to_ascii_lowercase();
        if model.contains("amazon.nova-canvas") {
            Some(Self::NovaCanvas)
        } else if model.contains("amazon.titan-image-generator") {
            Some(Self::TitanImage)
        } else {
            None
        }
    }
}

/// The `TEXT_IMAGE` body Nova Canvas and Titan Image Generator v2 share:
/// `n` images at the option's `WxH`, its quality `standard` or `premium`.
/// Both write PNG.
pub(crate) fn bedrock_body(
    model: &str,
    request: &ImageGenerationRequest,
) -> Result<Value, ProviderError> {
    BedrockImageModel::of(model).ok_or_else(unsupported)?;
    if request.output_format != ImageFormat::Png {
        return Err(unsupported());
    }
    let (width, height) = dimensions(&request.size).ok_or_else(unsupported)?;
    Ok(json!({
        "taskType": "TEXT_IMAGE",
        "textToImageParams": {"text": request.prompt},
        "imageGenerationConfig": {
            "numberOfImages": request.n,
            "width": width,
            "height": height,
            "quality": request.quality,
        },
    }))
}

/// A Nova Canvas or Titan response: `images[]` of base64, or an `error`.
/// Neither reports tokens.
pub(crate) fn parse_bedrock(
    value: Value,
    request_id: Option<String>,
    model: &str,
    requested: u32,
) -> Result<ImageGenerationResponse, ProviderError> {
    if value
        .get("error")
        .is_some_and(|error| !error.is_null() && error.as_str() != Some(""))
    {
        return Err(protocol_error());
    }
    let images = value
        .get("images")
        .and_then(Value::as_array)
        .ok_or_else(protocol_error)?
        .iter()
        .map(|image| {
            let b64 = image.as_str().ok_or_else(protocol_error)?;
            GeneratedImage::from_base64(b64.to_owned(), None).map_err(|_| protocol_error())
        })
        .collect::<Result<Vec<_>, _>>()?;
    response(request_id, model, now(), images, requested, None, None)
}

/// The response, its usage the images returned and the tokens reported.
/// No images, or more than were asked for, is a protocol error: a request
/// is charged at most what it reserved.
fn response(
    request_id: Option<String>,
    model: &str,
    created: i64,
    images: Vec<GeneratedImage>,
    requested: u32,
    input: Option<TokenCounter>,
    output: Option<TokenCounter>,
) -> Result<ImageGenerationResponse, ProviderError> {
    if images.is_empty() || images.len() > requested as usize {
        return Err(protocol_error());
    }
    let usage = Usage::images(images.len() as u64, input, output);
    ImageGenerationResponse::new(
        request_id,
        model.to_owned(),
        created,
        images,
        Some(UsageSnapshot::final_(usage).map_err(|_| protocol_error())?),
    )
    .map_err(|_| protocol_error())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use base64::Engine as _;

    /// A whole 1x1 PNG, base64: what `media::sniff` reads.
    pub(crate) fn png_b64() -> String {
        fn chunk(png: &mut Vec<u8>, kind: &[u8], data: &[u8]) {
            png.extend_from_slice(&(data.len() as u32).to_be_bytes());
            png.extend_from_slice(kind);
            png.extend_from_slice(data);
            png.extend_from_slice(&[0; 4]);
        }
        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
        let mut header = Vec::new();
        header.extend_from_slice(&1u32.to_be_bytes());
        header.extend_from_slice(&1u32.to_be_bytes());
        header.extend_from_slice(&[8, 6, 0, 0, 0]);
        chunk(&mut png, b"IHDR", &header);
        chunk(&mut png, b"IDAT", &[0; 4]);
        chunk(&mut png, b"IEND", &[]);
        base64::engine::general_purpose::STANDARD.encode(png)
    }

    fn request(n: u32, format: ImageFormat) -> ImageGenerationRequest {
        ImageGenerationRequest {
            prompt: "a lighthouse".into(),
            n,
            size: "1024x1024".into(),
            quality: "high".into(),
            output_format: format,
        }
    }

    #[test]
    fn azure_deployments_are_called_as_their_quality_says_whatever_their_name() {
        let with_quality = |quality: &str, n, format| ImageGenerationRequest {
            quality: quality.into(),
            ..request(n, format)
        };
        // A DALL·E 3 deployment named for its use, not its model.
        let dalle = openai_body_for(
            OpenAiImageModel::on_azure("hd"),
            "illustrations-prod",
            &with_quality("hd", 1, ImageFormat::Png),
        )
        .unwrap();
        assert_eq!(dalle["response_format"], "b64_json");
        assert!(dalle.get("output_format").is_none());
        assert_eq!(
            OpenAiImageModel::on_azure("Standard"),
            OpenAiImageModel::DallE3
        );
        assert!(
            openai_body_for(
                OpenAiImageModel::on_azure("standard"),
                "illustrations-prod",
                &with_quality("standard", 2, ImageFormat::Png),
            )
            .is_err()
        );
        // A GPT image deployment called `dall-e-replacement`.
        let gpt = openai_body_for(
            OpenAiImageModel::on_azure("medium"),
            "dall-e-replacement",
            &with_quality("medium", 2, ImageFormat::Jpeg),
        )
        .unwrap();
        assert_eq!(gpt["output_format"], "jpeg");
        assert!(gpt.get("response_format").is_none());
    }

    #[test]
    fn openai_bodies_follow_the_model() {
        let gpt = openai_body("gpt-image-1", &request(2, ImageFormat::Webp)).unwrap();
        assert_eq!(gpt["quality"], "high");
        assert_eq!(gpt["output_format"], "webp");
        assert!(gpt.get("response_format").is_none());
        let dalle = openai_body("dall-e-3", &request(1, ImageFormat::Png)).unwrap();
        assert_eq!(dalle["response_format"], "b64_json");
        assert_eq!(dalle["quality"], "high");
        assert!(dalle.get("output_format").is_none());
        let two = openai_body("dall-e-2", &request(3, ImageFormat::Png)).unwrap();
        assert!(two.get("quality").is_none());
        assert_eq!(two["n"], 3);
        for refused in [
            openai_body("dall-e-3", &request(2, ImageFormat::Png)),
            openai_body("dall-e-2", &request(1, ImageFormat::Jpeg)),
        ] {
            assert_eq!(
                refused.unwrap_err().category(),
                ProviderErrorCategory::UnsupportedFeature
            );
        }
    }

    #[test]
    fn openai_responses_carry_base64_revised_prompts_and_usage() {
        let value = json!({
            "created": 1_700_000_000,
            "data": [{"b64_json": png_b64(), "revised_prompt": "a tall lighthouse"}],
            "usage": {"input_tokens": 12, "output_tokens": 4160, "total_tokens": 4172},
        });
        let parsed = parse_openai(value, Some("req".into()), "gpt-image-1", 1).unwrap();
        assert_eq!(parsed.created(), 1_700_000_000);
        assert_eq!(
            parsed.images()[0].revised_prompt(),
            Some("a tall lighthouse")
        );
        assert_eq!(parsed.images()[0].width(), 1);
        let usage = parsed.usage().unwrap().usage();
        assert_eq!(usage.image_count(), Some(TokenCounter::exact(1)));
        assert_eq!(usage.output_tokens(), Some(TokenCounter::exact(4160)));
        // A URL instead of data, too many images, or none, is refused.
        for value in [
            json!({"data": [{"url": "https://example.com/a.png"}]}),
            json!({"data": [{"b64_json": png_b64()}, {"b64_json": png_b64()}]}),
            json!({"data": []}),
            json!({"data": [{"b64_json": "not base64!"}]}),
        ] {
            assert!(parse_openai(value, None, "gpt-image-1", 1).is_err());
        }
    }

    #[test]
    fn google_bodies_and_responses() {
        let mut wide = request(2, ImageFormat::Jpeg);
        wide.size = "16:9".into();
        wide.quality = "2K".into();
        let body = imagen_body(&wide).unwrap();
        assert_eq!(body["parameters"]["sampleCount"], 2);
        assert_eq!(body["parameters"]["aspectRatio"], "16:9");
        assert_eq!(body["parameters"]["sampleImageSize"], "2K");
        assert_eq!(
            body["parameters"]["outputOptions"]["mimeType"],
            "image/jpeg"
        );
        assert!(imagen_body(&request(1, ImageFormat::Webp)).is_err());
        assert_eq!(
            imagen_body(&request(1, ImageFormat::Png)).unwrap()["parameters"]["aspectRatio"],
            "1:1"
        );
        let parsed = parse_imagen(
            json!({"predictions": [
                {"bytesBase64Encoded": png_b64(), "mimeType": "image/png"},
                {"raiFilteredReason": "filtered"},
            ]}),
            "imagen-4.0-generate-001",
            2,
        )
        .unwrap();
        assert_eq!(parsed.images().len(), 1);
        assert_eq!(parsed.usage().unwrap().usage().input_tokens(), None);

        let body = gemini_image_body(&request(1, ImageFormat::Png)).unwrap();
        assert_eq!(body["generationConfig"]["responseModalities"][0], "IMAGE");
        assert!(gemini_image_body(&request(2, ImageFormat::Png)).is_err());
        let parsed = parse_gemini_image(
            json!({
                "candidates": [{"content": {"parts": [
                    {"text": "Here it is"},
                    {"inlineData": {"mimeType": "image/png", "data": png_b64()}},
                ]}}],
                "usageMetadata": {"promptTokenCount": 7, "candidatesTokenCount": 1290},
            }),
            "gemini-2.5-flash-image",
            1,
        )
        .unwrap();
        let usage = parsed.usage().unwrap().usage();
        assert_eq!(usage.input_tokens(), Some(TokenCounter::exact(7)));
        assert_eq!(usage.output_tokens(), Some(TokenCounter::exact(1290)));
        assert!(is_imagen("imagen-3.0-generate-002"));
        assert!(!is_imagen("gemini-2.5-flash-image"));
    }

    #[test]
    fn bedrock_bodies_and_responses() {
        let mut premium = request(2, ImageFormat::Png);
        premium.size = "1280x720".into();
        premium.quality = "premium".into();
        let body = bedrock_body("amazon.nova-canvas-v1:0", &premium).unwrap();
        assert_eq!(body["taskType"], "TEXT_IMAGE");
        assert_eq!(body["imageGenerationConfig"]["width"], 1280);
        assert_eq!(body["imageGenerationConfig"]["height"], 720);
        assert_eq!(body["imageGenerationConfig"]["numberOfImages"], 2);
        assert_eq!(body["imageGenerationConfig"]["quality"], "premium");
        assert!(bedrock_body("amazon.titan-image-generator-v2:0", &premium).is_ok());
        assert!(bedrock_body("amazon.nova-pro-v1:0", &premium).is_err());
        assert!(bedrock_body("amazon.nova-canvas-v1:0", &request(1, ImageFormat::Jpeg)).is_err());
        let parsed = parse_bedrock(
            json!({"images": [png_b64(), png_b64()]}),
            None,
            "amazon.nova-canvas-v1:0",
            2,
        )
        .unwrap();
        assert_eq!(parsed.images().len(), 2);
        assert!(
            parse_bedrock(
                json!({"images": [], "error": "blocked"}),
                None,
                "amazon.nova-canvas-v1:0",
                1
            )
            .is_err()
        );
        assert_eq!(aspect_ratio("1024x576").as_deref(), Some("16:9"));
        assert_eq!(dimensions("auto"), None);
    }
}
