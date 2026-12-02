//! Images and audio a request carries (Phase 14). The gateway takes media
//! only as bytes in the request, never by URL (D-036): it decodes each one,
//! checks its type from its own bytes, and reads its size (an image's
//! dimensions) before anything is reserved, so the reservation bound comes
//! from what the provider will actually be sent.

use std::{fmt, sync::Arc};

use base64::Engine as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use sha2::{Digest, Sha256};

/// An image's decoded bytes: what every provider accepts (Bedrock's limit,
/// the smallest).
pub const MAX_IMAGE_BYTES: usize = 3_750_000;
/// An image's longest side, in pixels: what every provider accepts.
pub const MAX_IMAGE_SIDE: u32 = 8_000;
/// Images one chat request may carry.
pub const MAX_IMAGES: usize = 20;
/// An image's token bound is the larger of two (D-036). The first is by its
/// pixels: one token per this many, plus [`IMAGE_TOKEN_BASE`], at most
/// [`MAX_PIXEL_TOKENS`]. That is above Anthropic's count (about one token
/// per 750 pixels), OpenAI's patch models' (one per 595 at most, after
/// their multipliers) and Gemini 2's, each after scaling a large image
/// down; Gemini 3 counts a fixed number per image whatever its size (1,120
/// at its default resolution), which the base covers twice over.
pub const IMAGE_PIXELS_PER_TOKEN: u64 = 512;
pub const IMAGE_TOKEN_BASE: u64 = 2_560;
pub const MAX_PIXEL_TOKENS: u64 = 32_768;
/// The second is OpenAI's tile count at `gpt-4o-mini`'s rates, the highest
/// of its tile models: this many tokens for an image, or alone at `low`
/// detail, ...
pub const TILE_TOKEN_BASE: u64 = 2_833;
/// ... plus this many per 512-pixel tile, after OpenAI scales the image to
/// fit 2048 by 2048 and then its shorter side to 768 (taken here even for a
/// smaller image, which OpenAI does not scale up). At most 8 tiles.
pub const TOKENS_PER_TILE: u64 = 5_667;
/// The most an image's bound can be: 8 tiles.
pub const MAX_IMAGE_TOKENS: u64 = TILE_TOKEN_BASE + 8 * TOKENS_PER_TILE;

/// The image types every provider takes.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum ImageMediaType {
    Png,
    Jpeg,
    Gif,
    Webp,
}

impl ImageMediaType {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
            Self::Gif => "image/gif",
            Self::Webp => "image/webp",
        }
    }

    /// The short name Bedrock's Converse API takes (`png`, `jpeg`, ...).
    pub const fn format(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpeg",
            Self::Gif => "gif",
            Self::Webp => "webp",
        }
    }

    /// A declared media type, ignoring case; `image/jpg` is taken as JPEG.
    pub fn parse(value: &str) -> Option<Self> {
        match value.to_ascii_lowercase().as_str() {
            "image/png" => Some(Self::Png),
            "image/jpeg" | "image/jpg" => Some(Self::Jpeg),
            "image/gif" => Some(Self::Gif),
            "image/webp" => Some(Self::Webp),
            _ => None,
        }
    }
}

/// How closely the model should look, where the provider takes it
/// (OpenAI's `detail`).
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ImageDetail {
    Auto,
    Low,
    High,
}

impl ImageDetail {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Low => "low",
            Self::High => "high",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "auto" => Some(Self::Auto),
            "low" => Some(Self::Low),
            "high" => Some(Self::High),
            _ => None,
        }
    }
}

/// Why an image is refused (`chat_content_invalid`); each is the detail.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ImageError {
    NotDataUrl,
    UnsupportedType,
    NotBase64,
    TooLarge,
    Unreadable,
    TypeMismatch,
    TooManyPixels,
}

impl ImageError {
    pub const fn detail(self) -> &'static str {
        match self {
            Self::NotDataUrl => {
                "an image must be a base64 data: URL (data:image/png;base64,...); the gateway does not fetch URLs"
            }
            Self::UnsupportedType => "an image must be PNG, JPEG, GIF or WebP",
            Self::NotBase64 => "an image's data is not valid base64",
            Self::TooLarge => "an image is at most 3.75 MB decoded",
            Self::Unreadable => "an image's bytes are not a readable PNG, JPEG, GIF or WebP image",
            Self::TypeMismatch => "an image's declared type does not match its bytes",
            Self::TooManyPixels => "an image is at most 8,000 pixels on a side",
        }
    }
}

/// A checked image: its bytes, type (confirmed from the bytes) and size.
#[derive(Clone, Eq, PartialEq)]
pub struct ImageInput {
    media_type: ImageMediaType,
    data: Arc<[u8]>,
    width: u32,
    height: u32,
    detail: Option<ImageDetail>,
    sha256: [u8; 32],
}

impl ImageInput {
    /// An image from its bytes and declared type: the bytes must be an
    /// image of that type, within the bounds.
    pub fn new(
        data: Vec<u8>,
        declared: ImageMediaType,
        detail: Option<ImageDetail>,
    ) -> Result<Self, ImageError> {
        if data.len() > MAX_IMAGE_BYTES {
            return Err(ImageError::TooLarge);
        }
        let (media_type, width, height) = sniff(&data).ok_or(ImageError::Unreadable)?;
        if media_type != declared {
            return Err(ImageError::TypeMismatch);
        }
        if width == 0 || height == 0 {
            return Err(ImageError::Unreadable);
        }
        if width > MAX_IMAGE_SIDE || height > MAX_IMAGE_SIDE {
            return Err(ImageError::TooManyPixels);
        }
        let sha256 = Sha256::digest(&data).into();
        Ok(Self {
            media_type,
            data: data.into(),
            width,
            height,
            detail,
            sha256,
        })
    }

    /// An image from a `data:<type>;base64,<data>` URL.
    pub fn from_data_url(url: &str, detail: Option<ImageDetail>) -> Result<Self, ImageError> {
        let rest = url
            .get(..5)
            .filter(|scheme| scheme.eq_ignore_ascii_case("data:"))
            .map(|_| &url[5..])
            .ok_or(ImageError::NotDataUrl)?;
        let (header, encoded) = rest.split_once(',').ok_or(ImageError::NotDataUrl)?;
        let (media_type, encoding) = header.split_once(';').ok_or(ImageError::NotDataUrl)?;
        if !encoding.eq_ignore_ascii_case("base64") {
            return Err(ImageError::NotDataUrl);
        }
        let declared = ImageMediaType::parse(media_type).ok_or(ImageError::UnsupportedType)?;
        // Refuse before decoding what could not fit.
        if encoded.len() > MAX_IMAGE_BYTES.div_ceil(3) * 4 + 4 {
            return Err(ImageError::TooLarge);
        }
        let data = base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .map_err(|_| ImageError::NotBase64)?;
        Self::new(data, declared, detail)
    }

    pub fn media_type(&self) -> ImageMediaType {
        self.media_type
    }

    pub fn data(&self) -> &[u8] {
        &self.data
    }

    /// The bytes as standard base64, as every provider takes them.
    pub fn base64(&self) -> String {
        base64::engine::general_purpose::STANDARD.encode(&self.data)
    }

    /// The image as a `data:` URL, as OpenAI-shaped APIs take it.
    pub fn data_url(&self) -> String {
        format!("data:{};base64,{}", self.media_type.as_str(), self.base64())
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    pub fn detail(&self) -> Option<ImageDetail> {
        self.detail
    }

    pub fn sha256(&self) -> &[u8; 32] {
        &self.sha256
    }

    pub fn sha256_hex(&self) -> String {
        self.sha256
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }

    /// The most input tokens any provider counts for this image (D-036).
    pub fn token_bound(&self) -> u64 {
        let pixels = u64::from(self.width) * u64::from(self.height);
        let by_pixels =
            (pixels.div_ceil(IMAGE_PIXELS_PER_TOKEN) + IMAGE_TOKEN_BASE).min(MAX_PIXEL_TOKENS);
        let by_tiles = if self.detail == Some(ImageDetail::Low) {
            TILE_TOKEN_BASE
        } else {
            TILE_TOKEN_BASE + TOKENS_PER_TILE * tiles(self.width, self.height)
        };
        by_pixels.max(by_tiles)
    }
}

impl fmt::Debug for ImageInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ImageInput")
            .field("media_type", &self.media_type)
            .field("bytes", &self.data.len())
            .field("width", &self.width)
            .field("height", &self.height)
            .field("detail", &self.detail)
            .finish()
    }
}

/// Stored (in batch staging) as its type, detail and base64 bytes; read
/// back through the same checks.
#[derive(Deserialize, Serialize)]
struct StoredImage {
    media_type: String,
    data: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    detail: Option<ImageDetail>,
}

impl Serialize for ImageInput {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        StoredImage {
            media_type: self.media_type.as_str().to_owned(),
            data: self.base64(),
            detail: self.detail,
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for ImageInput {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let stored = StoredImage::deserialize(deserializer)?;
        let declared = ImageMediaType::parse(&stored.media_type)
            .ok_or_else(|| serde::de::Error::custom(ImageError::UnsupportedType.detail()))?;
        let data = base64::engine::general_purpose::STANDARD
            .decode(stored.data)
            .map_err(|_| serde::de::Error::custom(ImageError::NotBase64.detail()))?;
        Self::new(data, declared, stored.detail)
            .map_err(|error| serde::de::Error::custom(error.detail()))
    }
}

/// The 512-pixel tiles OpenAI cuts an image into, after scaling it to fit
/// 2048 by 2048 and its shorter side to 768 (up as well as down, so this is
/// never fewer than OpenAI's count).
fn tiles(width: u32, height: u32) -> u64 {
    let (width, height) = (f64::from(width.max(1)), f64::from(height.max(1)));
    let fit = (2048.0 / width.max(height)).min(1.0);
    let scale = fit * 768.0 / (width.min(height) * fit);
    let side = |pixels: f64| ((pixels * scale).ceil() / 512.0).ceil() as u64;
    (side(width) * side(height)).min(8)
}

/// The image's type and dimensions, read from its header, if the file is
/// whole: its structure is walked to its end, so a truncated or padded file
/// is refused here rather than by the provider after budget is held. Pixel
/// data is not decoded.
pub fn sniff(data: &[u8]) -> Option<(ImageMediaType, u32, u32)> {
    if data.starts_with(b"\x89PNG\r\n\x1a\n") {
        let (width, height) = png_size(data)?;
        return Some((ImageMediaType::Png, width, height));
    }
    if data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a") {
        let (width, height) = gif_size(data)?;
        return Some((ImageMediaType::Gif, width, height));
    }
    if data.starts_with(b"RIFF") && data.get(8..12)? == b"WEBP" {
        let (width, height) = webp_size(data)?;
        return Some((ImageMediaType::Webp, width, height));
    }
    if data.starts_with(&[0xFF, 0xD8]) {
        let (width, height) = jpeg_size(data)?;
        return Some((ImageMediaType::Jpeg, width, height));
    }
    None
}

/// A PNG's chunks: IHDR first, at least one IDAT, and IEND last, ending the
/// file.
fn png_size(data: &[u8]) -> Option<(u32, u32)> {
    if data.get(12..16)? != b"IHDR" || be32(data, 8)? != 13 {
        return None;
    }
    let size = (be32(data, 16)?, be32(data, 20)?);
    let mut at = 8;
    let mut idat = false;
    loop {
        let length = usize::try_from(be32(data, at)?).ok()?;
        let kind = data.get(at + 4..at + 8)?;
        let end = at.checked_add(12)?.checked_add(length)?;
        if end > data.len() {
            return None;
        }
        match kind {
            b"IDAT" => idat = true,
            b"IEND" => return (idat && end == data.len()).then_some(size),
            _ => {}
        }
        at = end;
    }
}

/// A GIF's blocks: the screen descriptor and its color table, then
/// extensions and images (each with its data sub-blocks) up to the trailer,
/// which ends the file. At least one image.
fn gif_size(data: &[u8]) -> Option<(u32, u32)> {
    let size = (u32::from(le16(data, 6)?), u32::from(le16(data, 8)?));
    let color_table = |flags: u8| {
        if flags & 0x80 == 0 {
            0
        } else {
            3 << ((flags & 0x07) + 1)
        }
    };
    let sub_blocks = |mut at: usize| -> Option<usize> {
        loop {
            let length = usize::from(*data.get(at)?);
            at += 1 + length;
            if length == 0 {
                return Some(at);
            }
        }
    };
    let mut at = 13 + color_table(*data.get(10)?);
    let mut images = 0;
    loop {
        match *data.get(at)? {
            // An extension: its label, then sub-blocks.
            0x21 => at = sub_blocks(at + 2)?,
            // An image: its descriptor, color table, LZW code size, data.
            0x2C => {
                let flags = *data.get(at + 9)?;
                at += 10 + color_table(flags);
                data.get(at)?;
                at = sub_blocks(at + 1)?;
                images += 1;
            }
            0x3B => return (images > 0 && at + 1 == data.len()).then_some(size),
            _ => return None,
        }
    }
}

fn be16(data: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes(data.get(at..at + 2)?.try_into().ok()?))
}

fn be32(data: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(data.get(at..at + 4)?.try_into().ok()?))
}

fn le16(data: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(data.get(at..at + 2)?.try_into().ok()?))
}

fn le24(data: &[u8], at: usize) -> Option<u32> {
    let bytes = data.get(at..at + 3)?;
    Some(u32::from(bytes[0]) | u32::from(bytes[1]) << 8 | u32::from(bytes[2]) << 16)
}

/// A WebP's RIFF container: its size is the file's, and its chunks fill
/// it, one of them image data (a frame, or animation frames).
fn webp_size(data: &[u8]) -> Option<(u32, u32)> {
    if usize::try_from(u32::from_le_bytes(data.get(4..8)?.try_into().ok()?)).ok()?
        != data.len().checked_sub(8)?
    {
        return None;
    }
    let mut at = 12;
    let mut frames = false;
    while at < data.len() {
        let kind = data.get(at..at + 4)?;
        let length = usize::try_from(u32::from_le_bytes(
            data.get(at + 4..at + 8)?.try_into().ok()?,
        ))
        .ok()?;
        frames |= matches!(kind, b"VP8 " | b"VP8L" | b"ANMF");
        at = at
            .checked_add(8)?
            .checked_add(length)?
            .checked_add(length % 2)?;
    }
    if at != data.len() || !frames {
        return None;
    }
    match data.get(12..16)? {
        // Lossy: the key frame's start code, then 14-bit sizes.
        b"VP8 " => {
            if data.get(23..26)? != [0x9D, 0x01, 0x2A] {
                return None;
            }
            Some((
                u32::from(le16(data, 26)? & 0x3FFF),
                u32::from(le16(data, 28)? & 0x3FFF),
            ))
        }
        // Lossless: a signature byte, then 14-bit sizes less one.
        b"VP8L" => {
            if *data.get(20)? != 0x2F {
                return None;
            }
            let bits = u32::from_le_bytes(data.get(21..25)?.try_into().ok()?);
            Some(((bits & 0x3FFF) + 1, ((bits >> 14) & 0x3FFF) + 1))
        }
        // Extended: the canvas, 24-bit sizes less one.
        b"VP8X" => Some((le24(data, 24)? + 1, le24(data, 27)? + 1)),
        _ => None,
    }
}

fn jpeg_size(data: &[u8]) -> Option<(u32, u32)> {
    let mut at = 2;
    loop {
        // Every segment starts with a marker, which fill bytes may pad.
        if *data.get(at)? != 0xFF {
            return None;
        }
        while *data.get(at)? == 0xFF {
            at += 1;
        }
        let marker = *data.get(at)?;
        at += 1;
        match marker {
            // Standalone markers carry no length.
            0x01 | 0xD0..=0xD7 => continue,
            // End of image, or the scan, before any frame header.
            0xD9 | 0xDA => return None,
            // Start of frame (not DHT, JPG or DAC): precision, height, width.
            // A whole file goes on to a scan, whose data ends at the end of
            // image marker (entropy-coded data stuffs every 0xFF, so the
            // first 0xFF 0xD9 is it). Data may follow it: some phones
            // append their own.
            0xC0..=0xCF if !matches!(marker, 0xC4 | 0xC8 | 0xCC) => {
                let height = be16(data, at + 3)?;
                let width = be16(data, at + 5)?;
                let scan = jpeg_scan_after(data, at)?;
                return data[scan..]
                    .windows(2)
                    .any(|pair| pair == [0xFF, 0xD9])
                    .then_some((u32::from(width), u32::from(height)));
            }
            _ => {
                let length = usize::from(be16(data, at)?);
                if length < 2 {
                    return None;
                }
                at += length;
            }
        }
    }
}

/// Where the first scan's header starts, walking the segments from the
/// frame header at `at`; `None` if they end first.
fn jpeg_scan_after(data: &[u8], mut at: usize) -> Option<usize> {
    loop {
        at = at.checked_add(usize::from(be16(data, at)?))?;
        if *data.get(at)? != 0xFF {
            return None;
        }
        while *data.get(at)? == 0xFF {
            at += 1;
        }
        match *data.get(at)? {
            0xDA => return Some(at + 1),
            0xD9 => return None,
            _ => at += 1,
        }
    }
}

/// Decoded bytes one clip may have: OpenAI's transcription limit.
pub const MAX_AUDIO_BYTES: usize = 25_000_000;
/// Clips one chat request may carry.
pub const MAX_AUDIO_CLIPS: usize = 4;
/// Size-bounded formats (MP4/M4A, WebM, and any codec whose duration the
/// gateway cannot read): the duration is taken as the clip's bytes played at
/// this bitrate, below what speech codecs are used at, so the bound is above
/// the clip's real length.
pub const AUDIO_BOUND_BITS_PER_SECOND: u64 = 16_000;
/// An upper bound on the input tokens one second of audio counts as, at any
/// provider. OpenAI's `gpt-4o` audio models count about 10 tokens per second
/// of input audio (one token per 100 ms, OpenAI's realtime and audio docs);
/// Gemini counts 32 ("Gemini represents each second of audio as 32 tokens",
/// the Gemini API's audio understanding docs). The bound is twice the
/// highest.
pub const AUDIO_TOKENS_PER_SECOND: u64 = 64;
/// The longest clip taken, in ms: a day.
const MAX_AUDIO_MS: u64 = 86_400_000;

/// The audio containers the gateway reads.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum AudioFormat {
    Wav,
    Mp3,
    Flac,
    Ogg,
    Mp4,
    Webm,
}

impl AudioFormat {
    /// The short name, as OpenAI's `input_audio.format` takes it.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Wav => "wav",
            Self::Mp3 => "mp3",
            Self::Flac => "flac",
            Self::Ogg => "ogg",
            Self::Mp4 => "mp4",
            Self::Webm => "webm",
        }
    }

    pub const fn media_type(self) -> &'static str {
        match self {
            Self::Wav => "audio/wav",
            Self::Mp3 => "audio/mpeg",
            Self::Flac => "audio/flac",
            Self::Ogg => "audio/ogg",
            Self::Mp4 => "audio/mp4",
            Self::Webm => "audio/webm",
        }
    }

    /// A short name, exactly as [`AudioFormat::as_str`] gives it.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "wav" => Some(Self::Wav),
            "mp3" => Some(Self::Mp3),
            "flac" => Some(Self::Flac),
            "ogg" => Some(Self::Ogg),
            "mp4" => Some(Self::Mp4),
            "webm" => Some(Self::Webm),
            _ => None,
        }
    }

    /// Whether a chat `input_audio` part may be this format: the two every
    /// chat provider takes.
    pub const fn chat(self) -> bool {
        matches!(self, Self::Wav | Self::Mp3)
    }
}

/// How a clip's duration was found.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DurationSource {
    /// Read from the container, or counted from its frames or packets.
    Container,
    /// Bounded by the clip's size at [`AUDIO_BOUND_BITS_PER_SECOND`].
    SizeBound,
}

/// Why a clip is refused; each is the detail.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AudioError {
    NotBase64,
    TooLarge,
    Empty,
    Unreadable,
    UnsupportedFormat,
    TypeMismatch,
    TooLong,
}

impl AudioError {
    pub const fn detail(self) -> &'static str {
        match self {
            Self::NotBase64 => "an audio clip's data is not valid base64",
            Self::TooLarge => "an audio clip is at most 25 MB decoded",
            Self::Empty => "an audio clip is empty",
            Self::Unreadable => {
                "an audio clip's bytes are not a whole WAV, MP3, FLAC, Ogg, MP4 or WebM file"
            }
            Self::UnsupportedFormat => "an input_audio part's format must be wav or mp3",
            Self::TypeMismatch => "an audio clip's declared format does not match its bytes",
            Self::TooLong => "an audio clip is at most 24 hours long",
        }
    }
}

/// A checked clip: its bytes, format (confirmed from the bytes) and
/// duration.
#[derive(Clone, Eq, PartialEq)]
pub struct AudioInput {
    format: AudioFormat,
    data: Arc<[u8]>,
    duration_ms: u64,
    source: DurationSource,
    sha256: [u8; 32],
}

impl AudioInput {
    /// A clip from its bytes. The format always comes from the bytes; a
    /// declared one must match it.
    pub fn new(data: Vec<u8>, declared: Option<AudioFormat>) -> Result<Self, AudioError> {
        if data.is_empty() {
            return Err(AudioError::Empty);
        }
        if data.len() > MAX_AUDIO_BYTES {
            return Err(AudioError::TooLarge);
        }
        let (format, duration_ms, source) = sniff_audio(&data).ok_or(AudioError::Unreadable)?;
        if declared.is_some_and(|declared| declared != format) {
            return Err(AudioError::TypeMismatch);
        }
        if duration_ms > MAX_AUDIO_MS {
            return Err(AudioError::TooLong);
        }
        let sha256 = Sha256::digest(&data).into();
        Ok(Self {
            format,
            data: data.into(),
            duration_ms,
            source,
            sha256,
        })
    }

    /// A chat `input_audio` part: standard base64 data, format `wav` or
    /// `mp3`.
    pub fn from_base64(data: &str, format: &str) -> Result<Self, AudioError> {
        let declared = AudioFormat::parse(format)
            .filter(|format| format.chat())
            .ok_or(AudioError::UnsupportedFormat)?;
        // Refuse before decoding what could not fit.
        if data.len() > MAX_AUDIO_BYTES.div_ceil(3) * 4 + 4 {
            return Err(AudioError::TooLarge);
        }
        let data = base64::engine::general_purpose::STANDARD
            .decode(data)
            .map_err(|_| AudioError::NotBase64)?;
        Self::new(data, Some(declared))
    }

    pub fn format(&self) -> AudioFormat {
        self.format
    }

    pub fn data(&self) -> &[u8] {
        &self.data
    }

    /// The bytes as standard base64, as every provider takes them.
    pub fn base64(&self) -> String {
        base64::engine::general_purpose::STANDARD.encode(&self.data)
    }

    pub fn bytes(&self) -> u64 {
        self.data.len() as u64
    }

    pub fn duration_ms(&self) -> u64 {
        self.duration_ms
    }

    /// Whole seconds, rounded up, at least one: what per-second prices bill.
    pub fn seconds(&self) -> u64 {
        self.duration_ms.div_ceil(1000).max(1)
    }

    pub fn duration_source(&self) -> DurationSource {
        self.source
    }

    pub fn sha256(&self) -> &[u8; 32] {
        &self.sha256
    }

    pub fn sha256_hex(&self) -> String {
        self.sha256
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }

    /// The most input tokens any provider counts for this clip in chat.
    pub fn token_bound(&self) -> u64 {
        self.seconds() * AUDIO_TOKENS_PER_SECOND
    }
}

impl fmt::Debug for AudioInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AudioInput")
            .field("format", &self.format)
            .field("bytes", &self.data.len())
            .field("duration_ms", &self.duration_ms)
            .field("source", &self.source)
            .field("sha256", &&self.sha256_hex()[..12])
            .finish()
    }
}

/// Stored (in batch staging) as its format and base64 bytes; read back
/// through the same checks.
#[derive(Deserialize, Serialize)]
struct StoredAudio {
    format: String,
    data: String,
}

impl Serialize for AudioInput {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        StoredAudio {
            format: self.format.as_str().to_owned(),
            data: self.base64(),
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for AudioInput {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let stored = StoredAudio::deserialize(deserializer)?;
        let declared = AudioFormat::parse(&stored.format)
            .ok_or_else(|| serde::de::Error::custom("an audio clip's stored format is unknown"))?;
        let data = base64::engine::general_purpose::STANDARD
            .decode(stored.data)
            .map_err(|_| serde::de::Error::custom(AudioError::NotBase64.detail()))?;
        Self::new(data, Some(declared)).map_err(|error| serde::de::Error::custom(error.detail()))
    }
}

/// The clip's format and duration in ms, if its structure is whole. The
/// reservation is bounded by this duration, so a file must not be able to
/// claim less audio than it carries: PCM is measured from its bytes, MP3
/// and Ogg are counted frame by frame or packet by packet, and where a
/// header could lie about compressed audio the bound is at least the size
/// bound. Audio is not decoded.
pub fn sniff_audio(data: &[u8]) -> Option<(AudioFormat, u64, DurationSource)> {
    let (format, (duration_ms, source)) =
        if data.starts_with(b"RIFF") && data.get(8..12) == Some(b"WAVE") {
            (AudioFormat::Wav, wav_duration(data)?)
        } else if data.starts_with(b"fLaC") {
            (AudioFormat::Flac, flac_duration(data)?)
        } else if data.starts_with(b"OggS") {
            (AudioFormat::Ogg, ogg_duration(data)?)
        } else if data.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]) {
            (AudioFormat::Webm, webm_duration(data)?)
        } else if data.get(4..8) == Some(b"ftyp") {
            (AudioFormat::Mp4, mp4_duration(data)?)
        } else if data.starts_with(b"ID3") || mpeg_frame(data, 0).is_some() {
            (AudioFormat::Mp3, mp3_duration(data)?)
        } else {
            return None;
        };
    Some((format, duration_ms, source))
}

/// The clip's bytes played at [`AUDIO_BOUND_BITS_PER_SECOND`], in ms.
fn size_bound_ms(bytes: usize) -> u64 {
    (bytes as u64 * 8 * 1000).div_ceil(AUDIO_BOUND_BITS_PER_SECOND)
}

/// A duration a header claims, raised to the size bound if that is longer.
fn at_least_size_bound(claimed_ms: u64, bytes: usize) -> (u64, DurationSource) {
    let bound = size_bound_ms(bytes);
    if claimed_ms >= bound {
        (claimed_ms, DurationSource::Container)
    } else {
        (bound, DurationSource::SizeBound)
    }
}

fn be24(data: &[u8], at: usize) -> Option<u32> {
    let bytes = data.get(at..at + 3)?;
    Some(u32::from(bytes[0]) << 16 | u32::from(bytes[1]) << 8 | u32::from(bytes[2]))
}

fn be64(data: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_be_bytes(data.get(at..at + 8)?.try_into().ok()?))
}

fn le32(data: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(data.get(at..at + 4)?.try_into().ok()?))
}

fn le64(data: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_le_bytes(data.get(at..at + 8)?.try_into().ok()?))
}

/// A WAV's RIFF chunks fill the file (its size is the file's), `fmt `
/// before `data`, one of each.
fn wav_duration(data: &[u8]) -> Option<(u64, DurationSource)> {
    if usize::try_from(le32(data, 4)?).ok()? != data.len() - 8 {
        return None;
    }
    let mut at = 12;
    let mut format = None;
    let mut samples = None;
    while at < data.len() {
        let kind = data.get(at..at + 4)?;
        let length = usize::try_from(le32(data, at + 4)?).ok()?;
        let end = at.checked_add(8)?.checked_add(length)?;
        let body = data.get(at + 8..end)?;
        match kind {
            b"fmt " if format.is_none() => format = Some(body),
            b"data" if format.is_some() && samples.is_none() => samples = Some(length),
            b"fmt " | b"data" => return None,
            _ => {}
        }
        // An odd chunk is padded to an even length, though some writers
        // leave the last one unpadded.
        at = if end == data.len() {
            end
        } else {
            end + length % 2
        };
    }
    if at != data.len() {
        return None;
    }
    wav_format_duration(format?, samples? as u64, data.len())
}

/// The GUID tail of `WAVE_FORMAT_EXTENSIBLE`'s PCM and float subformats.
const WAV_SUBFORMAT_TAIL: [u8; 12] = [
    0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xAA, 0x00, 0x38, 0x9B, 0x71,
];

/// The duration of `bytes` of audio in the format a `fmt ` chunk describes.
/// PCM and float are measured exactly once the header is consistent; any
/// other codec's byte rate could lie, so it is at least the size bound.
fn wav_format_duration(format: &[u8], bytes: u64, file: usize) -> Option<(u64, DurationSource)> {
    let tag = le16(format, 0)?;
    let channels = u64::from(le16(format, 2)?);
    let rate = u64::from(le32(format, 4)?);
    let byte_rate = u64::from(le32(format, 8)?);
    let block_align = u64::from(le16(format, 12)?);
    let bits = u64::from(le16(format, 14)?);
    let linear = match tag {
        1 | 3 => true,
        0xFFFE => {
            le16(format, 16)? >= 22
                && matches!(le32(format, 24)?, 1 | 3)
                && format.get(28..40)? == WAV_SUBFORMAT_TAIL
        }
        _ => false,
    };
    if !linear {
        let claimed = if byte_rate == 0 {
            0
        } else {
            (bytes * 1000).div_ceil(byte_rate)
        };
        return Some(at_least_size_bound(claimed, file));
    }
    let consistent = (1..=32).contains(&channels)
        && (1_000..=768_000).contains(&rate)
        && matches!(bits, 8 | 16 | 24 | 32 | 64)
        && block_align == channels * bits / 8
        && byte_rate == rate * block_align
        && bytes.is_multiple_of(block_align);
    consistent.then(|| {
        (
            (bytes * 1000).div_ceil(byte_rate),
            DurationSource::Container,
        )
    })
}

/// One MPEG audio frame's header.
#[derive(Clone, Copy)]
struct MpegFrame {
    /// The version and layer bits, which every frame of a stream shares.
    kind: u8,
    sample_rate: u32,
    length: usize,
    samples: u64,
}

/// Bitrates in kbps, by index 1 to 14.
const MPEG1_LAYER1: [u32; 14] = [
    32, 64, 96, 128, 160, 192, 224, 256, 288, 320, 352, 384, 416, 448,
];
const MPEG1_LAYER2: [u32; 14] = [
    32, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384,
];
const MPEG1_LAYER3: [u32; 14] = [
    32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320,
];
const MPEG2_LAYER1: [u32; 14] = [
    32, 48, 56, 64, 80, 96, 112, 128, 144, 160, 176, 192, 224, 256,
];
const MPEG2_LAYER23: [u32; 14] = [8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160];

/// The MPEG audio frame header at `at`, if it is a valid one (MPEG 1, 2 or
/// 2.5, Layer I, II or III, not free format, nothing reserved).
fn mpeg_frame(data: &[u8], at: usize) -> Option<MpegFrame> {
    let header = data.get(at..at + 4)?;
    if header[0] != 0xFF || header[1] & 0xE0 != 0xE0 {
        return None;
    }
    // Version: 0 is 2.5, 2 is 2, 3 is 1. Layer: 1 is III, 2 is II, 3 is I.
    let version = (header[1] >> 3) & 0x03;
    let layer = (header[1] >> 1) & 0x03;
    let bitrate_index = usize::from(header[2] >> 4);
    let rate_index = usize::from((header[2] >> 2) & 0x03);
    let padding = u32::from((header[2] >> 1) & 0x01);
    if version == 1
        || layer == 0
        || bitrate_index == 0
        || bitrate_index == 15
        || rate_index == 3
        || header[3] & 0x03 == 2
    {
        return None;
    }
    let mpeg1 = version == 3;
    let table = match (mpeg1, layer) {
        (true, 3) => MPEG1_LAYER1,
        (true, 2) => MPEG1_LAYER2,
        (true, _) => MPEG1_LAYER3,
        (false, 3) => MPEG2_LAYER1,
        (false, _) => MPEG2_LAYER23,
    };
    let bitrate = table[bitrate_index - 1] * 1000;
    let sample_rate = [44_100, 48_000, 32_000][rate_index] >> [2, 0, 1, 0][usize::from(version)];
    let (length, samples) = match layer {
        3 => ((12 * bitrate / sample_rate + padding) * 4, 384),
        2 => (144 * bitrate / sample_rate + padding, 1152),
        _ if mpeg1 => (144 * bitrate / sample_rate + padding, 1152),
        _ => (72 * bitrate / sample_rate + padding, 576),
    };
    Some(MpegFrame {
        kind: header[1] & 0x1E,
        sample_rate,
        length: usize::try_from(length).ok()?,
        samples,
    })
}

/// An MP3: an optional ID3v2 tag, then MPEG audio frames from the first
/// byte after it, every one walked and counted (a Xing or VBRI frame count
/// could lie, and is only a frame here), then only tags to the end.
fn mp3_duration(data: &[u8]) -> Option<(u64, DurationSource)> {
    let mut at = 0;
    if data.starts_with(b"ID3") {
        let size = data.get(6..10)?;
        if *data.get(3)? == 0xFF || size.iter().any(|byte| byte & 0x80 != 0) {
            return None;
        }
        let size = size
            .iter()
            .fold(0, |size, &byte| size << 7 | usize::from(byte));
        let footer = if *data.get(5)? & 0x10 == 0 { 0 } else { 10 };
        at = 10 + size + footer;
    }
    let first = mpeg_frame(data, at)?;
    let mut samples = 0;
    while let Some(frame) = mpeg_frame(data, at) {
        // Every frame of a stream shares its version, layer and rate.
        if frame.kind != first.kind || frame.sample_rate != first.sample_rate {
            return None;
        }
        at = at.checked_add(frame.length)?;
        if at > data.len() {
            return None;
        }
        samples += frame.samples;
    }
    if !mp3_tags_only(&data[at..]) {
        return None;
    }
    Some((
        (samples * 1000).div_ceil(u64::from(first.sample_rate)),
        DurationSource::Container,
    ))
}

/// Whether what follows an MP3's frames is only tags: an APEv2 tag and a
/// Lyrics3v2 block, in either order, then an ID3v1 tag, each optional.
fn mp3_tags_only(mut rest: &[u8]) -> bool {
    if rest.len() >= 128 && rest[rest.len() - 128..].starts_with(b"TAG") {
        rest = &rest[..rest.len() - 128];
    }
    for _ in 0..2 {
        if let Some(length) = ape_tag_length(rest).or_else(|| lyrics3_length(rest)) {
            rest = &rest[..rest.len() - length];
        }
    }
    rest.is_empty()
}

/// The length of the APEv2 tag ending `rest`: its footer gives the size of
/// its items and footer, and whether a header comes before them.
fn ape_tag_length(rest: &[u8]) -> Option<usize> {
    let footer = &rest[rest.len().checked_sub(32)?..];
    if !footer.starts_with(b"APETAGEX") {
        return None;
    }
    let size = usize::try_from(le32(footer, 12)?).ok()?;
    if size < 32 {
        return None;
    }
    let header = le32(footer, 20)? & 0x8000_0000 != 0;
    let length = if header { size.checked_add(32)? } else { size };
    let start = rest.len().checked_sub(length)?;
    (!header || rest[start..].starts_with(b"APETAGEX")).then_some(length)
}

/// The length of the Lyrics3v2 block ending `rest`: six digits give the
/// size from its `LYRICSBEGIN`, then `LYRICS200`.
fn lyrics3_length(rest: &[u8]) -> Option<usize> {
    let end = rest.len().checked_sub(15)?;
    if &rest[end + 6..] != b"LYRICS200" {
        return None;
    }
    let digits = std::str::from_utf8(&rest[end..end + 6]).ok()?;
    if !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let length = digits.parse::<usize>().ok()? + 15;
    let start = rest.len().checked_sub(length)?;
    rest[start..].starts_with(b"LYRICSBEGIN").then_some(length)
}

/// A FLAC: STREAMINFO first, metadata blocks to the last one, then an audio
/// frame. The total sample count is the duration when it is known; frames
/// are not walked (they carry no length).
fn flac_duration(data: &[u8]) -> Option<(u64, DurationSource)> {
    if *data.get(4)? & 0x7F != 0 || be24(data, 5)? != 34 {
        return None;
    }
    // Sample rate (20 bits), channels (3), bits per sample (5), total
    // samples (36).
    let info = be64(data, 18)?;
    let rate = info >> 44;
    let total = info & ((1 << 36) - 1);
    if rate == 0 {
        return None;
    }
    let mut at = 4;
    loop {
        let header = *data.get(at)?;
        let kind = header & 0x7F;
        if kind == 127 || (kind == 0 && at != 4) {
            return None;
        }
        at = at
            .checked_add(4)?
            .checked_add(usize::try_from(be24(data, at + 1)?).ok()?)?;
        if header & 0x80 != 0 {
            break;
        }
    }
    if be16(data, at)? & 0xFFFE != 0xFFF8 {
        return None;
    }
    Some(if total > 0 {
        ((total * 1000).div_ceil(rate), DurationSource::Container)
    } else {
        (size_bound_ms(data.len()), DurationSource::SizeBound)
    })
}

/// Ogg's CRC-32: polynomial 0x04C11DB7, not reflected, starting at zero.
const OGG_CRC: [u32; 256] = {
    let mut table = [0; 256];
    let mut index = 0;
    while index < 256 {
        let mut crc = (index as u32) << 24;
        let mut bit = 0;
        while bit < 8 {
            crc = if crc & 0x8000_0000 == 0 {
                crc << 1
            } else {
                (crc << 1) ^ 0x04C1_1DB7
            };
            bit += 1;
        }
        table[index] = crc;
        index += 1;
    }
    table
};

/// A page's CRC, taken with its own CRC field as zeros.
fn ogg_crc(page: &[u8]) -> u32 {
    page.iter().enumerate().fold(0, |crc, (at, &byte)| {
        let byte = if (22..26).contains(&at) { 0 } else { byte };
        (crc << 8) ^ OGG_CRC[usize::from((crc >> 24) as u8 ^ byte)]
    })
}

/// What an Ogg stream's first packet says it carries.
enum OggCodec {
    /// Vorbis at this rate: an audio packet decodes to at most half the
    /// long block's samples.
    Vorbis { rate: u64, half_block: u64 },
    /// Opus, always 48 kHz, with this many samples to skip at the start.
    Opus { pre_skip: u64 },
    /// Anything else, bounded by size.
    Other,
}

/// How much of each packet's start is kept to read it.
const OGG_PACKET_HEAD: usize = 64;

/// An Ogg file: pages from the first byte to the last, each with its CRC,
/// all of one logical stream (a second stream, chained or multiplexed,
/// could carry audio the first one's positions do not cover), in sequence,
/// every packet ended. Vorbis and Opus are counted packet by packet, and
/// the duration is the larger of that and the last granule position.
fn ogg_duration(data: &[u8]) -> Option<(u64, DurationSource)> {
    let mut at = 0;
    let mut stream: Option<(u32, u32)> = None;
    // The packet being read: its first bytes, its length, and whether one
    // is unfinished. The buffer is reused, as a file may hold millions.
    let mut head = Vec::with_capacity(OGG_PACKET_HEAD);
    let mut total = 0;
    let mut open = false;
    let mut index = 0u64;
    let mut codec = OggCodec::Other;
    let mut samples = 0u64;
    let mut granule = 0u64;
    while at < data.len() {
        let header = data.get(at..at + 27)?;
        let flags = header[5];
        if &header[..4] != b"OggS" || header[4] != 0 || flags & !0x07 != 0 {
            return None;
        }
        let (serial, sequence) = (le32(header, 14)?, le32(header, 18)?);
        let lacing = data.get(at + 27..at + 27 + usize::from(header[26]))?;
        let mut body = at + 27 + lacing.len();
        let end = body
            + lacing
                .iter()
                .map(|&length| usize::from(length))
                .sum::<usize>();
        let page = data.get(at..end)?;
        if ogg_crc(page) != le32(header, 22)? {
            return None;
        }
        let first = flags & 0x02 != 0;
        match stream {
            None if first => {}
            Some((stream, last))
                if !first && serial == stream && sequence == last.wrapping_add(1) => {}
            _ => return None,
        }
        stream = Some((serial, sequence));
        // A page continues a packet exactly when one is unfinished.
        if (flags & 0x01 != 0) != open {
            return None;
        }
        for &length in lacing {
            let segment = &data[body..body + usize::from(length)];
            body += usize::from(length);
            let keep = segment
                .len()
                .min(OGG_PACKET_HEAD.saturating_sub(head.len()));
            head.extend_from_slice(&segment[..keep]);
            total += segment.len();
            open = length == 255;
            if !open {
                samples += ogg_packet(&mut codec, index, &head, total)?;
                index += 1;
                head.clear();
                total = 0;
            }
        }
        let position = le64(header, 6)?;
        if position != u64::MAX {
            granule = position;
        }
        at = end;
    }
    if open {
        return None;
    }
    // A granule position may be anything: saturate, to be refused as too
    // long, rather than wrap.
    let counted = samples.max(granule).saturating_mul(1000);
    match codec {
        OggCodec::Vorbis { rate, .. } => Some((counted.div_ceil(rate), DurationSource::Container)),
        OggCodec::Opus { pre_skip } => Some((
            counted.saturating_sub(pre_skip * 1000).div_ceil(48_000),
            DurationSource::Container,
        )),
        OggCodec::Other => Some((size_bound_ms(data.len()), DurationSource::SizeBound)),
    }
}

/// Reads one whole packet (its first bytes and length): the first names the
/// codec, the headers after it are checked, and each audio packet's most
/// samples are returned. `None` refuses the file.
fn ogg_packet(codec: &mut OggCodec, index: u64, head: &[u8], length: usize) -> Option<u64> {
    if index == 0 {
        *codec = if head.starts_with(b"\x01vorbis") {
            // Version 0, channels, rate, three bitrates, the two block sizes
            // as powers of two, the framing bit.
            let sizes = *head.get(28)?;
            let (short, long) = (sizes & 0x0F, sizes >> 4);
            let rate = u64::from(le32(head, 12)?);
            if length != 30
                || le32(head, 7)? != 0
                || head[11] == 0
                || rate == 0
                || !(6 <= short && short <= long && long <= 13)
                || head[29] & 0x01 == 0
            {
                return None;
            }
            OggCodec::Vorbis {
                rate,
                half_block: 1 << (long - 1),
            }
        } else if head.starts_with(b"OpusHead") {
            // Version (major 0), channels, pre-skip.
            if length < 19 || head[8] >> 4 != 0 || head[9] == 0 {
                return None;
            }
            OggCodec::Opus {
                pre_skip: u64::from(le16(head, 10)?),
            }
        } else {
            OggCodec::Other
        };
        return Some(0);
    }
    match *codec {
        OggCodec::Vorbis { half_block, .. } => match index {
            1 => head.starts_with(b"\x03vorbis").then_some(0),
            2 => head.starts_with(b"\x05vorbis").then_some(0),
            // An empty packet is skipped; an audio packet's first bit is 0.
            _ if length == 0 => Some(0),
            _ => (head[0] & 0x01 == 0).then_some(half_block),
        },
        OggCodec::Opus { .. } => match index {
            1 => head.starts_with(b"OpusTags").then_some(0),
            _ => opus_samples(head),
        },
        OggCodec::Other => Some(0),
    }
}

/// An Opus packet's samples at 48 kHz, from its TOC byte (RFC 6716 3.1):
/// the configuration gives the frame size, the code the frame count. A
/// packet is at least one byte and at most 120 ms.
fn opus_samples(head: &[u8]) -> Option<u64> {
    let toc = *head.first()?;
    let config = toc >> 3;
    let frame = match config {
        0..=11 => [480, 960, 1920, 2880][usize::from(config % 4)],
        12..=15 => [480, 960][usize::from(config % 2)],
        _ => [120, 240, 480, 960][usize::from(config % 4)],
    };
    let frames = match toc & 0x03 {
        0 => 1,
        1 | 2 => 2,
        _ => u64::from(*head.get(1)? & 0x3F),
    };
    let samples = frame * frames;
    (frames > 0 && samples <= 5_760).then_some(samples)
}

/// An MP4 (or M4A): `ftyp` first, then top-level boxes filling the file,
/// among them `moov` and `mdat`. Bounded by size.
fn mp4_duration(data: &[u8]) -> Option<(u64, DurationSource)> {
    let mut at = 0;
    let (mut moov, mut mdat) = (false, false);
    while at < data.len() {
        let kind = data.get(at + 4..at + 8)?;
        let (header, length) = match be32(data, at)? {
            0 => (8, data.len() - at),
            1 => (16, usize::try_from(be64(data, at + 8)?).ok()?),
            size => (8, usize::try_from(size).ok()?),
        };
        if length < header || (at == 0 && (kind != b"ftyp" || length < 16)) {
            return None;
        }
        moov |= kind == b"moov";
        mdat |= kind == b"mdat";
        at = at.checked_add(length)?;
    }
    (at == data.len() && moov && mdat)
        .then(|| (size_bound_ms(data.len()), DurationSource::SizeBound))
}

/// An EBML element ID at `at` (its marker bit kept) and its length.
fn ebml_id(data: &[u8], at: usize) -> Option<(u32, usize)> {
    let length = data.get(at)?.leading_zeros() as usize + 1;
    if length > 4 {
        return None;
    }
    let id = data
        .get(at..at + length)?
        .iter()
        .fold(0, |id, &byte| id << 8 | u32::from(byte));
    Some((id, length))
}

/// An EBML size at `at`: its value (`None` when unknown, all ones) and its
/// length.
fn ebml_size(data: &[u8], at: usize) -> Option<(Option<u64>, usize)> {
    let first = *data.get(at)?;
    let length = first.leading_zeros() as usize + 1;
    if length > 8 {
        return None;
    }
    let value = data
        .get(at + 1..at + length)?
        .iter()
        .fold(u64::from(first) & (0xFF >> length), |value, &byte| {
            value << 8 | u64::from(byte)
        });
    let unknown = value == (1 << (7 * length)) - 1;
    Some(((!unknown).then_some(value), length))
}

/// A WebM: the EBML header, its children filling it and its DocType `webm`
/// (or `matroska`), then a Segment to the end of the file. A recorder
/// streams the Segment with an unknown size, so clusters are not walked:
/// bounded by size.
fn webm_duration(data: &[u8]) -> Option<(u64, DurationSource)> {
    let (size, length) = ebml_size(data, 4)?;
    let mut at = 4 + length;
    let end = at.checked_add(usize::try_from(size?).ok()?)?;
    if end > data.len() {
        return None;
    }
    let mut doc_type = false;
    while at < end {
        let (id, id_length) = ebml_id(data, at)?;
        let (size, size_length) = ebml_size(data, at + id_length)?;
        let start = at + id_length + size_length;
        let stop = start.checked_add(usize::try_from(size?).ok()?)?;
        if stop > end {
            return None;
        }
        if id == 0x4282 {
            // Strings may be padded with zeros.
            let value = &data[start..stop];
            let value = &value[..value
                .iter()
                .rposition(|&byte| byte != 0)
                .map_or(0, |last| last + 1)];
            doc_type = matches!(value, b"webm" | b"matroska");
        }
        at = stop;
    }
    if !doc_type || data.get(end..end + 4)? != [0x18, 0x53, 0x80, 0x67] {
        return None;
    }
    let (size, length) = ebml_size(data, end + 4)?;
    if let Some(size) = size {
        let segment_end = (end + 4 + length).checked_add(usize::try_from(size).ok()?)?;
        if segment_end != data.len() {
            return None;
        }
    }
    Some((size_bound_ms(data.len()), DurationSource::SizeBound))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A PNG of the given size, whole in its structure: IHDR, an IDAT and
    /// IEND (CRCs and pixel data are not checked, so they are zeros).
    pub(crate) fn png(width: u32, height: u32) -> Vec<u8> {
        let mut data = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
        data.extend_from_slice(&width.to_be_bytes());
        data.extend_from_slice(&height.to_be_bytes());
        data.extend_from_slice(&[8, 6, 0, 0, 0, 0, 0, 0, 0]);
        data.extend_from_slice(b"\0\0\0\x02IDAT\x78\x9c\0\0\0\0");
        data.extend_from_slice(b"\0\0\0\0IEND\xae\x42\x60\x82");
        data
    }

    pub(crate) fn png_data_url(width: u32, height: u32) -> String {
        format!(
            "data:image/png;base64,{}",
            base64::engine::general_purpose::STANDARD.encode(png(width, height))
        )
    }

    fn jpeg(width: u16, height: u16) -> Vec<u8> {
        let mut data = vec![0xFF, 0xD8];
        // An APP0 segment to skip, then fill bytes, then SOF2.
        data.extend_from_slice(&[0xFF, 0xE0, 0x00, 0x04, 0x00, 0x00]);
        data.extend_from_slice(&[0xFF, 0xFF, 0xC2, 0x00, 0x11, 0x08]);
        data.extend_from_slice(&height.to_be_bytes());
        data.extend_from_slice(&width.to_be_bytes());
        data.extend_from_slice(&[0; 10]);
        // A scan header, entropy-coded data and end of image.
        data.extend_from_slice(&[0xFF, 0xDA, 0x00, 0x02, 0x12, 0x34, 0xFF, 0xD9]);
        data
    }

    fn gif(width: u16, height: u16) -> Vec<u8> {
        let mut data = b"GIF89a".to_vec();
        data.extend_from_slice(&width.to_le_bytes());
        data.extend_from_slice(&height.to_le_bytes());
        // A two-color global table.
        data.extend_from_slice(&[0x80, 0, 0, 0, 0, 0, 0xFF, 0xFF, 0xFF]);
        // A graphic control extension, then one image and the trailer.
        data.extend_from_slice(&[0x21, 0xF9, 0x04, 0, 0, 0, 0, 0x00]);
        data.extend_from_slice(&[0x2C, 0, 0, 0, 0, 1, 0, 1, 0, 0x00]);
        data.extend_from_slice(&[0x02, 0x02, 0x44, 0x01, 0x00, 0x3B]);
        data
    }

    /// A WebP of one chunk, with its RIFF size and padding right.
    fn riff(chunk: &[u8], body: &[u8]) -> Vec<u8> {
        let mut data = b"RIFF\0\0\0\0WEBP".to_vec();
        data.extend_from_slice(chunk);
        data.extend_from_slice(&u32::try_from(body.len()).unwrap().to_le_bytes());
        data.extend_from_slice(body);
        if body.len() % 2 == 1 {
            data.push(0);
        }
        let size = u32::try_from(data.len() - 8).unwrap();
        data[4..8].copy_from_slice(&size.to_le_bytes());
        data
    }

    #[test]
    fn reads_each_format_s_type_and_size() {
        assert_eq!(sniff(&png(640, 480)), Some((ImageMediaType::Png, 640, 480)));
        assert_eq!(
            sniff(&jpeg(1024, 768)),
            Some((ImageMediaType::Jpeg, 1024, 768))
        );
        assert_eq!(sniff(&gif(320, 240)), Some((ImageMediaType::Gif, 320, 240)));

        let mut lossy = vec![0, 0, 0, 0x9D, 0x01, 0x2A];
        lossy.extend_from_slice(&800u16.to_le_bytes());
        lossy.extend_from_slice(&600u16.to_le_bytes());
        assert_eq!(
            sniff(&riff(b"VP8 ", &lossy)),
            Some((ImageMediaType::Webp, 800, 600))
        );
        let bits: u32 = (100 - 1) | ((50 - 1) << 14);
        let mut lossless = vec![0x2F];
        lossless.extend_from_slice(&bits.to_le_bytes());
        assert_eq!(
            sniff(&riff(b"VP8L", &lossless)),
            Some((ImageMediaType::Webp, 100, 50))
        );
        let mut extended = vec![0; 4];
        extended.extend_from_slice(&[0xFF, 0x0F, 0x00, 0x37, 0x04, 0x00]);
        let mut with_frame = riff(b"VP8X", &extended);
        let frame = riff(b"VP8 ", &lossy);
        with_frame.extend_from_slice(&frame[12..]);
        let size = u32::try_from(with_frame.len() - 8).unwrap();
        with_frame[4..8].copy_from_slice(&size.to_le_bytes());
        assert_eq!(sniff(&with_frame), Some((ImageMediaType::Webp, 4096, 1080)));
        // An extended header alone has no image.
        assert_eq!(sniff(&riff(b"VP8X", &extended)), None);

        assert_eq!(sniff(b"not an image"), None);
        assert_eq!(sniff(&[0xFF, 0xD8, 0xFF, 0xD9]), None);
        assert_eq!(sniff(&png(1, 1)[..20]), None);
    }

    #[test]
    fn truncated_or_padded_files_are_refused() {
        let whole: [Vec<u8>; 4] = [
            png(64, 32),
            jpeg(64, 32),
            gif(64, 32),
            riff(b"VP8L", &[0x2F, 0x3F, 0xC0, 0x07, 0x00, 0x00]),
        ];
        for data in whole {
            assert!(sniff(&data).is_some(), "{data:?}");
            for cut in 1..data.len() {
                assert_eq!(sniff(&data[..cut]), None, "cut at {cut} of {data:?}");
            }
            let mut padded = data.clone();
            padded.extend_from_slice(&[0, 0]);
            if padded.starts_with(&[0xFF, 0xD8]) {
                // A JPEG may carry data after its end (phones append some).
                assert!(sniff(&padded).is_some());
            } else {
                assert_eq!(sniff(&padded), None, "{padded:?}");
            }
        }
        // A header with nothing after it, as the review found.
        assert_eq!(sniff(b"GIF89a\x40\x01\xF0\x00"), None);
        // A PNG without image data.
        let mut no_idat = png(1, 1);
        no_idat.drain(33..47);
        assert_eq!(sniff(&no_idat), None);
    }

    #[test]
    fn data_urls_are_checked_against_their_bytes() {
        let image =
            ImageInput::from_data_url(&png_data_url(1024, 1024), Some(ImageDetail::High)).unwrap();
        assert_eq!(image.media_type(), ImageMediaType::Png);
        assert_eq!((image.width(), image.height()), (1024, 1024));
        assert_eq!(image.detail(), Some(ImageDetail::High));
        assert!(image.data_url().starts_with("data:image/png;base64,"));
        assert_eq!(image.sha256_hex().len(), 64);

        let encoded = base64::engine::general_purpose::STANDARD.encode(png(10, 10));
        assert_eq!(
            ImageInput::from_data_url("https://example.com/cat.png", None),
            Err(ImageError::NotDataUrl)
        );
        assert_eq!(
            ImageInput::from_data_url(&format!("data:image/png,{encoded}"), None),
            Err(ImageError::NotDataUrl)
        );
        assert_eq!(
            ImageInput::from_data_url(&format!("data:image/tiff;base64,{encoded}"), None),
            Err(ImageError::UnsupportedType)
        );
        assert_eq!(
            ImageInput::from_data_url(&format!("data:image/jpeg;base64,{encoded}"), None),
            Err(ImageError::TypeMismatch)
        );
        assert_eq!(
            ImageInput::from_data_url("data:image/png;base64,!!!", None),
            Err(ImageError::NotBase64)
        );
        assert_eq!(
            ImageInput::from_data_url(&png_data_url(8_001, 10), None),
            Err(ImageError::TooManyPixels)
        );
        assert_eq!(
            ImageInput::from_data_url(&png_data_url(0, 10), None),
            Err(ImageError::Unreadable)
        );
        assert_eq!(
            ImageInput::new(vec![0; MAX_IMAGE_BYTES + 1], ImageMediaType::Png, None),
            Err(ImageError::TooLarge)
        );
        // Upper-case scheme and type are taken.
        assert!(
            ImageInput::from_data_url(&format!("DATA:IMAGE/PNG;BASE64,{encoded}"), None).is_ok()
        );
    }

    #[test]
    fn the_token_bound_covers_every_provider_s_count() {
        let bound = |width, height| {
            ImageInput::new(png(width, height), ImageMediaType::Png, None)
                .unwrap()
                .token_bound()
        };
        let low = |width, height| {
            ImageInput::new(
                png(width, height),
                ImageMediaType::Png,
                Some(ImageDetail::Low),
            )
            .unwrap()
            .token_bound()
        };
        // gpt-4o-mini, the dearest tile model: a square image at high
        // detail is 768 by 768 after scaling, four tiles: 2,833 + 4 x 5,667
        // = 25,501 (OpenAI's own example).
        assert_eq!(bound(1024, 1024), 25_501);
        assert_eq!(bound(2048, 4096), 2_833 + 6 * 5_667);
        // A small image is scaled up here, so never undercounted.
        assert_eq!(bound(16, 16), 25_501);
        // At low detail, OpenAI counts the base alone; the pixel bound
        // covers the providers that ignore detail.
        assert_eq!(low(16, 16), 2_833);
        assert_eq!(low(1024, 1024), 2_048 + 2_560);
        // Anthropic counts width * height / 750 (about 1,398 at 1024x1024).
        assert!(low(1024, 1024) >= 1024 * 1024 / 750);
        // Capped for the largest images: 32,768 by pixels, 8 tiles at most.
        assert_eq!(low(8_000, 8_000), MAX_PIXEL_TOKENS);
        assert_eq!(bound(8_000, 2_000), 2_833 + 8 * 5_667);
        assert_eq!(MAX_IMAGE_TOKENS, 48_169);
        assert!((1..=8_000).step_by(397).all(|width| {
            (1..=8_000)
                .step_by(331)
                .all(|height| bound(width, height) <= MAX_IMAGE_TOKENS)
        }));
    }

    #[test]
    fn stored_images_round_trip_through_the_same_checks() {
        let image = ImageInput::from_data_url(&png_data_url(3, 4), Some(ImageDetail::Low)).unwrap();
        let json = serde_json::to_value(&image).unwrap();
        assert_eq!(json["media_type"], "image/png");
        assert_eq!(json["detail"], "low");
        let back: ImageInput = serde_json::from_value(json).unwrap();
        assert_eq!(back, image);
        assert!(
            serde_json::from_value::<ImageInput>(
                serde_json::json!({"media_type": "image/jpeg", "data": image.base64()})
            )
            .is_err()
        );
        assert!(!format!("{image:?}").contains(&image.base64()));
    }
}

#[cfg(test)]
mod audio_tests {
    use super::*;

    fn chunk(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut data = kind.to_vec();
        data.extend_from_slice(&u32::try_from(body.len()).unwrap().to_le_bytes());
        data.extend_from_slice(body);
        if body.len() % 2 == 1 {
            data.push(0);
        }
        data
    }

    /// A WAV of these chunks, with its RIFF size right.
    fn wave(chunks: &[Vec<u8>]) -> Vec<u8> {
        let mut data = b"RIFF\0\0\0\0WAVE".to_vec();
        for chunk in chunks {
            data.extend_from_slice(chunk);
        }
        let size = u32::try_from(data.len() - 8).unwrap();
        data[4..8].copy_from_slice(&size.to_le_bytes());
        data
    }

    /// A consistent `fmt ` body.
    fn fmt(tag: u16, channels: u16, rate: u32, bits: u16) -> Vec<u8> {
        let align = channels * bits / 8;
        let mut body = tag.to_le_bytes().to_vec();
        body.extend_from_slice(&channels.to_le_bytes());
        body.extend_from_slice(&rate.to_le_bytes());
        body.extend_from_slice(&(rate * u32::from(align)).to_le_bytes());
        body.extend_from_slice(&align.to_le_bytes());
        body.extend_from_slice(&bits.to_le_bytes());
        body
    }

    fn pcm(rate: u32, channels: u16, bits: u16, bytes: usize) -> Vec<u8> {
        wave(&[
            chunk(b"fmt ", &fmt(1, channels, rate, bits)),
            chunk(b"data", &vec![0; bytes]),
        ])
    }

    /// MPEG1 Layer III, 128 kbps, 44.1 kHz: 417 bytes, 1,152 samples.
    const MP3_HEADER: [u8; 4] = [0xFF, 0xFB, 0x90, 0x00];

    /// A frame of this header and length, its body zeros.
    fn frame(header: [u8; 4], length: usize) -> Vec<u8> {
        let mut data = header.to_vec();
        data.resize(length, 0);
        data
    }

    fn mp3(frames: usize) -> Vec<u8> {
        frame(MP3_HEADER, 417).repeat(frames)
    }

    fn id3v2(size: u32, footer: bool) -> Vec<u8> {
        let mut data = b"ID3\x04\x00".to_vec();
        data.push(if footer { 0x10 } else { 0 });
        data.extend(
            (0..4)
                .rev()
                .map(|shift| ((size >> (7 * shift)) & 0x7F) as u8),
        );
        data.resize(10 + size as usize + if footer { 10 } else { 0 }, 0);
        data
    }

    fn ape_tag(header: bool) -> Vec<u8> {
        let flags: u32 = if header { 0xA000_0000 } else { 0 };
        let part = |flags: u32| {
            let mut data = b"APETAGEX".to_vec();
            data.extend_from_slice(&2000u32.to_le_bytes());
            data.extend_from_slice(&42u32.to_le_bytes());
            data.extend_from_slice(&0u32.to_le_bytes());
            data.extend_from_slice(&flags.to_le_bytes());
            data.extend_from_slice(&[0; 8]);
            data
        };
        let mut data = if header { part(flags) } else { Vec::new() };
        data.extend_from_slice(&[0; 10]);
        data.extend(part(flags & !0x2000_0000));
        data
    }

    fn lyrics3() -> Vec<u8> {
        let mut data = b"LYRICSBEGININD00002".to_vec();
        data.extend_from_slice(format!("{:06}", data.len()).as_bytes());
        data.extend_from_slice(b"LYRICS200");
        data
    }

    fn id3v1() -> Vec<u8> {
        let mut data = b"TAG".to_vec();
        data.resize(128, 0);
        data
    }

    fn flac(rate: u64, total: u64, padding: bool) -> Vec<u8> {
        let mut data = b"fLaC".to_vec();
        data.extend_from_slice(&[if padding { 0x00 } else { 0x80 }, 0, 0, 34]);
        data.extend_from_slice(&[0x10, 0x00, 0x10, 0x00, 0, 0, 0, 0, 0, 0]);
        data.extend_from_slice(&(rate << 44 | 1 << 41 | 15 << 36 | total).to_be_bytes());
        data.extend_from_slice(&[0; 16]);
        if padding {
            data.extend_from_slice(&[0x81, 0, 0, 4, 0, 0, 0, 0]);
        }
        data.extend_from_slice(&[0xFF, 0xF8, 0x69, 0x08, 0, 0, 0, 0]);
        data
    }

    /// One Ogg page, its CRC right.
    fn page(
        flags: u8,
        granule: u64,
        serial: u32,
        sequence: u32,
        lacing: &[u8],
        body: &[u8],
    ) -> Vec<u8> {
        let mut data = b"OggS\0".to_vec();
        data.push(flags);
        data.extend_from_slice(&granule.to_le_bytes());
        data.extend_from_slice(&serial.to_le_bytes());
        data.extend_from_slice(&sequence.to_le_bytes());
        data.extend_from_slice(&[0; 4]);
        data.push(u8::try_from(lacing.len()).unwrap());
        data.extend_from_slice(lacing);
        data.extend_from_slice(body);
        let crc = ogg_crc(&data);
        data[22..26].copy_from_slice(&crc.to_le_bytes());
        data
    }

    /// Whole packets as a page's lacing values and body.
    fn laced(packets: &[Vec<u8>]) -> (Vec<u8>, Vec<u8>) {
        let (mut lacing, mut body) = (Vec::new(), Vec::new());
        for packet in packets {
            lacing.extend(std::iter::repeat_n(255, packet.len() / 255));
            lacing.push(u8::try_from(packet.len() % 255).unwrap());
            body.extend_from_slice(packet);
        }
        (lacing, body)
    }

    /// An Ogg stream of pages of whole packets: (flags, granule, packets).
    fn ogg(pages: &[(u8, u64, Vec<Vec<u8>>)]) -> Vec<u8> {
        let mut data = Vec::new();
        for (sequence, (flags, granule, packets)) in pages.iter().enumerate() {
            let (lacing, body) = laced(packets);
            data.extend(page(*flags, *granule, 7, sequence as u32, &lacing, &body));
        }
        data
    }

    fn opus_head(pre_skip: u16) -> Vec<u8> {
        let mut head = b"OpusHead\x01\x02".to_vec();
        head.extend_from_slice(&pre_skip.to_le_bytes());
        head.extend_from_slice(&48_000u32.to_le_bytes());
        head.extend_from_slice(&[0, 0, 0]);
        head
    }

    /// Opus with this many 20 ms packets (CELT, one frame each).
    fn opus(pre_skip: u16, packets: usize, granule: u64) -> Vec<u8> {
        ogg(&[
            (0x02, 0, vec![opus_head(pre_skip)]),
            (0, 0, vec![b"OpusTags\0\0\0\0\0\0\0\0".to_vec()]),
            (0x04, granule, vec![vec![0xF8, 0xFF, 0xFE]; packets]),
        ])
    }

    fn vorbis(packets: usize, granule: u64) -> Vec<u8> {
        vorbis_with(vec![vec![0x00, 0x11]; packets], granule)
    }

    /// Vorbis, 44.1 kHz mono, blocks of 256 and 2,048 samples, then these
    /// audio packets.
    fn vorbis_with(audio: Vec<Vec<u8>>, granule: u64) -> Vec<u8> {
        let mut id = b"\x01vorbis\0\0\0\0\x01".to_vec();
        id.extend_from_slice(&44_100u32.to_le_bytes());
        id.extend_from_slice(&[0; 12]);
        id.extend_from_slice(&[0xB8, 0x01]);
        ogg(&[
            (0x02, 0, vec![id]),
            (
                0,
                0,
                vec![
                    b"\x03vorbis\0\0\0\0\0\0\0\0\x01".to_vec(),
                    b"\x05vorbis\0".to_vec(),
                ],
            ),
            (0x04, granule, audio),
        ])
    }

    fn mp4_box(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut data = u32::try_from(body.len() + 8)
            .unwrap()
            .to_be_bytes()
            .to_vec();
        data.extend_from_slice(kind);
        data.extend_from_slice(body);
        data
    }

    fn m4a() -> Vec<u8> {
        let mut data = mp4_box(b"ftyp", b"M4A \0\0\0\0isom");
        data.extend(mp4_box(b"moov", &[0; 8]));
        data.extend(mp4_box(b"mdat", &[0; 1000]));
        data
    }

    /// A WebM: the EBML header with this DocType, then a Segment of 100
    /// bytes, its size given or unknown.
    fn webm(doc_type: &[u8], known: bool) -> Vec<u8> {
        let mut data = vec![0x1A, 0x45, 0xDF, 0xA3];
        data.push(0x80 | u8::try_from(doc_type.len() + 3).unwrap());
        data.extend_from_slice(&[0x42, 0x82, 0x80 | u8::try_from(doc_type.len()).unwrap()]);
        data.extend_from_slice(doc_type);
        data.extend_from_slice(&[0x18, 0x53, 0x80, 0x67]);
        if known {
            data.push(0x80 | 100);
        } else {
            data.extend_from_slice(&[0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]);
        }
        data.extend_from_slice(&[0; 100]);
        data
    }

    /// What a size-bounded clip of this format sniffs as.
    fn sized(format: AudioFormat, data: &[u8]) -> Option<(AudioFormat, u64, DurationSource)> {
        Some((format, size_bound_ms(data.len()), DurationSource::SizeBound))
    }

    const WAV: AudioFormat = AudioFormat::Wav;
    const CONTAINER: DurationSource = DurationSource::Container;

    #[test]
    fn formats_name_their_types() {
        for format in [
            AudioFormat::Wav,
            AudioFormat::Mp3,
            AudioFormat::Flac,
            AudioFormat::Ogg,
            AudioFormat::Mp4,
            AudioFormat::Webm,
        ] {
            assert_eq!(AudioFormat::parse(format.as_str()), Some(format));
            assert!(format.media_type().starts_with("audio/"));
            assert_eq!(
                format.chat(),
                matches!(format, AudioFormat::Wav | AudioFormat::Mp3)
            );
        }
        assert_eq!(AudioFormat::Mp3.media_type(), "audio/mpeg");
        assert_eq!(AudioFormat::parse("WAV"), None);
        assert_eq!(AudioFormat::parse("m4a"), None);
        assert_eq!(size_bound_ms(2), 1);
        assert_eq!(size_bound_ms(3), 2);
    }

    #[test]
    fn wav_is_measured_from_its_samples() {
        assert_eq!(
            sniff_audio(&pcm(16_000, 1, 16, 32_000)),
            Some((WAV, 1000, CONTAINER))
        );
        assert_eq!(
            sniff_audio(&pcm(44_100, 2, 16, 176_400)),
            Some((WAV, 1000, CONTAINER))
        );
        assert_eq!(
            sniff_audio(&pcm(48_000, 2, 24, 2_880)),
            Some((WAV, 10, CONTAINER))
        );
        // Rounded up: one sample of 8 kHz is an eighth of a ms.
        assert_eq!(sniff_audio(&pcm(8_000, 1, 8, 1)), Some((WAV, 1, CONTAINER)));
        assert_eq!(sniff_audio(&pcm(8_000, 1, 8, 0)), Some((WAV, 0, CONTAINER)));
        let float = wave(&[
            chunk(b"fmt ", &fmt(3, 1, 48_000, 32)),
            chunk(b"data", &[0; 19_200]),
        ]);
        assert_eq!(sniff_audio(&float), Some((WAV, 100, CONTAINER)));
        // WAVE_FORMAT_EXTENSIBLE with the PCM subformat, and other chunks
        // before and after the data.
        let mut extensible = fmt(0xFFFE, 2, 16_000, 16);
        extensible.extend_from_slice(&[22, 0, 16, 0, 3, 0, 0, 0, 1, 0, 0, 0]);
        extensible.extend_from_slice(&WAV_SUBFORMAT_TAIL);
        let data = wave(&[
            chunk(b"LIST", b"INFOabc"),
            chunk(b"fmt ", &extensible),
            chunk(b"data", &[0; 64_000]),
            chunk(b"id3 ", &[1; 5]),
        ]);
        assert_eq!(sniff_audio(&data), Some((WAV, 1000, CONTAINER)));
        // The last chunk's pad byte may be missing.
        let mut unpadded = pcm(8_000, 1, 8, 101);
        unpadded.pop();
        let size = u32::try_from(unpadded.len() - 8).unwrap();
        unpadded[4..8].copy_from_slice(&size.to_le_bytes());
        assert_eq!(sniff_audio(&unpadded), Some((WAV, 13, CONTAINER)));
    }

    #[test]
    fn inconsistent_wav_headers_are_refused() {
        let with = |fmt_body: Vec<u8>, bytes: usize| {
            sniff_audio(&wave(&[
                chunk(b"fmt ", &fmt_body),
                chunk(b"data", &vec![0; bytes]),
            ]))
        };
        let mut wrong_align = fmt(1, 2, 16_000, 16);
        wrong_align[12] = 2;
        assert_eq!(with(wrong_align, 64), None);
        let mut wrong_rate = fmt(1, 1, 16_000, 16);
        wrong_rate[8] ^= 1;
        assert_eq!(with(wrong_rate, 64), None);
        assert_eq!(with(fmt(1, 1, 999, 8), 64), None);
        assert_eq!(with(fmt(1, 1, 768_001, 8), 64), None);
        assert_eq!(with(fmt(1, 1, 16_000, 12), 64), None);
        assert_eq!(with(fmt(1, 0, 16_000, 16), 0), None);
        assert_eq!(with(fmt(1, 33, 16_000, 8), 33), None);
        // A partial final sample.
        assert_eq!(with(fmt(1, 1, 16_000, 16), 63), None);
        // An extensible header of another subformat is not taken as PCM.
        let mut extensible = fmt(0xFFFE, 1, 16_000, 16);
        extensible.extend_from_slice(&[22, 0, 16, 0, 4, 0, 0, 0, 2, 0, 0, 0]);
        extensible.extend_from_slice(&WAV_SUBFORMAT_TAIL);
        let data = wave(&[chunk(b"fmt ", &extensible), chunk(b"data", &[0; 32_000])]);
        assert_eq!(sniff_audio(&data), sized(WAV, &data));
        // Data before its format, two data chunks, no data, a short format.
        let fmt_chunk = chunk(b"fmt ", &fmt(1, 1, 8_000, 8));
        let data_chunk = chunk(b"data", &[0; 10]);
        assert_eq!(
            sniff_audio(&wave(&[data_chunk.clone(), fmt_chunk.clone()])),
            None
        );
        assert_eq!(
            sniff_audio(&wave(&[
                fmt_chunk.clone(),
                data_chunk.clone(),
                data_chunk.clone()
            ])),
            None
        );
        assert_eq!(sniff_audio(&wave(std::slice::from_ref(&fmt_chunk))), None);
        assert_eq!(
            sniff_audio(&wave(&[chunk(b"fmt ", &[1, 0, 1, 0]), data_chunk.clone()])),
            None
        );
        // A data chunk claiming more than the file holds, its RIFF size
        // matching the file.
        let mut long = pcm(8_000, 1, 8, 10);
        let at = long.len() - 14;
        long[at..at + 4].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(sniff_audio(&long), None);
        // A RIFF size other than the file's.
        let mut wrong_size = pcm(8_000, 1, 8, 10);
        wrong_size[4] += 2;
        assert_eq!(sniff_audio(&wrong_size), None);
    }

    #[test]
    fn compressed_wav_is_at_least_the_size_bound() {
        // mu-law, 8 kHz: 8,000 bytes is a second by the header, but the
        // header could lie, so the size bound (half a ms a byte) wins.
        let mu_law = wave(&[
            chunk(b"fmt ", &fmt(7, 1, 8_000, 8)),
            chunk(b"data", &[0; 8_000]),
        ]);
        assert_eq!(
            sniff_audio(&mu_law),
            Some((WAV, 4_022, DurationSource::SizeBound))
        );
        // A header claiming longer than the bound is believed.
        let mut slow = fmt(7, 1, 8_000, 8);
        slow[8..12].copy_from_slice(&1_000u32.to_le_bytes());
        let data = wave(&[chunk(b"fmt ", &slow), chunk(b"data", &[0; 8_000])]);
        assert_eq!(sniff_audio(&data), Some((WAV, 8_000, CONTAINER)));
        // No byte rate at all.
        let mut none = fmt(0x11, 1, 8_000, 4);
        none[8..12].copy_from_slice(&[0; 4]);
        let data = wave(&[chunk(b"fmt ", &none), chunk(b"data", &[0; 100])]);
        assert_eq!(sniff_audio(&data), sized(WAV, &data));
    }

    #[test]
    fn mp3_frames_are_each_counted() {
        let mp3_format = AudioFormat::Mp3;
        // 100 frames of 1,152 samples at 44.1 kHz: 2,612.2 ms.
        assert_eq!(sniff_audio(&mp3(100)), Some((mp3_format, 2_613, CONTAINER)));
        assert_eq!(sniff_audio(&mp3(1)), Some((mp3_format, 27, CONTAINER)));
        // A padded frame is a byte longer.
        let mut padded = frame([0xFF, 0xFB, 0x92, 0x00], 418);
        padded.extend(mp3(1));
        assert_eq!(sniff_audio(&padded), Some((mp3_format, 53, CONTAINER)));
        // MPEG 2 Layer III, 64 kbps, 16 kHz: 288 bytes, 576 samples, 36 ms.
        let mpeg2 = frame([0xFF, 0xF3, 0x88, 0x00], 288).repeat(10);
        assert_eq!(sniff_audio(&mpeg2), Some((mp3_format, 360, CONTAINER)));
        // MPEG 2.5 Layer III, 8 kbps, 8 kHz: 72 bytes, 576 samples, 72 ms.
        let mpeg25 = frame([0xFF, 0xE3, 0x18, 0x00], 72).repeat(3);
        assert_eq!(sniff_audio(&mpeg25), Some((mp3_format, 216, CONTAINER)));
        // MPEG 1 Layer I, 32 kbps, 44.1 kHz: 32 bytes, 384 samples.
        let layer1 = frame([0xFF, 0xFF, 0x10, 0x00], 32).repeat(441);
        assert_eq!(sniff_audio(&layer1), Some((mp3_format, 3_840, CONTAINER)));
        // MPEG 1 Layer II, 32 kbps, 44.1 kHz: 104 bytes, 1,152 samples.
        let layer2 = frame([0xFF, 0xFD, 0x10, 0x00], 104).repeat(441);
        assert_eq!(sniff_audio(&layer2), Some((mp3_format, 11_520, CONTAINER)));
    }

    #[test]
    fn mp3_tags_are_skipped_and_nothing_else() {
        let expected = Some((AudioFormat::Mp3, 2_613, CONTAINER));
        for (before, after) in [
            (id3v2(300, false), Vec::new()),
            (id3v2(300, true), id3v1()),
            (Vec::new(), [ape_tag(true), id3v1()].concat()),
            (Vec::new(), ape_tag(false)),
            (Vec::new(), [lyrics3(), id3v1()].concat()),
            (Vec::new(), [ape_tag(true), lyrics3(), id3v1()].concat()),
            (Vec::new(), [lyrics3(), ape_tag(false)].concat()),
        ] {
            let data = [before.clone(), mp3(100), after.clone()].concat();
            assert_eq!(sniff_audio(&data), expected, "{before:?} {after:?}");
            let mut padded = data.clone();
            padded.push(0);
            assert_eq!(sniff_audio(&padded), None);
        }
        // Garbage before the first frame, after an ID3v2 tag or alone.
        assert_eq!(sniff_audio(&[vec![0; 2], mp3(3)].concat()), None);
        assert_eq!(
            sniff_audio(&[id3v2(10, false), vec![0; 2], mp3(3)].concat()),
            None
        );
        // An ID3v2 tag with nothing after it, or a bad size.
        assert_eq!(sniff_audio(&id3v2(10, false)), None);
        let mut bad_size = [id3v2(10, false), mp3(3)].concat();
        bad_size[9] |= 0x80;
        assert_eq!(sniff_audio(&bad_size), None);
        // Garbage between frames and tags, or a partial frame.
        assert_eq!(
            sniff_audio(&[mp3(3), b"junk".to_vec(), id3v1()].concat()),
            None
        );
        assert_eq!(sniff_audio(&[mp3(3), MP3_HEADER.to_vec()].concat()), None);
        // A broken APE footer.
        let mut ape = ape_tag(false);
        ape[33] = 0x80;
        assert_eq!(sniff_audio(&[mp3(3), ape].concat()), None);
    }

    #[test]
    fn mp3_headers_must_be_valid_and_agree() {
        for header in [
            // Free format, bad bitrate, reserved rate, version, layer and
            // emphasis.
            [0xFF, 0xFB, 0x00, 0x00],
            [0xFF, 0xFB, 0xF0, 0x00],
            [0xFF, 0xFB, 0x9C, 0x00],
            [0xFF, 0xEB, 0x90, 0x00],
            [0xFF, 0xF9, 0x90, 0x00],
            [0xFF, 0xFB, 0x90, 0x02],
        ] {
            assert_eq!(
                sniff_audio(&frame(header, 417).repeat(2)),
                None,
                "{header:?}"
            );
            assert_eq!(sniff_audio(&[mp3(2), frame(header, 417)].concat()), None);
        }
        // A frame at another sample rate or layer is not of this stream.
        let other_rate = frame([0xFF, 0xFB, 0x94, 0x00], 384);
        assert_eq!(sniff_audio(&[mp3(2), other_rate].concat()), None);
        let layer2 = frame([0xFF, 0xFD, 0x90, 0x00], 417);
        assert_eq!(sniff_audio(&[mp3(2), layer2].concat()), None);
    }

    #[test]
    fn flac_takes_its_total_samples() {
        let flac_format = AudioFormat::Flac;
        assert_eq!(
            sniff_audio(&flac(44_100, 44_100, false)),
            Some((flac_format, 1000, CONTAINER))
        );
        assert_eq!(
            sniff_audio(&flac(48_000, 48_001, true)),
            Some((flac_format, 1001, CONTAINER))
        );
        // Unknown total samples: bounded by size.
        let unknown = flac(44_100, 0, true);
        assert_eq!(sniff_audio(&unknown), sized(AudioFormat::Flac, &unknown));
        assert_eq!(size_bound_ms(unknown.len()), 29);
        // No sample rate, no frame after the metadata, STREAMINFO not first
        // or twice, a block past the end.
        assert_eq!(sniff_audio(&flac(0, 100, false)), None);
        let whole = flac(44_100, 100, true);
        assert_eq!(sniff_audio(&whole[..whole.len() - 8]), None);
        let mut garbage = whole.clone();
        let at = garbage.len() - 8;
        garbage[at + 1] = 0xF0;
        assert_eq!(sniff_audio(&garbage), None);
        let mut second = whole.clone();
        second[4..8].copy_from_slice(&[0x01, 0, 0, 34]);
        assert_eq!(sniff_audio(&second), None);
        let mut twice = whole.clone();
        twice[42] = 0x80;
        assert_eq!(sniff_audio(&twice), None);
        let mut long = whole;
        long[45] = 0xFF;
        assert_eq!(sniff_audio(&long), None);
    }

    #[test]
    fn ogg_crc_is_the_unreflected_crc32() {
        // CRC-32/CKSUM's check value, before its final inversion.
        assert_eq!(ogg_crc(b"123456789"), !0x765E_7680);
    }

    #[test]
    fn opus_is_counted_packet_by_packet() {
        let ogg_format = AudioFormat::Ogg;
        // 50 packets of 20 ms, less a pre-skip of 312 samples: 993.5 ms.
        assert_eq!(
            sniff_audio(&opus(312, 50, 48_000)),
            Some((ogg_format, 994, CONTAINER))
        );
        // A granule position claiming less is overruled by the packets.
        assert_eq!(
            sniff_audio(&opus(312, 50, 960)),
            Some((ogg_format, 994, CONTAINER))
        );
        // One claiming more is believed.
        assert_eq!(
            sniff_audio(&opus(0, 50, 96_000)),
            Some((ogg_format, 2_000, CONTAINER))
        );
        assert_eq!(
            sniff_audio(&opus(0, 50, u64::MAX)),
            Some((ogg_format, 1_000, CONTAINER))
        );
        // Code 3: a frame count byte, up to 120 ms a packet.
        let packets = |toc: Vec<u8>| {
            ogg(&[
                (0x02, 0, vec![opus_head(0)]),
                (0, 0, vec![b"OpusTags".to_vec()]),
                (0x04, 0, vec![toc]),
            ])
        };
        assert_eq!(
            sniff_audio(&packets(vec![0xFB, 6])),
            Some((ogg_format, 120, CONTAINER))
        );
        assert_eq!(sniff_audio(&packets(vec![0xFB, 7])), None);
        assert_eq!(sniff_audio(&packets(vec![0xFB, 0])), None);
        assert_eq!(sniff_audio(&packets(vec![0xFB])), None);
        // SILK 60 ms, two frames: 120 ms.
        assert_eq!(
            sniff_audio(&packets(vec![0x19, 0, 0])),
            Some((ogg_format, 120, CONTAINER))
        );
        // A packet is at least a byte.
        assert_eq!(sniff_audio(&packets(Vec::new())), None);
        // Not OpusTags second.
        let data = ogg(&[
            (0x02, 0, vec![opus_head(0)]),
            (0, 0, vec![b"OpusTagz".to_vec()]),
        ]);
        assert_eq!(sniff_audio(&data), None);
    }

    #[test]
    fn ogg_packets_may_span_pages() {
        let mut long = vec![0xF8];
        long.resize(300, 0);
        let mut data = ogg(&[
            (0x02, 0, vec![opus_head(0)]),
            (0, 0, vec![b"OpusTags".to_vec()]),
        ]);
        data.extend(page(0, u64::MAX, 7, 2, &[255], &long[..255]));
        data.extend(page(0x01 | 0x04, 960, 7, 3, &[45], &long[255..]));
        assert_eq!(sniff_audio(&data), Some((AudioFormat::Ogg, 20, CONTAINER)));
        // A packet left unfinished at the end.
        let cut = data.len() - (27 + 1 + 45);
        assert_eq!(sniff_audio(&data[..cut]), None);
        // A continuation with nothing to continue, or a fresh page while a
        // packet is unfinished.
        let mut orphan = ogg(&[(0x02, 0, vec![opus_head(0)])]);
        orphan.extend(page(0x01, 0, 7, 1, &[8], b"OpusTags"));
        assert_eq!(sniff_audio(&orphan), None);
        let mut abandoned = data[..cut].to_vec();
        abandoned.extend(page(0, 960, 7, 3, &[45], &long[255..]));
        assert_eq!(sniff_audio(&abandoned), None);
    }

    #[test]
    fn vorbis_packets_bound_its_duration() {
        let ogg_format = AudioFormat::Ogg;
        assert_eq!(
            sniff_audio(&vorbis(10, 44_100)),
            Some((ogg_format, 1000, CONTAINER))
        );
        // Ten packets of at most 1,024 samples each, whatever the granule.
        assert_eq!(
            sniff_audio(&vorbis(10, 100)),
            Some((ogg_format, 233, CONTAINER))
        );
        // A header packet among the audio.
        assert_eq!(
            sniff_audio(&vorbis_with(vec![vec![0x00], vec![0x01]], 0)),
            None
        );
        // An empty packet is skipped.
        assert_eq!(
            sniff_audio(&vorbis_with(vec![Vec::new(), vec![0x00]], 0)),
            Some((ogg_format, 24, CONTAINER))
        );
        // An identification header out of range.
        let mut id = b"\x01vorbis\0\0\0\0\x01".to_vec();
        id.extend_from_slice(&44_100u32.to_le_bytes());
        id.extend_from_slice(&[0; 12]);
        id.extend_from_slice(&[0x8B, 0x01]);
        assert_eq!(sniff_audio(&ogg(&[(0x02, 0, vec![id])])), None);
    }

    #[test]
    fn ogg_pages_must_tile_one_stream() {
        let whole = opus(312, 50, 48_000);
        // A flipped byte fails the CRC.
        let mut flipped = whole.clone();
        let at = flipped.len() - 1;
        flipped[at] ^= 1;
        assert_eq!(sniff_audio(&flipped), None);
        // A second stream, chained or multiplexed.
        let (lacing, body) = laced(&[opus_head(0)]);
        let second = [whole.clone(), page(0x02, 0, 8, 0, &lacing, &body)].concat();
        assert_eq!(sniff_audio(&second), None);
        let (lacing, body) = laced(&[vec![0xF8]]);
        let other = [whole.clone(), page(0, 0, 8, 3, &lacing, &body)].concat();
        assert_eq!(sniff_audio(&other), None);
        // A page out of sequence, or a second start.
        let skipped = [whole.clone(), page(0, 0, 7, 5, &lacing, &body)].concat();
        assert_eq!(sniff_audio(&skipped), None);
        let restarted = [whole.clone(), page(0x02, 0, 7, 3, &lacing, &body)].concat();
        assert_eq!(sniff_audio(&restarted), None);
        // The first page must start the stream.
        assert_eq!(sniff_audio(&ogg(&[(0, 0, vec![opus_head(0)])])), None);
        // Other codecs are bounded by size.
        let speex = ogg(&[
            (0x02, 0, vec![b"Speex   1.2".to_vec()]),
            (0x04, 1, vec![vec![0; 500]]),
        ]);
        assert_eq!(sniff_audio(&speex), sized(AudioFormat::Ogg, &speex));
    }

    #[test]
    fn mp4_boxes_must_tile_the_file() {
        let whole = m4a();
        assert_eq!(sniff_audio(&whole), sized(AudioFormat::Mp4, &whole));
        let ftyp = mp4_box(b"ftyp", b"M4A \0\0\0\0isom");
        let moov = mp4_box(b"moov", &[0; 8]);
        // A 64-bit size, and a last box running to the end.
        let mut large = vec![0, 0, 0, 1];
        large.extend_from_slice(b"mdat");
        large.extend_from_slice(&26u64.to_be_bytes());
        large.extend_from_slice(&[0; 10]);
        let data = [ftyp.clone(), large, moov.clone()].concat();
        assert_eq!(sniff_audio(&data), sized(AudioFormat::Mp4, &data));
        let open = [ftyp.clone(), moov.clone(), b"\0\0\0\0mdat\0\0".to_vec()].concat();
        assert_eq!(sniff_audio(&open), sized(AudioFormat::Mp4, &open));
        // No moov, no mdat, a box too small, a short ftyp.
        assert_eq!(
            sniff_audio(&[ftyp.clone(), mp4_box(b"mdat", &[0; 8])].concat()),
            None
        );
        assert_eq!(sniff_audio(&[ftyp.clone(), moov.clone()].concat()), None);
        let tiny = [ftyp.clone(), moov.clone(), b"\0\0\0\x04mdat".to_vec()].concat();
        assert_eq!(sniff_audio(&tiny), None);
        let short = [mp4_box(b"ftyp", b"M4A "), moov, mp4_box(b"mdat", &[])].concat();
        assert_eq!(sniff_audio(&short), None);
    }

    #[test]
    fn webm_has_an_ebml_header_and_a_segment() {
        for data in [
            webm(b"webm", true),
            webm(b"webm", false),
            webm(b"matroska", true),
            webm(b"webm\0\0", true),
        ] {
            assert_eq!(
                sniff_audio(&data),
                sized(AudioFormat::Webm, &data),
                "{data:?}"
            );
        }
        assert_eq!(sniff_audio(&webm(b"mkv", true)), None);
        // A Segment of known size must end the file.
        let mut long = webm(b"webm", true);
        long.push(0);
        assert_eq!(sniff_audio(&long), None);
        // The header's size unknown, or past its children.
        let mut unknown = webm(b"webm", true);
        unknown[4] = 0xFF;
        assert_eq!(sniff_audio(&unknown), None);
        let mut over = webm(b"webm", true);
        over[4] += 1;
        assert_eq!(sniff_audio(&over), None);
        // No Segment after the header.
        let mut cluster = webm(b"webm", true);
        cluster[12..16].copy_from_slice(&[0x1F, 0x43, 0xB6, 0x75]);
        assert_eq!(sniff_audio(&cluster), None);
    }

    #[test]
    fn truncated_or_padded_clips_are_refused() {
        // Walked to their end: every cut is refused, and padding.
        let walked = [pcm(8_000, 1, 8, 101), m4a(), webm(b"webm", true)];
        for data in walked {
            assert!(sniff_audio(&data).is_some());
            for cut in 1..data.len() {
                assert_eq!(sniff_audio(&data[..cut]), None, "cut at {cut} of {data:?}");
            }
            let mut padded = data.clone();
            padded.extend_from_slice(&[0, 0]);
            assert_eq!(sniff_audio(&padded), None);
        }
        // Cut by a byte, cut in half, padded.
        let others = [
            pcm(16_000, 1, 16, 32_000),
            [id3v2(20, false), mp3(3), id3v1()].concat(),
            mp3(3),
            opus(312, 50, 48_000),
            vorbis(10, 44_100),
        ];
        for data in others {
            assert!(sniff_audio(&data).is_some());
            assert_eq!(sniff_audio(&data[..data.len() - 1]), None);
            assert_eq!(sniff_audio(&data[..data.len() / 2]), None);
            let mut padded = data.clone();
            padded.extend_from_slice(&[0, 0]);
            assert_eq!(sniff_audio(&padded), None);
        }
        // FLAC's frames are not walked, so only its metadata is checked.
        let whole = flac(44_100, 44_100, true);
        assert_eq!(sniff_audio(&whole[..whole.len() / 2]), None);
        assert_eq!(sniff_audio(b"not audio"), None);
        assert_eq!(sniff_audio(b"RIFF\x04\0\0\0WEBP"), None);
        assert_eq!(sniff_audio(&[]), None);
    }

    #[test]
    fn clips_are_checked_against_their_bytes() {
        let encoded = base64::engine::general_purpose::STANDARD.encode(pcm(16_000, 1, 16, 32_000));
        let clip = AudioInput::from_base64(&encoded, "wav").unwrap();
        assert_eq!(clip.format(), AudioFormat::Wav);
        assert_eq!(clip.duration_ms(), 1000);
        assert_eq!(clip.duration_source(), CONTAINER);
        assert_eq!(clip.seconds(), 1);
        assert_eq!(clip.token_bound(), 64);
        assert_eq!(clip.bytes(), 32_044);
        assert_eq!(clip.base64(), encoded);
        assert_eq!(clip.data().len(), 32_044);
        assert_eq!(clip.sha256_hex().len(), 64);
        assert_eq!(clip.sha256_hex()[..2], format!("{:02x}", clip.sha256()[0]));

        let mp3_encoded = base64::engine::general_purpose::STANDARD.encode(mp3(10));
        assert_eq!(
            AudioInput::from_base64(&mp3_encoded, "mp3")
                .unwrap()
                .format(),
            AudioFormat::Mp3
        );
        assert_eq!(
            AudioInput::from_base64(&mp3_encoded, "wav"),
            Err(AudioError::TypeMismatch)
        );
        for format in ["flac", "ogg", "mp4", "webm", "WAV", "mpeg", ""] {
            assert_eq!(
                AudioInput::from_base64(&encoded, format),
                Err(AudioError::UnsupportedFormat)
            );
        }
        assert_eq!(
            AudioInput::from_base64("!!!", "wav"),
            Err(AudioError::NotBase64)
        );
        assert_eq!(AudioInput::from_base64("", "wav"), Err(AudioError::Empty));
        assert_eq!(
            AudioInput::from_base64(&"A".repeat(MAX_AUDIO_BYTES / 3 * 4 + 12), "wav"),
            Err(AudioError::TooLarge)
        );
        assert_eq!(
            AudioInput::from_base64("bm90IGF1ZGlv", "mp3"),
            Err(AudioError::Unreadable)
        );

        // Any format comes through new, checked against a declared one.
        let flac_clip = AudioInput::new(flac(44_100, 88_200, false), None).unwrap();
        assert_eq!(
            (flac_clip.format(), flac_clip.seconds()),
            (AudioFormat::Flac, 2)
        );
        assert_eq!(flac_clip.token_bound(), 128);
        assert_eq!(
            AudioInput::new(m4a(), Some(AudioFormat::Webm)),
            Err(AudioError::TypeMismatch)
        );
        assert_eq!(
            AudioInput::new(m4a(), Some(AudioFormat::Mp4))
                .unwrap()
                .duration_source(),
            DurationSource::SizeBound
        );
        assert_eq!(AudioInput::new(Vec::new(), None), Err(AudioError::Empty));
        assert_eq!(
            AudioInput::new(vec![0; MAX_AUDIO_BYTES + 1], None),
            Err(AudioError::TooLarge)
        );
        assert_eq!(
            AudioInput::new(vec![0; 64], None),
            Err(AudioError::Unreadable)
        );
        // A compressed WAV claiming a byte a second: past a day.
        let mut slow = fmt(7, 1, 8_000, 8);
        slow[8..12].copy_from_slice(&1u32.to_le_bytes());
        let data = wave(&[chunk(b"fmt ", &slow), chunk(b"data", &vec![0; 86_401])]);
        assert_eq!(AudioInput::new(data, None), Err(AudioError::TooLong));
        let mut day = fmt(7, 1, 8_000, 8);
        day[8..12].copy_from_slice(&1u32.to_le_bytes());
        let data = wave(&[chunk(b"fmt ", &day), chunk(b"data", &vec![0; 86_400])]);
        assert_eq!(AudioInput::new(data, None).unwrap().seconds(), 86_400);
        // A granule position near the top of its range does not wrap.
        for granule in [u64::MAX - 1, u64::MAX / 1000 + 1, 1 << 62] {
            assert_eq!(
                AudioInput::new(opus(0, 1, granule), None),
                Err(AudioError::TooLong)
            );
            assert_eq!(
                AudioInput::new(vorbis(1, granule), None),
                Err(AudioError::TooLong)
            );
        }
    }

    #[test]
    fn seconds_round_up_to_at_least_one() {
        // 8-bit mono at 1 kHz: a byte a ms.
        let seconds = |bytes| {
            AudioInput::new(pcm(1_000, 1, 8, bytes), Some(AudioFormat::Wav))
                .unwrap()
                .seconds()
        };
        assert_eq!(seconds(0), 1);
        assert_eq!(seconds(1), 1);
        assert_eq!(seconds(1000), 1);
        assert_eq!(seconds(1001), 2);
        assert_eq!(seconds(2500), 3);
    }

    #[test]
    fn stored_clips_round_trip_through_the_same_checks() {
        let clip = AudioInput::new(mp3(10), None).unwrap();
        let json = serde_json::to_value(&clip).unwrap();
        assert_eq!(json["format"], "mp3");
        assert_eq!(json["data"], clip.base64());
        let back: AudioInput = serde_json::from_value(json).unwrap();
        assert_eq!(back, clip);
        for stored in [
            serde_json::json!({"format": "wav", "data": clip.base64()}),
            serde_json::json!({"format": "aac", "data": clip.base64()}),
            serde_json::json!({"format": "mp3", "data": "!!!"}),
            serde_json::json!({"format": "mp3", "data": ""}),
        ] {
            assert!(serde_json::from_value::<AudioInput>(stored).is_err());
        }
        let flac_clip = AudioInput::new(flac(44_100, 100, false), None).unwrap();
        let back: AudioInput =
            serde_json::from_value(serde_json::to_value(&flac_clip).unwrap()).unwrap();
        assert_eq!(back, flac_clip);
        let debug = format!("{clip:?}");
        assert!(!debug.contains(&clip.base64()));
        assert!(debug.contains("Mp3") && debug.contains(&clip.sha256_hex()[..12]));
    }
}
