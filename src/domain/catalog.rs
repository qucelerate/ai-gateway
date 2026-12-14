use sha2::{Digest, Sha256};
use std::{fmt, str::FromStr};
use thiserror::Error;

use super::{accounting::Currency, identity::OrganizationId};

pub const MAX_MANIFEST_BYTES: usize = 1024 * 1024;
pub const MAX_MANIFEST_ITEMS: usize = 256;

/// Declares a fieldless enum whose `ALL`, `as_str` and `FromStr` all come from
/// one variant list, so a new variant cannot be missing from `ALL` and every
/// matrix test that iterates it.
macro_rules! catalog_enum {
    (
        $(#[$meta:meta])*
        $name:ident, unknown = $unknown:expr,
        { $($variant:ident => $text:literal),+ $(,)? }
    ) => {
        $(#[$meta])*
        pub enum $name {
            $($variant),+
        }
        impl $name {
            pub const ALL: [Self; [$($text),+].len()] = [$(Self::$variant),+];

            pub fn as_str(self) -> &'static str {
                match self {
                    $(Self::$variant => $text),+
                }
            }
        }
        impl FromStr for $name {
            type Err = CatalogError;
            fn from_str(value: &str) -> Result<Self, Self::Err> {
                match value {
                    $($text => Ok(Self::$variant),)+
                    _ => Err($unknown(value.to_owned(), [$($text),+].join(", "))),
                }
            }
        }
    };
}

catalog_enum! {
    #[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
    ProviderFamily, unknown = CatalogError::UnknownProviderFamily, {
        OpenAi => "openai",
        Anthropic => "anthropic",
        Gemini => "gemini",
        Bedrock => "bedrock",
        BedrockMantle => "bedrock-mantle",
        AzureOpenAi => "azure-openai",
        AzureAiFoundry => "azure-ai-foundry",
        OpenAiCompatible => "openai-compatible",
    }
}

catalog_enum! {
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    CatalogOperation, unknown = CatalogError::UnknownOperation, {
        Chat => "chat",
        ChatStream => "chat_stream",
        Embeddings => "embeddings",
        ChatBatch => "chat_batch",
        EmbeddingsBatch => "embeddings_batch",
        ImageGeneration => "image_generation",
        Transcription => "transcription",
        Speech => "speech",
        Realtime => "realtime",
    }
}

impl CatalogOperation {
    /// The operations a manifest declares. Streaming is a delivery mode of
    /// chat (D-020): a streamed request takes the alias's `chat` route.
    /// `chat_stream` remains a variant only so releases stored before D-020
    /// still read, and route as they did.
    pub const DECLARED: [Self; 8] = [
        Self::Chat,
        Self::Embeddings,
        Self::ChatBatch,
        Self::EmbeddingsBatch,
        Self::ImageGeneration,
        Self::Transcription,
        Self::Speech,
        Self::Realtime,
    ];

    /// The batch operation (D-021) whose lines are requests of `self`.
    pub fn batched(self) -> Option<Self> {
        match self {
            Self::Chat => Some(Self::ChatBatch),
            Self::Embeddings => Some(Self::EmbeddingsBatch),
            // Image generation (D-037), transcription and speech (D-038)
            // and realtime sessions (D-039) have no batch operation.
            Self::ChatStream
            | Self::ChatBatch
            | Self::EmbeddingsBatch
            | Self::ImageGeneration
            | Self::Transcription
            | Self::Speech
            | Self::Realtime => None,
        }
    }

    /// The single-request operation a batch operation's lines are.
    pub fn unbatched(self) -> Self {
        match self {
            Self::ChatBatch => Self::Chat,
            Self::EmbeddingsBatch => Self::Embeddings,
            other => other,
        }
    }

    pub fn is_batch(self) -> bool {
        matches!(self, Self::ChatBatch | Self::EmbeddingsBatch)
    }
}

impl ProviderFamily {
    /// Operations the family's adapter implements. The catalog refuses any
    /// other, and the database guard `gateway.prevent_anthropic_embeddings()`
    /// enforces the same rule.
    pub fn supports(self, operation: CatalogOperation) -> bool {
        if operation.is_batch() {
            // Native batches (D-021) only where the adapter submits them;
            // the other families gain them milestone by milestone.
            // Bedrock's embedding models take one text per batch record and
            // Agent Platform's take no `generateContent`: their embedding
            // batches run emulated, on the embeddings route.
            if matches!(self, Self::Bedrock | Self::Gemini)
                && operation == CatalogOperation::EmbeddingsBatch
            {
                return false;
            }
            return self.supports_batch() && self.supports(operation.unbatched());
        }
        match operation {
            // The families whose adapters generate images (D-037).
            CatalogOperation::ImageGeneration => matches!(
                self,
                Self::OpenAi | Self::AzureOpenAi | Self::Gemini | Self::Bedrock
            ),
            // The families whose adapters transcribe and speak (D-038):
            // Gemini's chat models transcribe, and a Bedrock connection
            // serves Amazon Transcribe and Polly (`domain::aws_audio`).
            CatalogOperation::Transcription => matches!(
                self,
                Self::OpenAi | Self::AzureOpenAi | Self::Gemini | Self::Bedrock
            ),
            CatalogOperation::Speech => matches!(
                self,
                Self::OpenAi | Self::AzureOpenAi | Self::Gemini | Self::Bedrock
            ),
            // The families whose adapters open realtime sessions (D-039):
            // OpenAI's Realtime events, passed through or translated from
            // Gemini Live and Amazon Nova Sonic.
            CatalogOperation::Realtime => matches!(
                self,
                Self::OpenAi | Self::AzureOpenAi | Self::Gemini | Self::Bedrock
            ),
            CatalogOperation::Embeddings => self != Self::Anthropic,
            _ => true,
        }
    }

    /// The family whose price sources price this one's models: Bedrock's
    /// Mantle endpoint (#618) is priced by the AWS Price List's Bedrock
    /// offer, as `{model}-mantle-standard`.
    pub fn price_family(self) -> Self {
        match self {
            Self::BedrockMantle => Self::Bedrock,
            other => other,
        }
    }

    /// Whether the family's adapter runs provider batch jobs.
    pub fn supports_batch(self) -> bool {
        matches!(
            self,
            Self::OpenAi | Self::AzureOpenAi | Self::Anthropic | Self::Bedrock | Self::Gemini
        )
    }

    /// Whether the adapter counts chat input tokens exactly through a
    /// provider API. Only these families may declare `provider_api_exact`;
    /// every other adapter returns `UnsupportedFeature` from
    /// `count_chat_input_tokens`.
    pub fn counts_chat_input_exactly(self) -> bool {
        matches!(self, Self::Anthropic | Self::Gemini)
    }

    /// Whether `price` charges for a usage dimension the adapter never
    /// reports. Such a price must be zero; the database guard enforces the
    /// same rule.
    fn prices_unreported_usage(self, price: &PriceManifest) -> bool {
        self.charges_unreported_usage(
            price.cached_input_minor_per_token,
            price.reasoning_minor_per_token,
            price.other_minor_per_token,
        )
    }

    /// [`Self::prices_unreported_usage`] for bare per-token prices, as a
    /// price override carries them. Every adapter reports cached input and
    /// other tokens (Anthropic's and Bedrock's cache reads and writes), so
    /// only reasoning is checked today.
    pub fn charges_unreported_usage(self, _cached_input: i64, reasoning: i64, _other: i64) -> bool {
        match self {
            // Both count thinking as output, never apart.
            Self::Anthropic | Self::Bedrock => reasoning != 0,
            Self::OpenAi
            | Self::Gemini
            | Self::AzureOpenAi
            | Self::AzureAiFoundry
            | Self::OpenAiCompatible
            | Self::BedrockMantle => false,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ChatInputCountMode {
    ProviderApiExact,
    Unsupported,
}

impl ChatInputCountMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ProviderApiExact => "provider_api_exact",
            Self::Unsupported => "unsupported",
        }
    }
}

impl FromStr for ChatInputCountMode {
    type Err = CatalogError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "provider_api_exact" => Ok(Self::ProviderApiExact),
            "unsupported" => Ok(Self::Unsupported),
            _ => Err(CatalogError::InvalidGraph(format!(
                "`chat_input_count_mode` is `{value}`; use `provider_api_exact` or `unsupported`"
            ))),
        }
    }
}

#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct CatalogManifest {
    pub release: ReleaseManifest,
    pub providers: Vec<ProviderManifest>,
    pub deployments: Vec<DeploymentManifest>,
    pub prices: Vec<PriceManifest>,
    pub routes: Vec<RouteManifest>,
    /// The MCP servers the organization fronts (D-043). Absent from the
    /// canonical form when empty, so releases written before keep their
    /// digest.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mcp_servers: Vec<crate::domain::mcp::McpServerManifest>,
}

#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct ReleaseManifest {
    pub version: String,
}
#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderManifest {
    pub adapter_instance_key: String,
    pub family: String,
}
#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct DeploymentManifest {
    pub name: String,
    pub model: String,
    pub location: Option<String>,
    pub adapter_instance_key: String,
    #[serde(default)]
    pub capabilities: Vec<CapabilityManifest>,
}

/// Capability policy is catalog data, not an environment routing default.
#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct CapabilityManifest {
    pub operation: String,
    pub max_input_bytes: u64,
    pub max_output_tokens: u32,
    pub max_tokens_per_byte: u32,
    pub tokenizer: String,
    pub reservation_ttl_seconds: u64,
    #[serde(alias = "chat_input_count_mode")]
    pub chat_input_count_mode: String,
    /// Reasoning tokens reserved on top of a request's output cap, for a
    /// model whose reasoning the cap does not bound (xAI's Grok reports it
    /// apart from `completion_tokens` and reasons past `max_tokens`). Zero,
    /// the default, means reasoning falls within the output cap. Omitted
    /// from the manifest when zero, so releases without it keep their
    /// digest.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub reasoning_allowance_tokens: u32,
    /// Whether the deployment takes function tools (D-032). Only chat
    /// capabilities may; false, the default, refuses requests that use
    /// tools. Omitted from the manifest when false, so releases without it
    /// keep their digest.
    #[serde(default, skip_serializing_if = "is_false")]
    pub tools: bool,
    /// Whether the deployment takes images in chat messages (D-036). Only
    /// chat capabilities may; false, the default, refuses requests that
    /// carry images. Omitted from the manifest when false, so releases
    /// without it keep their digest.
    #[serde(default, skip_serializing_if = "is_false")]
    pub images: bool,
    /// Whether the deployment takes structured output: an answer held to a
    /// JSON Schema (D-040). Only chat capabilities may; false, the default,
    /// refuses requests that ask for it. Omitted from the manifest when
    /// false, so releases without it keep their digest.
    #[serde(default, skip_serializing_if = "is_false")]
    pub structured_output: bool,
    /// The reasoning efforts the deployment takes (D-041): each a level a
    /// request's `reasoning_effort` may name, passed to the provider in its
    /// own form. Only chat capabilities may list them, each at most once;
    /// empty, the default, refuses requests that ask for one. Omitted from
    /// the manifest when empty, so releases without it keep their digest.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reasoning_efforts: Vec<crate::domain::inference::ReasoningEffort>,
    /// The sizes and qualities an image generation deployment takes
    /// (D-037), the first its default. Required on an `image_generation`
    /// capability and refused on any other; omitted from the manifest when
    /// empty, so releases without it keep their digest.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub image_options: Vec<ImageOption>,
    /// Whether the deployment takes audio clips in chat messages (D-038).
    /// Only chat capabilities may, and never on a family whose API hears no
    /// audio (Anthropic, Bedrock) or a Gemini partner model or endpoint;
    /// false, the default, refuses requests that carry audio. Omitted from
    /// the manifest when false, so releases without it keep their digest.
    #[serde(default, skip_serializing_if = "is_false")]
    pub audio_input: bool,
    /// A realtime session's limits (D-039): how long a session may last and
    /// the most input one response may read. Only a `realtime` capability
    /// may set them; one that does not takes [`RealtimeLimits::default`].
    /// Omitted from the manifest when unset, so releases without it keep
    /// their digest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub realtime: Option<RealtimeLimits>,
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// The limits of a realtime deployment's sessions (D-039).
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct RealtimeLimits {
    /// The longest a session may last, in seconds; the gateway closes it
    /// then. OpenAI ends its own sessions after 60 minutes.
    #[serde(default = "RealtimeLimits::default_session_seconds")]
    pub max_session_seconds: u32,
    /// The most input tokens one response may read: the conversation the
    /// model hears, text and audio, cached or not. Each response's hold
    /// covers the conversation so far up to this bound, so it should be the
    /// model's context window (32,768 tokens for `gpt-realtime`).
    #[serde(default = "RealtimeLimits::default_input_tokens")]
    pub max_input_tokens: u32,
}

impl RealtimeLimits {
    pub const DEFAULT_SESSION_SECONDS: u32 = 30 * 60;
    pub const DEFAULT_INPUT_TOKENS: u32 = 32_768;
    /// OpenAI's own session limit.
    pub const MAX_SESSION_SECONDS: u32 = 60 * 60;
    pub const MAX_INPUT_TOKENS: u32 = 2_000_000;

    fn default_session_seconds() -> u32 {
        Self::DEFAULT_SESSION_SECONDS
    }

    fn default_input_tokens() -> u32 {
        Self::DEFAULT_INPUT_TOKENS
    }

    /// Whether both limits are in range.
    pub fn is_valid(&self) -> bool {
        (1..=Self::MAX_SESSION_SECONDS).contains(&self.max_session_seconds)
            && (1..=Self::MAX_INPUT_TOKENS).contains(&self.max_input_tokens)
    }
}

impl Default for RealtimeLimits {
    fn default() -> Self {
        Self {
            max_session_seconds: Self::DEFAULT_SESSION_SECONDS,
            max_input_tokens: Self::DEFAULT_INPUT_TOKENS,
        }
    }
}

/// One size and quality an image generation deployment takes (D-037), in
/// its provider's own terms (`1024x1024`, `high`; `standard` where the
/// provider has one quality).
#[derive(Clone, Debug, Eq, PartialEq, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct ImageOption {
    pub size: String,
    pub quality: String,
    /// The most output tokens one image of this size and quality can take,
    /// from the provider's documentation, where the provider bills image
    /// output by tokens (`gpt-image-1`, Gemini's image models). Required on
    /// every option of a deployment priced by tokens: the reservation holds
    /// `n` times it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u32>,
}

impl ImageOption {
    /// Whether this option is `size` and `quality`.
    pub fn is(&self, size: &str, quality: &str) -> bool {
        self.size == size && self.quality == quality
    }
}

/// A per-image price (D-037): what one image of a size and quality costs,
/// in money units (`MONEY_SCALE` of the currency's smallest unit).
#[derive(Clone, Debug, Eq, PartialEq, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct ImagePrice {
    pub size: String,
    pub quality: String,
    pub minor_per_image: i64,
}

/// The option an image request takes from `options` (D-037): the first
/// matching whichever of `size` and `quality` it names, or the first (the
/// default) when it names neither. `None` when none matches.
pub fn select_image_option<'a>(
    options: &'a [ImageOption],
    size: Option<&str>,
    quality: Option<&str>,
) -> Option<&'a ImageOption> {
    let matches = |size_matches: &dyn Fn(&ImageOption, &str) -> bool| {
        options.iter().find(|option| {
            size.is_none_or(|size| size_matches(option, size))
                && quality.is_none_or(|quality| option.quality == quality)
        })
    };
    // A size named exactly first; else a size written as an aspect ratio
    // (`16:9`, as Google's `aspectRatio` names one) takes the first option of
    // that ratio, so an app asking in Google's terms is served by a route
    // sized in pixels. A size in pixels is only ever itself.
    matches(&|option, size| option.size == size).or_else(|| {
        let size = size.filter(|size| size.contains(':'))?;
        let ratio = aspect_ratio(size)?;
        matches(&|option, _| aspect_ratio(&option.size) == Some(ratio))
    })
}

/// A size's aspect ratio in lowest terms: `16:9` as written (reduced),
/// `1536x1024` as `3:2`; `None` for anything else.
fn aspect_ratio(size: &str) -> Option<(u32, u32)> {
    let (width, height) = size.split_once(':').or_else(|| size.split_once('x'))?;
    let (width, height) = (width.parse::<u32>().ok()?, height.parse::<u32>().ok()?);
    if width == 0 || height == 0 {
        return None;
    }
    fn gcd(a: u32, b: u32) -> u32 {
        if b == 0 { a } else { gcd(b, a % b) }
    }
    let divisor = gcd(width, height);
    Some((width / divisor, height / divisor))
}

/// The per-image price of `size` and `quality` in `prices`, if listed.
pub fn image_price(prices: &[ImagePrice], size: &str, quality: &str) -> Option<i64> {
    prices
        .iter()
        .find(|price| price.size == size && price.quality == quality)
        .map(|price| price.minor_per_image)
}

/// Whether `model` names an image generation model (D-037): OpenAI's
/// `gpt-image-*` and `dall-e-*`, Google's `imagen-*` and Gemini image models
/// (`gemini-2.5-flash-image`), Amazon's Nova Canvas and Titan Image
/// Generator. None of them answers chat, so auto-offer never offers them
/// as chat; nor does it offer them for image generation, whose sizes and
/// prices an admin sets.
pub fn is_image_model(model: &str) -> bool {
    let model = model.to_ascii_lowercase();
    ["-image", "dall-e", "imagen-", "nova-canvas", "titan-image"]
        .iter()
        .any(|marker| model.contains(marker))
}

/// The most sizes and qualities one deployment may list.
pub const MAX_IMAGE_OPTIONS: usize = 32;
/// The most output tokens an image option may bound one image at.
pub const MAX_IMAGE_OUTPUT_TOKENS: u32 = 1_000_000;

/// The wire API a deployment's tool calls travel over (D-032): its family's,
/// except on a Gemini (Agent Platform) account, where a partner model is
/// called through its publisher's API (Claude through Anthropic's Messages
/// API) and a project's endpoint through what it serves, known only when it
/// is called.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ToolWire {
    /// OpenAI-shaped chat completions: OpenAI, Azure OpenAI, Foundry,
    /// OpenAI-compatible servers, and Agent Platform's OpenAI-compatible
    /// and Mistral partner models.
    OpenAi,
    /// Anthropic's Messages API: Anthropic, and Claude on Agent Platform.
    /// (Foundry's Claude deployments are told apart only when called; their
    /// ids and options are the same as OpenAI's for this purpose.)
    Anthropic,
    /// Bedrock's Converse API.
    Bedrock,
    /// Gemini's `generateContent`: Google's models.
    Gemini,
    /// An Agent Platform endpoint, whose wire is read when it is called.
    Endpoint,
}

/// How a wire's tool call ids look, which decides whether a conversation's
/// calls can be replayed to another deployment (D-032).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ToolCallIds {
    /// Gemini's: made by the gateway, carrying the call's thought signature
    /// (`call_1~sig~…`), which no other provider accepts and without which
    /// Gemini 3 refuses a replayed call.
    Gemini,
    /// Short ids of letters, digits, `_` and `-`, as OpenAI, Anthropic and
    /// Bedrock make and take them.
    Plain,
    /// An endpoint's: unknown until it is called.
    Unknown,
}

impl ToolWire {
    /// The wire `model` on a `family` account is called through.
    pub fn of(family: ProviderFamily, model: &str) -> Self {
        use crate::domain::agent_platform::{AgentPlatformModel, WireApi};
        match family {
            ProviderFamily::Anthropic => Self::Anthropic,
            ProviderFamily::Bedrock => Self::Bedrock,
            ProviderFamily::Gemini => match AgentPlatformModel::parse(model) {
                Some(AgentPlatformModel::Endpoint(_)) => Self::Endpoint,
                Some(AgentPlatformModel::Partner {
                    wire_api: Some(WireApi::AnthropicMessages),
                    ..
                }) => Self::Anthropic,
                Some(AgentPlatformModel::Partner {
                    wire_api: Some(WireApi::MistralChat | WireApi::OpenAiChat),
                    ..
                }) => Self::OpenAi,
                // Google's models, and identifiers the adapter refuses anyway.
                _ => Self::Gemini,
            },
            _ => Self::OpenAi,
        }
    }

    /// The tool options this wire refuses rather than drops (D-032):
    /// Bedrock's Converse has no tool choice of none, and neither Converse
    /// nor Gemini can limit a response to one call. An endpoint's are
    /// checked when it is called.
    pub fn option_refusals(self) -> ToolOptionRefusals {
        match self {
            Self::Bedrock => ToolOptionRefusals {
                tool_choice_none: Some(
                    "Bedrock's Converse API has no tool_choice none; leave out tools instead",
                ),
                serial_calls: Some(
                    "Bedrock's Converse API cannot limit a response to one tool call (parallel_tool_calls false)",
                ),
                top_k: None,
            },
            Self::Gemini => ToolOptionRefusals {
                tool_choice_none: None,
                serial_calls: Some(
                    "Gemini cannot limit a response to one tool call (parallel_tool_calls false)",
                ),
                top_k: None,
            },
            Self::OpenAi | Self::Anthropic | Self::Endpoint => ToolOptionRefusals::default(),
        }
    }

    /// Why this wire cannot serve `request`'s tool options as asked, or
    /// `None` when it can.
    pub fn option_refusal(
        self,
        request: &crate::domain::inference::ChatRequest,
    ) -> Option<&'static str> {
        self.option_refusals().refusal(request)
    }

    pub fn call_ids(self) -> ToolCallIds {
        match self {
            Self::Gemini => ToolCallIds::Gemini,
            Self::Endpoint => ToolCallIds::Unknown,
            Self::OpenAi | Self::Anthropic | Self::Bedrock => ToolCallIds::Plain,
        }
    }
}

/// The tool options (D-032) and sampling options (D-057) some deployment
/// of a route refuses, each with why: a route refuses an option if any
/// deployment it may reach does, so a failover never meets a refusal after
/// the request was reserved.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ToolOptionRefusals {
    /// `tool_choice: none`.
    pub tool_choice_none: Option<&'static str>,
    /// `parallel_tool_calls: false`.
    pub serial_calls: Option<&'static str>,
    /// `top_k` (D-057).
    pub top_k: Option<&'static str>,
}

/// Why a deployment of `model` on a `family` account cannot take `top_k`
/// (D-057), or `None` when it can: OpenAI's Chat Completions API (OpenAI,
/// Azure OpenAI, and Agent Platform's OpenAI-compatible and Mistral partner
/// models) and Azure AI Foundry's Model Inference API have none (a Foundry
/// deployment is known to be Claude only once it is called), and Bedrock's
/// Converse takes it only as a model's own field, which the gateway sends
/// for Claude and Nova. Anthropic, Gemini, OpenAI-compatible servers
/// (vLLM, SGLang, llama.cpp, Ollama) and Bedrock's OpenAI-compatible
/// endpoint are sent it; a server there that does not take it answers so.
pub fn top_k_refusal(family: ProviderFamily, model: &str) -> Option<&'static str> {
    match family {
        ProviderFamily::OpenAi | ProviderFamily::AzureOpenAi => Some(
            "top_k is not supported by OpenAI's Chat Completions API, which a deployment of this model alias is called through; leave out top_k",
        ),
        ProviderFamily::AzureAiFoundry => Some(
            "top_k is not supported by Azure AI Foundry's Model Inference API, which a deployment of this model alias is called through; leave out top_k",
        ),
        ProviderFamily::Bedrock
            if !bedrock_names(model, "anthropic", "claude-")
                && !bedrock_names(model, "amazon", "nova") =>
        {
            Some(
                "top_k is not supported on Bedrock's Converse API except for Claude and Nova models, and a deployment of this model alias is another; leave out top_k",
            )
        }
        ProviderFamily::Gemini if ToolWire::of(family, model) == ToolWire::OpenAi => Some(
            "top_k is not supported by the chat API of an Agent Platform partner model this model alias routes to; leave out top_k",
        ),
        _ => None,
    }
}

/// Whether a Bedrock model id names a model of `vendor` whose name starts
/// with `prefix` (`anthropic.claude-…`, its inference profiles
/// `us.anthropic.claude-…`, `amazon.nova-…`), by the id's dotted segments,
/// within an ARN too.
pub fn bedrock_names(model: &str, vendor: &str, prefix: &str) -> bool {
    model
        .split('.')
        .collect::<Vec<_>>()
        .windows(2)
        .any(|pair| pair[0].ends_with(vendor) && pair[1].starts_with(prefix))
}

impl ToolOptionRefusals {
    /// What a deployment of `model` on a `family` account (as the catalog
    /// names it) refuses; a family the gateway does not know refuses
    /// nothing here (its adapter refuses the route).
    pub fn of(family: &str, model: &str) -> Self {
        family
            .parse::<ProviderFamily>()
            .map(|family| Self {
                top_k: top_k_refusal(family, model),
                ..ToolWire::of(family, model).option_refusals()
            })
            .unwrap_or_default()
    }

    /// What either refuses.
    pub fn or(self, other: Self) -> Self {
        Self {
            tool_choice_none: self.tool_choice_none.or(other.tool_choice_none),
            serial_calls: self.serial_calls.or(other.serial_calls),
            top_k: self.top_k.or(other.top_k),
        }
    }

    /// Why `request`'s sampling options are refused (D-057), or `None`.
    pub fn sampling_refusal(
        self,
        request: &crate::domain::inference::ChatRequest,
    ) -> Option<&'static str> {
        request.sampling.top_k.and(self.top_k)
    }

    /// Why `request`'s tool options are refused, or `None`.
    pub fn refusal(self, request: &crate::domain::inference::ChatRequest) -> Option<&'static str> {
        use crate::domain::inference::ToolChoice;
        if request.tool_choice == Some(ToolChoice::None)
            && let Some(why) = self.tool_choice_none
        {
            return Some(why);
        }
        if request.parallel_tool_calls == Some(false)
            && let Some(why) = self.serial_calls
        {
            return Some(why);
        }
        None
    }
}

/// The call id dialect of a deployment of `model` on a `family` account
/// (the family as the catalog names it); `None` for a family the gateway
/// does not know.
pub fn tool_call_ids(family: &str, model: &str) -> Option<ToolCallIds> {
    family
        .parse::<ProviderFamily>()
        .ok()
        .map(|family| ToolWire::of(family, model).call_ids())
}

/// Whether `model` on `family` certainly reads images, so an automatic offer
/// may set its chat capability to take them (D-036). No listing says so;
/// every Claude model reads images (on Anthropic's API, Bedrock and Azure AI
/// Foundry), as does every Gemini chat model. Others are left for an admin.
pub fn takes_images(family: ProviderFamily, model: &str) -> bool {
    match family {
        // Agent Platform names Google's models with or without `google/`,
        // and partner Claude models `anthropic/claude-…`.
        ProviderFamily::Gemini => {
            let model = model.strip_prefix("google/").unwrap_or(model);
            (model.starts_with("gemini-") && !model.contains("embedding"))
                || model.starts_with("anthropic/claude-")
        }
        ProviderFamily::AzureAiFoundry => model.starts_with("claude-"),
        _ => takes_tools(family, model),
    }
}

/// Whether `model` on `family` certainly takes function tools, so an
/// automatic offer may set its chat capability to take them (D-032). No
/// provider's model listing says which models take tools; every Claude
/// model does, on Anthropic's API and on Bedrock's Converse (including
/// Bedrock's inference profiles, `us.anthropic.claude-…`). Others are left
/// for an admin to set.
pub fn takes_tools(family: ProviderFamily, model: &str) -> bool {
    match family {
        ProviderFamily::Anthropic => model.starts_with("claude-"),
        ProviderFamily::Bedrock => model
            .split('.')
            .collect::<Vec<_>>()
            .windows(2)
            .any(|pair| pair[0] == "anthropic" && pair[1].starts_with("claude-")),
        _ => false,
    }
}

/// The most reasoning tokens a capability may reserve beyond its cap.
pub const MAX_REASONING_ALLOWANCE_TOKENS: u32 = 1_000_000;

fn is_zero(value: &u32) -> bool {
    *value == 0
}

impl CapabilityManifest {
    pub fn operation(&self) -> &str {
        &self.operation
    }
    pub fn limits(&self) -> (u64, u32, u32, &str, u64, &str) {
        (
            self.max_input_bytes,
            self.max_output_tokens,
            self.max_tokens_per_byte,
            &self.tokenizer,
            self.reservation_ttl_seconds,
            &self.chat_input_count_mode,
        )
    }
}

#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct PriceManifest {
    pub deployment: String,
    pub operation: String,
    pub input_minor_per_token: i64,
    pub output_minor_per_token: i64,
    pub cached_input_minor_per_token: i64,
    pub reasoning_minor_per_token: i64,
    pub other_minor_per_token: i64,
    pub currency: String,
    pub source: String,
    pub source_version: String,
    pub confidence: String,
    /// Per-image prices of an `image_generation` deployment (D-037), one for
    /// each size and quality its capability lists; empty where it is priced
    /// by tokens. Refused on any other operation; omitted from the manifest
    /// when empty, so releases without it keep their digest.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub image_prices: Vec<ImagePrice>,
    /// An audio input token's price (D-038), on chat and transcription:
    /// audio tokens a provider reports apart from text are charged at it.
    /// Zero, the default, charges them at the input price. Omitted from the
    /// manifest when zero, as are the three below, so releases without them
    /// keep their digest.
    #[serde(default, skip_serializing_if = "is_zero_price")]
    pub audio_input_minor_per_token: i64,
    /// An audio output token's price (D-038), on speech; zero charges audio
    /// output tokens at the output price.
    #[serde(default, skip_serializing_if = "is_zero_price")]
    pub audio_output_minor_per_token: i64,
    /// What one second of audio in costs (D-038), on transcription priced by
    /// duration (Whisper).
    #[serde(default, skip_serializing_if = "is_zero_price")]
    pub minor_per_second: i64,
    /// What one character of text costs (D-038), on speech priced by
    /// characters (`tts-1`).
    #[serde(default, skip_serializing_if = "is_zero_price")]
    pub minor_per_character: i64,
}

fn is_zero_price(value: &i64) -> bool {
    *value == 0
}

impl PriceManifest {
    /// Whether the price has a unit other than tokens (D-037, D-038): per
    /// image, second or character. Price overrides replace token prices
    /// only, so none applies to such a price; nor do price sync and
    /// adoption, which compare token prices.
    pub fn priced_by_unit(&self) -> bool {
        !self.image_prices.is_empty() || self.minor_per_second > 0 || self.minor_per_character > 0
    }
}
#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct RouteManifest {
    pub alias: String,
    pub operation: String,
    pub deployment: String,
    /// This deployment's share of its priority's traffic (D-023), relative to
    /// the other deployments the alias routes the operation to at the same
    /// priority. Omitted from the manifest when 1, the default, so releases
    /// stored before weighted routes keep their digest.
    #[serde(
        default = "default_route_number",
        skip_serializing_if = "is_default_route_number"
    )]
    pub weight: u32,
    /// Lower is preferred: a request goes to the lowest priority that has a
    /// healthy deployment. Omitted when 1, the default.
    #[serde(
        default = "default_route_number",
        skip_serializing_if = "is_default_route_number"
    )]
    pub priority: u32,
}

/// The largest weight a route's deployment may have.
pub const MAX_ROUTE_WEIGHT: u32 = 1000;
/// The largest (least preferred) priority a route's deployment may have.
pub const MAX_ROUTE_PRIORITY: u32 = 10;
/// The most deployments one alias may route one operation to.
pub const MAX_ROUTE_DEPLOYMENTS: usize = 8;

fn default_route_number() -> u32 {
    1
}

fn is_default_route_number(value: &u32) -> bool {
    *value == 1
}

impl RouteManifest {
    /// A route of `alias` and `operation` to one deployment, at weight and
    /// priority 1.
    pub fn new(
        alias: impl Into<String>,
        operation: impl Into<String>,
        deployment: impl Into<String>,
    ) -> Self {
        Self {
            alias: alias.into(),
            operation: operation.into(),
            deployment: deployment.into(),
            weight: 1,
            priority: 1,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CatalogDigest(pub [u8; 32]);

#[derive(Debug, Error)]
pub enum CatalogError {
    #[error("catalog manifest is too large or has too many entries")]
    Bounds,
    /// A name or text that is blank or too long; the text says which.
    #[error("{0}")]
    InvalidString(String),
    #[error("unknown provider family `{0}`; use one of: {1}")]
    UnknownProviderFamily(String, String),
    #[error("unknown catalog operation `{0}`; use one of: {1}")]
    UnknownOperation(String, String),
    /// An operation its deployment's provider family cannot serve; the
    /// text says which.
    #[error("{0}")]
    UnsupportedOperation(String),
    /// An entry that breaks a catalog rule; the text says which entry,
    /// which rule and what to change.
    #[error("{0}")]
    InvalidGraph(String),
    /// A `chat_stream` entry that says something its `chat` entry does not.
    /// Streaming takes the chat route (D-020), so the two must agree.
    #[error(
        "`chat_stream` is no longer a separate operation: streamed requests use the `chat` route, price and limits, but {0} declares a different `chat_stream` {1}; remove the `chat_stream` entry or make it match"
    )]
    StreamingDiffers(String, &'static str),
    /// A route whose deployments cannot serve one alias as one contract
    /// (D-023); the text says which alias and why.
    #[error("{0}")]
    Route(String),
    /// A deployment its account cannot call as declared; the text says which
    /// deployment and what to change.
    #[error("{0}")]
    Deployment(String),
    #[error("catalog JSON is invalid")]
    InvalidJson(#[from] serde_json::Error),
}

impl CatalogManifest {
    pub fn parse(bytes: &[u8]) -> Result<(Self, CatalogDigest), CatalogError> {
        if bytes.len() > MAX_MANIFEST_BYTES {
            return Err(CatalogError::Bounds);
        }
        let mut manifest: Self = serde_json::from_slice(bytes)?;
        manifest.fold_streaming()?;
        manifest.validate()?;
        let digest = manifest.digest()?;
        Ok((manifest, digest))
    }

    /// Folds every `chat_stream` entry into `chat` (D-020), for a manifest
    /// written before streaming became a mode of chat. An entry matching its
    /// `chat` counterpart is dropped; one without a counterpart becomes the
    /// `chat` entry; one that differs is refused, since the release would
    /// otherwise route or price streamed requests differently from what it
    /// says. Stored releases are never folded: they keep their digest.
    pub fn fold_streaming(&mut self) -> Result<(), CatalogError> {
        self.fold(true)
    }

    /// [`Self::fold_streaming`] for a stored release a new one is planned
    /// from (an automatic offer): a `chat_stream` entry that differs from its
    /// `chat` one is dropped, and chat wins, as the console does, so the next
    /// release has no `chat_stream` and is never refused for an old one.
    pub fn fold_streaming_into_chat(&mut self) {
        self.fold(false)
            .expect("folding without refusing a difference cannot fail");
    }

    fn fold(&mut self, strict: bool) -> Result<(), CatalogError> {
        const CHAT: &str = "chat";
        const STREAM: &str = "chat_stream";
        // Compared as JSON with the operation renamed, so every field counts,
        // including ones added later.
        fn as_chat<T: serde::Serialize>(value: &T) -> Result<serde_json::Value, CatalogError> {
            let mut value = serde_json::to_value(value)?;
            value["operation"] = CHAT.into();
            Ok(value)
        }
        for deployment in &mut self.deployments {
            let chat = deployment
                .capabilities
                .iter()
                .find(|capability| capability.operation == CHAT)
                .map(as_chat)
                .transpose()?;
            let mut kept = Vec::with_capacity(deployment.capabilities.len());
            for mut capability in std::mem::take(&mut deployment.capabilities) {
                if capability.operation == STREAM {
                    match &chat {
                        Some(chat) if as_chat(&capability)? == *chat => continue,
                        Some(_) if !strict => continue,
                        Some(_) => {
                            return Err(CatalogError::StreamingDiffers(
                                format!("deployment `{}`", deployment.name),
                                "capability",
                            ));
                        }
                        None => capability.operation = CHAT.to_owned(),
                    }
                }
                kept.push(capability);
            }
            deployment.capabilities = kept;
        }
        let chat_prices = self
            .prices
            .iter()
            .filter(|price| price.operation == CHAT)
            .map(|price| Ok((price.deployment.clone(), as_chat(price)?)))
            .collect::<Result<std::collections::HashMap<_, _>, CatalogError>>()?;
        let mut prices = Vec::with_capacity(self.prices.len());
        for mut price in std::mem::take(&mut self.prices) {
            if price.operation == STREAM {
                match chat_prices.get(&price.deployment) {
                    Some(chat) if as_chat(&price)? == *chat => continue,
                    Some(_) if !strict => continue,
                    Some(_) => {
                        return Err(CatalogError::StreamingDiffers(
                            format!("deployment `{}`", price.deployment),
                            "price",
                        ));
                    }
                    None => price.operation = CHAT.to_owned(),
                }
            }
            prices.push(price);
        }
        self.prices = prices;
        // An alias's chat routes, each as JSON with its operation, so a
        // `chat_stream` entry folds only into an identical one.
        let mut chat_routes: std::collections::HashMap<String, Vec<serde_json::Value>> =
            std::collections::HashMap::new();
        for route in self.routes.iter().filter(|route| route.operation == CHAT) {
            chat_routes
                .entry(route.alias.clone())
                .or_default()
                .push(as_chat(route)?);
        }
        let mut routes = Vec::with_capacity(self.routes.len());
        for mut route in std::mem::take(&mut self.routes) {
            if route.operation == STREAM {
                match chat_routes.get(&route.alias) {
                    Some(chat) if chat.contains(&as_chat(&route)?) => continue,
                    Some(_) if !strict => continue,
                    Some(_) => {
                        return Err(CatalogError::StreamingDiffers(
                            format!("alias `{}`", route.alias),
                            "route",
                        ));
                    }
                    None => route.operation = CHAT.to_owned(),
                }
            }
            routes.push(route);
        }
        self.routes = routes;
        Ok(())
    }

    pub fn digest(&self) -> Result<CatalogDigest, CatalogError> {
        self.validate()?;
        let canonical = canonical_json(self).map_err(CatalogError::InvalidJson)?;
        Ok(CatalogDigest(Sha256::digest(canonical).into()))
    }

    pub fn validate(&self) -> Result<(), CatalogError> {
        if self.providers.len() > MAX_MANIFEST_ITEMS
            || self.deployments.len() > MAX_MANIFEST_ITEMS
            || self.prices.len() > MAX_MANIFEST_ITEMS
            || self.routes.len() > MAX_MANIFEST_ITEMS
            || self.mcp_servers.len() > MAX_MANIFEST_ITEMS
        {
            return Err(CatalogError::Bounds);
        }
        valid_string(&self.release.version, 128, "`release.version`")?;
        let mut providers = std::collections::HashMap::new();
        for provider in &self.providers {
            valid_string(
                &provider.adapter_instance_key,
                128,
                "a provider's `adapter_instance_key`",
            )?;
            let family = ProviderFamily::from_str(&provider.family)?;
            if providers
                .insert(provider.adapter_instance_key.clone(), family)
                .is_some()
            {
                return Err(CatalogError::InvalidGraph(format!(
                    "provider `{}` is declared more than once; list each `adapter_instance_key` once in `providers`",
                    provider.adapter_instance_key
                )));
            }
        }
        let mut deployments = std::collections::HashMap::new();
        for deployment in &self.deployments {
            valid_string(&deployment.name, 255, "a deployment's `name`")?;
            valid_string(
                &deployment.model,
                255,
                &format!("deployment `{}`'s `model`", deployment.name),
            )?;
            if let Some(location) = &deployment.location {
                valid_string(
                    location,
                    255,
                    &format!("deployment `{}`'s `location`", deployment.name),
                )?;
            }
            let family = providers.get(&deployment.adapter_instance_key).ok_or_else(|| {
                CatalogError::InvalidGraph(format!(
                    "deployment `{}` uses adapter instance key `{}`, which no entry in `providers` declares; add that provider or use a declared key",
                    deployment.name, deployment.adapter_instance_key
                ))
            })?;
            let mut capabilities = std::collections::HashSet::new();
            for capability in &deployment.capabilities {
                let operation = CatalogOperation::from_str(capability.operation())?;
                if !family.supports(operation) {
                    return Err(unsupported(
                        &format!("deployment `{}` declares", deployment.name),
                        *family,
                        operation,
                    ));
                }
                let at = capability_ref(deployment, capability);
                let (input, output, tokens_per_byte, tokenizer, reservation_ttl, count_mode) =
                    capability.limits();
                for (field, value) in [
                    ("max_input_bytes", input),
                    ("max_output_tokens", u64::from(output)),
                    ("max_tokens_per_byte", u64::from(tokens_per_byte)),
                ] {
                    if value == 0 {
                        return Err(CatalogError::InvalidGraph(format!(
                            "{at} sets `{field}` to 0; it must be greater than 0"
                        )));
                    }
                }
                if reservation_ttl == 0 || reservation_ttl > 86_400 {
                    return Err(CatalogError::InvalidGraph(format!(
                        "{at} sets `reservation_ttl_seconds` to {reservation_ttl}; it must be from 1 to 86400 (one day)"
                    )));
                }
                valid_string(tokenizer, 128, &format!("{at}'s `tokenizer`"))?;
                if tokenizer != "configured" {
                    return Err(CatalogError::InvalidGraph(format!(
                        "{at} sets `tokenizer` to `{tokenizer}`; the only tokenizer is `configured`"
                    )));
                }
                let count_mode = ChatInputCountMode::from_str(count_mode)
                    .map_err(|error| CatalogError::InvalidGraph(format!("{at}: {error}")))?;
                // `ProviderApiExact` on a family without a provider-side
                // counting endpoint would fail every request at runtime.
                // `Unsupported` works for every family: accounting reserves
                // against the catalog-configured bytes-per-token upper bound
                // (the same mechanism embeddings use) and settles against the
                // provider's reported usage. See
                // `AccountingService::count_chat_input_tokens`.
                if count_mode == ChatInputCountMode::ProviderApiExact
                    && !family.counts_chat_input_exactly()
                {
                    return Err(CatalogError::InvalidGraph(format!(
                        "{at} sets `chat_input_count_mode` to `provider_api_exact`, but the {} adapter cannot count input tokens exactly (only anthropic and gemini can); use `unsupported`",
                        family.as_str()
                    )));
                }
                if capability.reasoning_allowance_tokens > MAX_REASONING_ALLOWANCE_TOKENS {
                    return Err(CatalogError::InvalidGraph(format!(
                        "{at} sets `reasoning_allowance_tokens` to {}; at most {MAX_REASONING_ALLOWANCE_TOKENS}",
                        capability.reasoning_allowance_tokens
                    )));
                }
                // Tools are a chat feature (D-032), and a realtime session's
                // (D-039).
                if capability.tools
                    && !matches!(
                        operation,
                        CatalogOperation::Chat
                            | CatalogOperation::ChatStream
                            | CatalogOperation::ChatBatch
                            | CatalogOperation::Realtime
                    )
                {
                    return Err(CatalogError::InvalidGraph(format!(
                        "{at} sets `tools`, but only `chat`, `chat_batch` and `realtime` capabilities take function tools; remove `tools`"
                    )));
                }
                // Only chat generates reasoning: embeddings reserve no
                // output, and image generation (D-037), transcription,
                // speech (D-038) and realtime responses (D-039) none.
                if capability.reasoning_allowance_tokens > 0
                    && !matches!(
                        operation,
                        CatalogOperation::Chat
                            | CatalogOperation::ChatStream
                            | CatalogOperation::ChatBatch
                    )
                {
                    return Err(CatalogError::InvalidGraph(format!(
                        "{at} sets `reasoning_allowance_tokens`, but only `chat` and `chat_batch` capabilities reserve reasoning; remove it or set it to 0"
                    )));
                }
                validate_image_options(&at, operation, capability)?;
                validate_audio_input(&at, *family, deployment, operation, capability)?;
                validate_aws_speech(*family, deployment, operation)?;
                // Realtime limits belong to realtime capabilities (D-039).
                if let Some(limits) = &capability.realtime {
                    if operation != CatalogOperation::Realtime {
                        return Err(CatalogError::InvalidGraph(format!(
                            "{at} sets `realtime` limits, but only a `realtime` capability has them; remove `realtime`"
                        )));
                    }
                    if !limits.is_valid() {
                        return Err(CatalogError::InvalidGraph(format!(
                            "{at} sets `realtime.max_session_seconds` to {} and `realtime.max_input_tokens` to {}; session seconds are from 1 to {} and input tokens from 1 to {}",
                            limits.max_session_seconds,
                            limits.max_input_tokens,
                            RealtimeLimits::MAX_SESSION_SECONDS,
                            RealtimeLimits::MAX_INPUT_TOKENS
                        )));
                    }
                }
                // Images, structured output and reasoning efforts are chat
                // features (D-036, D-040, D-041).
                let chat_only = [
                    ("images", capability.images),
                    ("structured_output", capability.structured_output),
                    (
                        "reasoning_efforts",
                        !capability.reasoning_efforts.is_empty(),
                    ),
                ];
                if !matches!(
                    operation,
                    CatalogOperation::Chat
                        | CatalogOperation::ChatStream
                        | CatalogOperation::ChatBatch
                ) && let Some((field, _)) = chat_only.iter().find(|(_, set)| *set)
                {
                    return Err(CatalogError::InvalidGraph(format!(
                        "{at} sets `{field}`, but only `chat` and `chat_batch` capabilities take it; remove `{field}`"
                    )));
                }
                // Each effort at most once (D-041).
                let mut efforts = std::collections::HashSet::new();
                if let Some(effort) = capability
                    .reasoning_efforts
                    .iter()
                    .find(|effort| !efforts.insert(**effort))
                {
                    return Err(CatalogError::InvalidGraph(format!(
                        "{at} lists reasoning effort `{}` more than once in `reasoning_efforts`; list each level once",
                        effort.as_str()
                    )));
                }
                if !capabilities.insert(capability.operation()) {
                    return Err(CatalogError::InvalidGraph(format!(
                        "deployment `{}` declares the `{}` capability more than once; declare each operation once",
                        deployment.name,
                        capability.operation()
                    )));
                }
            }
            if *family == ProviderFamily::Gemini {
                validate_agent_platform_deployment(deployment)?;
            }
            if deployments
                .insert(deployment.name.clone(), *family)
                .is_some()
            {
                return Err(CatalogError::InvalidGraph(format!(
                    "deployment `{}` is declared more than once; give each deployment its own name",
                    deployment.name
                )));
            }
        }
        let mut price_keys = std::collections::HashSet::new();
        for price in &self.prices {
            let at = price_ref(price);
            let unknown_deployment = || {
                CatalogError::InvalidGraph(format!(
                    "the {at} names a deployment that `deployments` does not declare; add the deployment or fix the name"
                ))
            };
            let family = deployments
                .get(&price.deployment)
                .ok_or_else(unknown_deployment)?;
            let operation = CatalogOperation::from_str(&price.operation)?;
            if !price_keys.insert((price.deployment.clone(), price.operation.clone())) {
                return Err(CatalogError::InvalidGraph(format!(
                    "the {at} is declared more than once; give each deployment one price per operation"
                )));
            }
            let deployment_manifest = self
                .deployments
                .iter()
                .find(|d| d.name == price.deployment)
                .ok_or_else(unknown_deployment)?;
            if !family.supports(operation) {
                return Err(unsupported(&format!("the {at} prices"), *family, operation));
            }
            if family.prices_unreported_usage(price) {
                return Err(CatalogError::InvalidGraph(format!(
                    "the {at} sets `reasoning_minor_per_token`, but the {} adapter reports reasoning as output tokens, never apart; set it to 0 (output tokens are charged at `output_minor_per_token`)",
                    family.as_str()
                )));
            }
            let Some(capability) = deployment_manifest
                .capabilities
                .iter()
                .find(|capability| capability.operation() == price.operation)
            else {
                return Err(CatalogError::InvalidGraph(format!(
                    "the {at} has no capability to price: deployment `{}` declares no `{}` capability; add the capability or remove the price",
                    price.deployment, price.operation
                )));
            };
            if let Some((field, value)) = [
                ("input_minor_per_token", price.input_minor_per_token),
                ("output_minor_per_token", price.output_minor_per_token),
                (
                    "cached_input_minor_per_token",
                    price.cached_input_minor_per_token,
                ),
                ("reasoning_minor_per_token", price.reasoning_minor_per_token),
                ("other_minor_per_token", price.other_minor_per_token),
            ]
            .into_iter()
            .find(|(_, value)| *value < 0)
            {
                return Err(CatalogError::InvalidGraph(format!(
                    "the {at} sets `{field}` to {value}; a price cannot be negative"
                )));
            }
            validate_image_prices(&at, operation, capability, price)?;
            validate_audio_prices(&at, operation, price)?;
            Currency::new(price.currency.clone()).map_err(|_| {
                CatalogError::InvalidGraph(format!(
                    "the {at} has currency `{}`; a currency is a three-letter uppercase ISO 4217 code such as `USD`",
                    price.currency
                ))
            })?;
            if !matches!(price.confidence.as_str(), "known" | "conservative") {
                return Err(CatalogError::InvalidGraph(format!(
                    "the {at} has confidence `{}`; use `known` or `conservative`",
                    price.confidence
                )));
            }
            for (value, field) in [
                (&price.source, "source"),
                (&price.source_version, "source_version"),
                (&price.confidence, "confidence"),
            ] {
                valid_string(value, 128, &format!("the {at}'s `{field}`"))?;
            }
        }
        let mut route_keys = std::collections::HashSet::new();
        // Each alias and operation's deployments, in manifest order.
        let mut groups: std::collections::BTreeMap<(&str, &str), Vec<&RouteManifest>> =
            std::collections::BTreeMap::new();
        for route in &self.routes {
            valid_string(&route.alias, 128, "a route's `alias`")?;
            let unknown_deployment = || {
                CatalogError::InvalidGraph(format!(
                    "alias `{}` routes `{}` to deployment `{}`, which `deployments` does not declare; add the deployment or fix the name",
                    route.alias, route.operation, route.deployment
                ))
            };
            let family = deployments
                .get(&route.deployment)
                .ok_or_else(unknown_deployment)?;
            let operation = CatalogOperation::from_str(&route.operation)?;
            let deployment_manifest = self
                .deployments
                .iter()
                .find(|d| d.name == route.deployment)
                .ok_or_else(unknown_deployment)?;
            if !deployment_manifest
                .capabilities
                .iter()
                .any(|capability| capability.operation() == route.operation)
            {
                return Err(CatalogError::InvalidGraph(format!(
                    "alias `{}` routes `{}` to deployment `{}`, which declares no `{}` capability; add the capability or route to another deployment",
                    route.alias, route.operation, route.deployment, route.operation
                )));
            }
            if !route_keys.insert((
                route.alias.clone(),
                route.operation.clone(),
                route.deployment.clone(),
            )) {
                return Err(CatalogError::InvalidGraph(format!(
                    "alias `{}` routes `{}` to deployment `{}` more than once; list each deployment of a route once",
                    route.alias, route.operation, route.deployment
                )));
            }
            if !family.supports(operation) {
                return Err(unsupported(
                    &format!(
                        "alias `{}` routes to deployment `{}`",
                        route.alias, route.deployment
                    ),
                    *family,
                    operation,
                ));
            }
            if !self.prices.iter().any(|price| {
                price.deployment == route.deployment && price.operation == route.operation
            }) {
                return Err(CatalogError::InvalidGraph(format!(
                    "alias `{}` routes `{}` to deployment `{}`, which has no `{}` price; add a price for deployment `{}` and operation `{}`",
                    route.alias,
                    route.operation,
                    route.deployment,
                    route.operation,
                    route.deployment,
                    route.operation
                )));
            }
            if !(1..=MAX_ROUTE_WEIGHT).contains(&route.weight) {
                return Err(CatalogError::Route(format!(
                    "alias `{}` gives deployment `{}` weight {}; a weight is from 1 to {MAX_ROUTE_WEIGHT}",
                    route.alias, route.deployment, route.weight
                )));
            }
            if !(1..=MAX_ROUTE_PRIORITY).contains(&route.priority) {
                return Err(CatalogError::Route(format!(
                    "alias `{}` gives deployment `{}` priority {}; a priority is from 1 to {MAX_ROUTE_PRIORITY}",
                    route.alias, route.deployment, route.priority
                )));
            }
            groups
                .entry((route.alias.as_str(), route.operation.as_str()))
                .or_default()
                .push(route);
        }
        for ((alias, operation), group) in groups {
            if group.len() > MAX_ROUTE_DEPLOYMENTS {
                return Err(CatalogError::Route(format!(
                    "alias `{alias}` routes {operation} to {} deployments; at most {MAX_ROUTE_DEPLOYMENTS}",
                    group.len()
                )));
            }
            // Budgets never convert currencies (§6), so a route with no
            // single currency would have no highest price to reserve.
            let mut currencies = group.iter().filter_map(|route| {
                self.prices
                    .iter()
                    .find(|price| {
                        price.deployment == route.deployment && price.operation == route.operation
                    })
                    .map(|price| price.currency.as_str())
            });
            let first = currencies.next();
            if currencies.any(|currency| Some(currency) != first) {
                return Err(CatalogError::Route(format!(
                    "alias `{alias}` routes {operation} to deployments priced in different currencies; every deployment of a route is priced in one currency"
                )));
            }
        }
        let provider_keys: std::collections::HashSet<&str> = self
            .providers
            .iter()
            .map(|provider| provider.adapter_instance_key.as_str())
            .collect();
        crate::domain::mcp::validate_servers(&self.mcp_servers, &provider_keys)?;
        Ok(())
    }
}

/// How a message names a deployment's capability.
fn capability_ref(deployment: &DeploymentManifest, capability: &CapabilityManifest) -> String {
    format!(
        "deployment `{}` capability `{}`",
        deployment.name, capability.operation
    )
}

/// How a message names a price.
fn price_ref(price: &PriceManifest) -> String {
    format!(
        "price for deployment `{}` operation `{}`",
        price.deployment, price.operation
    )
}

/// How a message names an image size and quality.
fn image_option_ref(size: &str, quality: &str) -> String {
    format!("size `{size}` quality `{quality}`")
}

/// An `image_generation` capability's sizes and qualities (D-037): at least
/// one, each listed once, with any output token bound in range; no other
/// operation has them. Image generation reserves no reasoning (checked with
/// the other operations that reserve none) and takes no tools or images in
/// its request. `at` names the capability.
fn validate_image_options(
    at: &str,
    operation: CatalogOperation,
    capability: &CapabilityManifest,
) -> Result<(), CatalogError> {
    if operation != CatalogOperation::ImageGeneration {
        return if capability.image_options.is_empty() {
            Ok(())
        } else {
            Err(CatalogError::InvalidGraph(format!(
                "{at} lists `image_options`, but only an `image_generation` capability has them; remove `image_options`"
            )))
        };
    }
    let options = &capability.image_options;
    if options.is_empty() {
        return Err(CatalogError::InvalidGraph(format!(
            "{at} lists no `image_options`; list at least one size and quality the deployment generates"
        )));
    }
    if options.len() > MAX_IMAGE_OPTIONS {
        return Err(CatalogError::InvalidGraph(format!(
            "{at} lists {} `image_options`; at most {MAX_IMAGE_OPTIONS}",
            options.len()
        )));
    }
    let mut seen = std::collections::HashSet::new();
    for option in options {
        valid_string(&option.size, 32, &format!("{at}'s image option `size`"))?;
        valid_string(
            &option.quality,
            32,
            &format!("{at}'s image option `quality`"),
        )?;
        let which = image_option_ref(&option.size, &option.quality);
        if let Some(tokens) = option
            .output_tokens
            .filter(|tokens| *tokens == 0 || *tokens > MAX_IMAGE_OUTPUT_TOKENS)
        {
            return Err(CatalogError::InvalidGraph(format!(
                "{at} image option {which} sets `output_tokens` to {tokens}; it must be from 1 to {MAX_IMAGE_OUTPUT_TOKENS}, or left out where images are not priced by tokens"
            )));
        }
        if !seen.insert((option.size.as_str(), option.quality.as_str())) {
            return Err(CatalogError::InvalidGraph(format!(
                "{at} lists image option {which} more than once; list each size and quality once"
            )));
        }
    }
    Ok(())
}

/// An `image_generation` price (D-037) is in one of two modes. Per image:
/// one positive price for each size and quality the capability lists, and
/// no other; output tokens, if the price charges them, need each option's
/// bound. By tokens (no per-image prices): every option bounds its output
/// tokens and the price charges output. Other operations have no per-image
/// prices. Input token prices are allowed in both modes. `at` names the
/// price.
fn validate_image_prices(
    at: &str,
    operation: CatalogOperation,
    capability: &CapabilityManifest,
    price: &PriceManifest,
) -> Result<(), CatalogError> {
    if operation != CatalogOperation::ImageGeneration {
        return if price.image_prices.is_empty() {
            Ok(())
        } else {
            Err(CatalogError::InvalidGraph(format!(
                "the {at} lists `image_prices`, but only an `image_generation` price has them; remove `image_prices`"
            )))
        };
    }
    let options = &capability.image_options;
    // The first option without an output token bound, if any.
    let unbounded = options
        .iter()
        .find(|option| option.output_tokens.is_none())
        .map(|option| image_option_ref(&option.size, &option.quality));
    if price.image_prices.is_empty() {
        if price.output_minor_per_token <= 0 {
            return Err(CatalogError::InvalidGraph(format!(
                "the {at} lists no `image_prices` and sets `output_minor_per_token` to 0; price images either per image (`image_prices`, one for each image option) or by output tokens (`output_minor_per_token` above 0)"
            )));
        }
        if let Some(which) = unbounded {
            return Err(CatalogError::InvalidGraph(format!(
                "the {at} prices images by output tokens (no `image_prices`), so every image option of deployment `{}` needs `output_tokens`, but {which} has none; add `output_tokens` to every option, or list `image_prices` instead",
                price.deployment
            )));
        }
        return Ok(());
    }
    let mut priced = std::collections::HashSet::new();
    for image in &price.image_prices {
        let which = image_option_ref(&image.size, &image.quality);
        if image.minor_per_image <= 0 {
            return Err(CatalogError::InvalidGraph(format!(
                "the {at} prices {which} at {}; a per-image price must be greater than 0",
                image.minor_per_image
            )));
        }
        if !options
            .iter()
            .any(|option| option.is(&image.size, &image.quality))
        {
            return Err(CatalogError::InvalidGraph(format!(
                "the {at} prices {which}, which the capability's `image_options` do not list; price only the listed options, or add this one to `image_options`"
            )));
        }
        if !priced.insert((image.size.as_str(), image.quality.as_str())) {
            return Err(CatalogError::InvalidGraph(format!(
                "the {at} prices {which} more than once; list each size and quality once in `image_prices`"
            )));
        }
    }
    if let Some(option) = options
        .iter()
        .find(|option| !priced.contains(&(option.size.as_str(), option.quality.as_str())))
    {
        return Err(CatalogError::InvalidGraph(format!(
            "the {at} has no per-image price for {}, which the capability's `image_options` list; give every image option a price in `image_prices`",
            image_option_ref(&option.size, &option.quality)
        )));
    }
    if price.output_minor_per_token > 0
        && let Some(which) = unbounded
    {
        return Err(CatalogError::InvalidGraph(format!(
            "the {at} lists `image_prices` and also charges `output_minor_per_token`; output tokens on top of per-image prices need `output_tokens` on every image option of deployment `{}`, but {which} has none; set `output_minor_per_token` to 0, or add `output_tokens` to every option",
            price.deployment
        )));
    }
    Ok(())
}

/// A Bedrock deployment of an Amazon speech model serves only its one
/// operation, and Bedrock's transcription and speech only those models
/// (D-038): the adapter calls Polly and Transcribe for them alone.
fn validate_aws_speech(
    family: ProviderFamily,
    deployment: &DeploymentManifest,
    operation: CatalogOperation,
) -> Result<(), CatalogError> {
    if family != ProviderFamily::Bedrock {
        return Ok(());
    }
    let speech = super::aws_audio::AwsSpeechModel::of(&deployment.model);
    let audio = matches!(
        operation,
        CatalogOperation::Transcription | CatalogOperation::Speech
    );
    match speech {
        Some(model) if model.operation() == operation => Ok(()),
        None if !audio => Ok(()),
        Some(model) => Err(CatalogError::InvalidGraph(format!(
            "deployment `{}` is {} (`{}`), which serves only `{}`; it cannot declare `{}`",
            deployment.name,
            model.display_name(),
            deployment.model,
            model.operation().as_str(),
            operation.as_str()
        ))),
        None => Err(CatalogError::InvalidGraph(format!(
            "deployment `{}` declares `{}`, but on bedrock only Amazon Transcribe (`{}`) transcribes and Amazon Polly (`{}<engine>`) speaks, and `{}` is neither; remove the capability or name one of those models",
            deployment.name,
            operation.as_str(),
            super::aws_audio::TRANSCRIBE_MODEL,
            super::aws_audio::POLLY_PREFIX,
            deployment.model
        ))),
    }
}

/// Whether a capability may take audio in chat (D-038): a chat capability,
/// on a family whose chat API hears audio. Anthropic's does not, nor do
/// Gemini partner models and endpoints (their APIs are not Gemini's); their
/// adapters refuse audio rather than drop it. Bedrock's Converse takes audio
/// blocks only for the models known to hear them ([`takes_audio_input`]:
/// Nova 2 Omni), and its batch jobs carry none
/// ([`crate::provider::bedrock::validate_batch_line`] refuses every audio
/// line), so a Bedrock batch capability takes no audio. OpenAI-style batch
/// lines are sent as they are, and Gemini's batch lines go through its
/// `generateContent` body, which carries audio. `at` names the capability.
fn validate_audio_input(
    at: &str,
    family: ProviderFamily,
    deployment: &DeploymentManifest,
    operation: CatalogOperation,
    capability: &CapabilityManifest,
) -> Result<(), CatalogError> {
    if !capability.audio_input {
        return Ok(());
    }
    let chat = matches!(
        operation,
        CatalogOperation::Chat | CatalogOperation::ChatStream | CatalogOperation::ChatBatch
    );
    if !chat {
        return Err(CatalogError::InvalidGraph(format!(
            "{at} sets `audio_input`, but only `chat` and `chat_batch` capabilities take audio in messages; remove `audio_input`"
        )));
    }
    let refusal = match family {
        ProviderFamily::Anthropic => Some("the anthropic API takes no audio".to_owned()),
        ProviderFamily::Bedrock if operation == CatalogOperation::ChatBatch => {
            Some("Bedrock batch jobs carry no audio".to_owned())
        }
        ProviderFamily::Bedrock if !takes_audio_input(family, &deployment.model) => Some(format!(
            "on bedrock only Amazon Nova 2 Omni hears audio, and `{}` is not it",
            deployment.model
        )),
        ProviderFamily::Gemini if ToolWire::of(family, &deployment.model) != ToolWire::Gemini => {
            Some(format!(
                "`{}` is a Model Garden partner model or endpoint, whose API the gateway sends no audio",
                deployment.model
            ))
        }
        _ => None,
    };
    match refusal {
        Some(reason) => Err(CatalogError::InvalidGraph(format!(
            "{at} sets `audio_input`, but {reason}; remove `audio_input`"
        ))),
        None => Ok(()),
    }
}

/// The audio price dimensions (D-038), each on the operations it bills:
/// audio input tokens on chat and transcription, audio output tokens and
/// characters on speech, seconds on transcription. A transcription is
/// priced by the second or by tokens in; speech by the character or by
/// tokens out. `at` names the price.
fn validate_audio_prices(
    at: &str,
    operation: CatalogOperation,
    price: &PriceManifest,
) -> Result<(), CatalogError> {
    let chat = matches!(
        operation,
        CatalogOperation::Chat | CatalogOperation::ChatStream | CatalogOperation::ChatBatch
    );
    let transcription = operation == CatalogOperation::Transcription;
    let speech = operation == CatalogOperation::Speech;
    // A realtime response hears and speaks audio, at its own rates (D-039).
    let realtime = operation == CatalogOperation::Realtime;
    // Each dimension, whether this operation bills it, and the operations
    // that do.
    let dimensions = [
        (
            "audio_input_minor_per_token",
            price.audio_input_minor_per_token,
            chat || transcription || realtime,
            "`chat`, `chat_batch`, `transcription` and `realtime`",
        ),
        (
            "audio_output_minor_per_token",
            price.audio_output_minor_per_token,
            speech || realtime,
            "`speech` and `realtime`",
        ),
        (
            "minor_per_second",
            price.minor_per_second,
            transcription,
            "`transcription`",
        ),
        (
            "minor_per_character",
            price.minor_per_character,
            speech,
            "`speech`",
        ),
    ];
    for (field, value, billed, operations) in dimensions {
        if value < 0 {
            return Err(CatalogError::InvalidGraph(format!(
                "the {at} sets `{field}` to {value}; a price cannot be negative"
            )));
        }
        if value != 0 && !billed {
            return Err(CatalogError::InvalidGraph(format!(
                "the {at} sets `{field}`, which only {operations} prices charge; set it to 0"
            )));
        }
    }
    let priced = match operation {
        CatalogOperation::Transcription => {
            price.minor_per_second > 0
                || price.input_minor_per_token > 0
                || price.audio_input_minor_per_token > 0
        }
        CatalogOperation::Speech => {
            price.minor_per_character > 0
                || price.output_minor_per_token > 0
                || price.audio_output_minor_per_token > 0
        }
        // A realtime session is priced by tokens, in and out (D-039).
        CatalogOperation::Realtime => {
            (price.input_minor_per_token > 0 || price.audio_input_minor_per_token > 0)
                && (price.output_minor_per_token > 0 || price.audio_output_minor_per_token > 0)
        }
        _ => true,
    };
    if priced {
        return Ok(());
    }
    let how = match operation {
        CatalogOperation::Transcription => {
            "a transcription price charges by the second (`minor_per_second`) or by input tokens (`input_minor_per_token` or `audio_input_minor_per_token`); set one above 0"
        }
        CatalogOperation::Speech => {
            "a speech price charges by the character (`minor_per_character`) or by output tokens (`output_minor_per_token` or `audio_output_minor_per_token`); set one above 0"
        }
        _ => {
            "a realtime price charges both input tokens (`input_minor_per_token` or `audio_input_minor_per_token`) and output tokens (`output_minor_per_token` or `audio_output_minor_per_token`); set one of each above 0"
        }
    };
    Err(CatalogError::InvalidGraph(format!(
        "the {at} charges nothing for what it bills: {how}"
    )))
}

/// Whether `model` names a speech to text or text to speech model (D-038):
/// OpenAI's `whisper-*`, `tts-*`, `*-transcribe` and `*-tts`, Gemini's
/// `*-tts` models, and Amazon Polly and Transcribe on a Bedrock connection
/// (`polly.*`, `transcribe.*`). None answers chat, so auto-offer never
/// offers them as chat; nor does it offer them for transcription or
/// speech, whose prices (per second, per character) no listing gives.
pub fn is_audio_model(model: &str) -> bool {
    let model = model.to_ascii_lowercase();
    model.starts_with("whisper")
        || model.starts_with("tts-")
        || model.contains("-tts")
        || model.contains("transcribe")
        || model.starts_with(super::aws_audio::POLLY_PREFIX)
}

/// Whether `model` names a realtime model (D-039): OpenAI's
/// `gpt-realtime*` and `gpt-4o*-realtime-preview*`, Gemini Live's
/// (`gemini-*-live*`, `gemini-live-*`, `*-native-audio*`) and Amazon Nova
/// Sonic. None answers chat completions, so auto-offer never offers them as
/// chat; an offer for one on a family that opens realtime sessions is a
/// `realtime` route.
pub fn is_realtime_model(model: &str) -> bool {
    let lower = model.to_ascii_lowercase();
    lower.contains("realtime")
        || (lower.contains("gemini") && (lower.contains("-live") || lower.contains("native-audio")))
        || (lower.contains("nova") && lower.contains("sonic"))
}

/// Whether `model` on `family` certainly hears audio in chat, so an
/// automatic offer may set its chat capability to take it (D-038). OpenAI's
/// audio models (`gpt-4o-audio-preview`, `gpt-4o-mini-audio-preview`,
/// `gpt-audio`), Gemini's chat models and Amazon Nova 2 Omni on Bedrock
/// (`*nova-2-omni*`, the Converse audio block's documented model) do;
/// nothing else is assumed.
pub fn takes_audio_input(family: ProviderFamily, model: &str) -> bool {
    let lower = model.to_ascii_lowercase();
    match family {
        ProviderFamily::OpenAi | ProviderFamily::AzureOpenAi => {
            (lower.starts_with("gpt-") && lower.contains("audio"))
                && !lower.contains("realtime")
                && !is_audio_model(&lower)
        }
        ProviderFamily::Gemini => {
            let lower = lower.strip_prefix("google/").unwrap_or(&lower);
            lower.starts_with("gemini-")
                && !lower.contains("embedding")
                && !lower.contains("live")
                && !is_image_model(lower)
                && !is_audio_model(lower)
                && ToolWire::of(family, model) == ToolWire::Gemini
        }
        ProviderFamily::Bedrock => lower.contains("nova-2-omni"),
        _ => false,
    }
}

/// A Gemini deployment of a partner model or an endpoint
/// (`docs/custom-deployments-design.md`): the publisher must be one the
/// gateway calls, the deployment may only chat (neither embeddings nor batch
/// jobs reach these models), and an exact input count needs a wire API with a
/// free count (Anthropic's; an endpoint's is not relied on). Whether the
/// account is on Agent Platform is the account's credential, which a release
/// does not carry: the adapter refuses the call on a Gemini API key.
fn validate_agent_platform_deployment(deployment: &DeploymentManifest) -> Result<(), CatalogError> {
    use crate::domain::agent_platform::AgentPlatformModel;
    let name = &deployment.name;
    let counts_exactly = match AgentPlatformModel::parse(&deployment.model) {
        Some(AgentPlatformModel::Google(_)) => return Ok(()),
        // Gemini API identifiers outside Agent Platform's shapes are left
        // to the provider, as before.
        None if !deployment.model.contains('/') => return Ok(()),
        None => {
            return Err(CatalogError::Deployment(format!(
                "deployment `{name}` names `{}`, which is neither a Google model, `<publisher>/<model>` nor `endpoints/<id>`",
                deployment.model
            )));
        }
        Some(AgentPlatformModel::Partner {
            publisher: "google",
            ..
        }) => {
            return Err(CatalogError::Deployment(format!(
                "deployment `{name}` names `{}`; name a Google model without `google/`",
                deployment.model
            )));
        }
        Some(AgentPlatformModel::Partner {
            publisher,
            wire_api: None,
            ..
        }) => {
            return Err(CatalogError::Deployment(format!(
                "deployment `{name}`: the gateway does not call Model Garden models of publisher `{publisher}`; it calls Google's own models (named without a publisher) and those of anthropic, mistralai, xai, meta, deepseek-ai, qwen and openai"
            )));
        }
        Some(AgentPlatformModel::Partner {
            wire_api: Some(wire_api),
            ..
        }) => wire_api.counts_input_exactly(),
        Some(AgentPlatformModel::Endpoint(_)) => false,
    };
    for capability in &deployment.capabilities {
        if capability.operation() != CatalogOperation::Chat.as_str() {
            return Err(CatalogError::Deployment(format!(
                "deployment `{name}` declares `{}`; a Model Garden partner model or an endpoint serves only `chat`",
                capability.operation()
            )));
        }
        let (_, _, _, _, _, count_mode) = capability.limits();
        if !counts_exactly && count_mode == ChatInputCountMode::ProviderApiExact.as_str() {
            return Err(CatalogError::Deployment(format!(
                "deployment `{name}` declares `chat_input_count_mode: provider_api_exact`, but `{}` has no free token count; use `unsupported`",
                deployment.model
            )));
        }
    }
    Ok(())
}

/// Canonical JSON used for the release digest. Object keys are sorted at every
/// level, while arrays retain their manifest order (the manifest validator
/// rejects duplicate graph identities).
fn canonical_json<T: serde::Serialize>(value: &T) -> Result<Vec<u8>, serde_json::Error> {
    fn sort(value: serde_json::Value) -> serde_json::Value {
        match value {
            serde_json::Value::Object(map) => {
                let mut sorted = serde_json::Map::new();
                let mut entries: Vec<_> = map.into_iter().collect();
                entries.sort_by(|a, b| a.0.cmp(&b.0));
                for (key, value) in entries {
                    sorted.insert(key, sort(value));
                }
                serde_json::Value::Object(sorted)
            }
            serde_json::Value::Array(values) => {
                serde_json::Value::Array(values.into_iter().map(sort).collect())
            }
            other => other,
        }
    }
    serde_json::to_vec(&sort(serde_json::to_value(value)?))
}

/// The refusal of `operation` where `what` names it, on a deployment of
/// `family`, which cannot serve it.
fn unsupported(what: &str, family: ProviderFamily, operation: CatalogOperation) -> CatalogError {
    let served: Vec<&str> = CatalogOperation::ALL
        .into_iter()
        .filter(|operation| {
            *operation != CatalogOperation::ChatStream && family.supports(*operation)
        })
        .map(CatalogOperation::as_str)
        .collect();
    CatalogError::UnsupportedOperation(format!(
        "{what} `{}`, but the {} adapter cannot serve it; it serves {}",
        operation.as_str(),
        family.as_str(),
        served.join(", ")
    ))
}

/// `value`, the manifest's `what`, is not blank and at most `max` bytes.
fn valid_string(value: &str, max: usize, what: &str) -> Result<(), CatalogError> {
    if value.trim().is_empty() || value.len() > max {
        Err(CatalogError::InvalidString(format!(
            "{what} must not be blank and must be at most {max} bytes"
        )))
    } else {
        Ok(())
    }
}

impl fmt::Display for CatalogDigest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        for byte in self.0 {
            write!(formatter, "{byte:02x}")?;
        }
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub struct CatalogOrganization(pub OrganizationId);

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest() -> CatalogManifest {
        serde_json::from_value(serde_json::json!({
            "release":{"version":"1"},
            "providers":[{"adapter_instance_key":"openai-main","family":"openai"}],
        "deployments":[{"name":"chat","model":"gpt","location":null,"adapter_instance_key":"openai-main","capabilities":[{"operation":"chat","max_input_bytes":131072,"max_output_tokens":4096,"max_tokens_per_byte":1,"tokenizer":"configured","reservation_ttl_seconds":300,"chat_input_count_mode":"unsupported"}]}],
            "prices":[{"deployment":"chat","operation":"chat","input_minor_per_token":1,"output_minor_per_token":1,"cached_input_minor_per_token":1,"reasoning_minor_per_token":0,"other_minor_per_token":0,"currency":"USD","source":"operator","source_version":"1","confidence":"known"}],
            "routes":[{"alias":"chat-public","operation":"chat","deployment":"chat"}]
        })).unwrap()
    }

    #[test]
    fn listed_values_round_trip_through_their_names() {
        for family in ProviderFamily::ALL {
            assert_eq!(ProviderFamily::from_str(family.as_str()).unwrap(), family);
        }
        for operation in CatalogOperation::ALL {
            assert_eq!(
                CatalogOperation::from_str(operation.as_str()).unwrap(),
                operation
            );
        }
    }

    #[test]
    fn manifest_digest_is_deterministic_and_graph_is_strict() {
        let bytes = serde_json::to_vec(&manifest()).unwrap();
        let (_, first) = CatalogManifest::parse(&bytes).unwrap();
        let (_, second) = CatalogManifest::parse(&bytes).unwrap();
        assert_eq!(first, second);
    }

    fn single_route(
        family: ProviderFamily,
        operation: CatalogOperation,
        count_mode: ChatInputCountMode,
    ) -> serde_json::Value {
        let mut value = serde_json::to_value(manifest()).unwrap();
        value["providers"][0]["family"] = family.as_str().into();
        value["deployments"][0]["capabilities"][0]["operation"] = operation.as_str().into();
        value["deployments"][0]["capabilities"][0]["chat_input_count_mode"] =
            count_mode.as_str().into();
        value["prices"][0]["operation"] = operation.as_str().into();
        value["prices"][0]["cached_input_minor_per_token"] = 0.into();
        value["routes"][0]["operation"] = operation.as_str().into();
        if operation == CatalogOperation::ImageGeneration {
            value["deployments"][0]["capabilities"][0]["image_options"] = serde_json::json!([{"size": "1024x1024", "quality": "high", "output_tokens": 4160}]);
        }
        // A Bedrock connection transcribes and speaks with Amazon's speech
        // models alone (D-038).
        if family == ProviderFamily::Bedrock {
            match operation {
                CatalogOperation::Transcription => {
                    value["deployments"][0]["model"] = "transcribe.standard".into();
                }
                CatalogOperation::Speech => {
                    value["deployments"][0]["model"] = "polly.neural".into();
                }
                _ => {}
            }
        }
        value
    }

    fn parse(value: &serde_json::Value) -> Result<(), CatalogError> {
        CatalogManifest::parse(&serde_json::to_vec(value).unwrap()).map(|_| ())
    }

    /// `manifest()` with a `chat_stream` capability, price and route beside
    /// its `chat` ones, as manifests were written before D-020.
    fn with_streaming() -> serde_json::Value {
        let mut value = serde_json::to_value(manifest()).unwrap();
        let mut capability = value["deployments"][0]["capabilities"][0].clone();
        capability["operation"] = "chat_stream".into();
        value["deployments"][0]["capabilities"]
            .as_array_mut()
            .unwrap()
            .push(capability);
        let mut price = value["prices"][0].clone();
        price["operation"] = "chat_stream".into();
        value["prices"].as_array_mut().unwrap().push(price);
        let mut route = value["routes"][0].clone();
        route["operation"] = "chat_stream".into();
        value["routes"].as_array_mut().unwrap().push(route);
        value
    }

    #[test]
    fn a_matching_chat_stream_entry_folds_into_chat() {
        let (folded, digest) =
            CatalogManifest::parse(&serde_json::to_vec(&with_streaming()).unwrap()).unwrap();
        assert_eq!(folded.deployments[0].capabilities.len(), 1);
        assert_eq!(folded.prices.len(), 1);
        assert_eq!(folded.routes.len(), 1);
        assert!(folded.routes.iter().all(|route| route.operation == "chat"));
        // The same release as one written without it.
        let plain = CatalogManifest::parse(&serde_json::to_vec(&manifest()).unwrap()).unwrap();
        assert_eq!(digest, plain.1);
    }

    #[test]
    fn a_lone_chat_stream_entry_becomes_chat() {
        let streaming = single_route(
            ProviderFamily::OpenAi,
            CatalogOperation::ChatStream,
            ChatInputCountMode::Unsupported,
        );
        let (folded, _) = CatalogManifest::parse(&serde_json::to_vec(&streaming).unwrap()).unwrap();
        assert_eq!(folded.deployments[0].capabilities[0].operation, "chat");
        assert_eq!(folded.prices[0].operation, "chat");
        assert_eq!(folded.routes[0].operation, "chat");
    }

    #[test]
    fn a_stored_release_folds_with_chat_winning() {
        let mut value = with_streaming();
        value["prices"][1]["input_minor_per_token"] = 2.into();
        let mut stored: CatalogManifest = serde_json::from_value(value).unwrap();
        stored.fold_streaming_into_chat();
        assert_eq!(stored.prices.len(), 1);
        assert_eq!(stored.prices[0].operation, "chat");
        assert_eq!(stored.prices[0].input_minor_per_token, 1);
        assert_eq!(stored.routes.len(), 1);
        assert!(stored.validate().is_ok());
    }

    #[test]
    fn a_chat_stream_entry_that_differs_from_chat_is_refused() {
        let mut price = with_streaming();
        price["prices"][1]["input_minor_per_token"] = 2.into();
        assert!(matches!(
            parse(&price),
            Err(CatalogError::StreamingDiffers(_, "price"))
        ));
        let mut capability = with_streaming();
        capability["deployments"][0]["capabilities"][1]["max_output_tokens"] = 8.into();
        assert!(matches!(
            parse(&capability),
            Err(CatalogError::StreamingDiffers(_, "capability"))
        ));
        let mut route = with_streaming();
        let mut other = route["deployments"][0].clone();
        other["name"] = "other".into();
        route["deployments"].as_array_mut().unwrap().push(other);
        let mut other_price = route["prices"][0].clone();
        other_price["deployment"] = "other".into();
        route["prices"].as_array_mut().unwrap().push(other_price);
        route["routes"][1]["deployment"] = "other".into();
        let error = parse(&route).unwrap_err();
        assert!(matches!(error, CatalogError::StreamingDiffers(_, "route")));
        assert!(error.to_string().contains("alias `chat-public`"));
    }

    #[test]
    fn a_reasoning_allowance_is_chat_only_bounded_and_absent_when_zero() {
        // Zero is omitted, so releases written before the field keep their
        // digest.
        let plain = serde_json::to_value(manifest()).unwrap();
        assert!(
            plain["deployments"][0]["capabilities"][0]
                .get("reasoning_allowance_tokens")
                .is_none()
        );
        let mut explicit = plain.clone();
        explicit["deployments"][0]["capabilities"][0]["reasoning_allowance_tokens"] = 0.into();
        let digest = |value: &serde_json::Value| {
            CatalogManifest::parse(&serde_json::to_vec(value).unwrap())
                .unwrap()
                .1
        };
        assert_eq!(digest(&plain), digest(&explicit));

        let mut chat = plain.clone();
        chat["deployments"][0]["capabilities"][0]["reasoning_allowance_tokens"] = 4096.into();
        assert!(parse(&chat).is_ok());
        assert_ne!(digest(&plain), digest(&chat));
        chat["deployments"][0]["capabilities"][0]["reasoning_allowance_tokens"] =
            (MAX_REASONING_ALLOWANCE_TOKENS + 1).into();
        assert!(matches!(parse(&chat), Err(CatalogError::InvalidGraph(_))));

        let mut embeddings = single_route(
            ProviderFamily::OpenAi,
            CatalogOperation::Embeddings,
            ChatInputCountMode::Unsupported,
        );
        assert!(parse(&embeddings).is_ok());
        embeddings["deployments"][0]["capabilities"][0]["reasoning_allowance_tokens"] = 16.into();
        assert!(matches!(
            parse(&embeddings),
            Err(CatalogError::InvalidGraph(_))
        ));
    }

    #[test]
    fn batch_operations_are_priced_and_routed_apart_where_the_family_runs_batches() {
        assert_eq!(
            CatalogOperation::Chat.batched(),
            Some(CatalogOperation::ChatBatch)
        );
        assert_eq!(
            CatalogOperation::EmbeddingsBatch.unbatched(),
            CatalogOperation::Embeddings
        );
        assert_eq!(CatalogOperation::ChatStream.batched(), None);
        // Native batches where the family has a batch API (D-021); the
        // others' lines run emulated, on their single routes.
        assert!(ProviderFamily::OpenAi.supports(CatalogOperation::ChatBatch));
        assert!(ProviderFamily::OpenAi.supports(CatalogOperation::EmbeddingsBatch));
        assert!(ProviderFamily::AzureOpenAi.supports(CatalogOperation::ChatBatch));
        assert!(ProviderFamily::AzureOpenAi.supports(CatalogOperation::EmbeddingsBatch));
        assert!(ProviderFamily::Anthropic.supports(CatalogOperation::ChatBatch));
        assert!(!ProviderFamily::Anthropic.supports(CatalogOperation::EmbeddingsBatch));
        assert!(ProviderFamily::Bedrock.supports(CatalogOperation::ChatBatch));
        assert!(ProviderFamily::Gemini.supports(CatalogOperation::ChatBatch));
        assert!(!ProviderFamily::Gemini.supports(CatalogOperation::EmbeddingsBatch));
        assert!(ProviderFamily::Bedrock.supports(CatalogOperation::Embeddings));
        assert!(!ProviderFamily::Bedrock.supports(CatalogOperation::EmbeddingsBatch));
        assert!(!ProviderFamily::Anthropic.supports(CatalogOperation::Embeddings));
        assert!(!ProviderFamily::OpenAiCompatible.supports(CatalogOperation::ChatBatch));

        // A batch capability, price and route beside the chat ones.
        let mut value = serde_json::to_value(manifest()).unwrap();
        let mut capability = value["deployments"][0]["capabilities"][0].clone();
        capability["operation"] = "chat_batch".into();
        capability["reservation_ttl_seconds"] = 86_400.into();
        value["deployments"][0]["capabilities"]
            .as_array_mut()
            .unwrap()
            .push(capability);
        let mut price = value["prices"][0].clone();
        price["operation"] = "chat_batch".into();
        value["prices"].as_array_mut().unwrap().push(price);
        let mut route = value["routes"][0].clone();
        route["operation"] = "chat_batch".into();
        value["routes"].as_array_mut().unwrap().push(route);
        let (parsed, _) = CatalogManifest::parse(&serde_json::to_vec(&value).unwrap()).unwrap();
        assert_eq!(parsed.routes.len(), 2);

        // A batch route needs its own batch price: the chat price is not it.
        let mut unpriced = value.clone();
        unpriced["prices"].as_array_mut().unwrap().pop();
        assert!(matches!(
            parse(&unpriced),
            Err(CatalogError::InvalidGraph(_))
        ));

        // Embedding batches reserve no reasoning.
        let mut embeddings = single_route(
            ProviderFamily::OpenAi,
            CatalogOperation::EmbeddingsBatch,
            ChatInputCountMode::Unsupported,
        );
        assert!(parse(&embeddings).is_ok());
        embeddings["deployments"][0]["capabilities"][0]["reasoning_allowance_tokens"] = 16.into();
        assert!(matches!(
            parse(&embeddings),
            Err(CatalogError::InvalidGraph(_))
        ));
    }

    #[test]
    fn gemini_partner_models_and_endpoints_are_validated_by_what_calls_them() {
        let gemini = |model: &str, operation, count_mode| {
            let mut value = single_route(ProviderFamily::Gemini, operation, count_mode);
            value["deployments"][0]["model"] = model.into();
            value
        };
        let deployment = |value: Result<(), CatalogError>| match value {
            Err(CatalogError::Deployment(text)) => Some(text),
            _ => None,
        };
        use CatalogOperation::{Chat, ChatBatch, Embeddings};
        use ChatInputCountMode::{ProviderApiExact, Unsupported};
        // Claude counts for free; Google models are as before.
        for model in [
            "gemini-2.5-flash",
            "anthropic/claude-haiku-4-5",
            "anthropic/claude-haiku-4-5@20251001",
        ] {
            assert!(
                parse(&gemini(model, Chat, ProviderApiExact)).is_ok(),
                "{model}"
            );
        }
        for model in [
            "mistralai/codestral-2",
            "xai/grok-4.7",
            "endpoints/1234567890",
        ] {
            assert!(parse(&gemini(model, Chat, Unsupported)).is_ok(), "{model}");
            let text = deployment(parse(&gemini(model, Chat, ProviderApiExact))).unwrap();
            assert!(text.contains("unsupported"), "{text}");
        }
        assert!(deployment(parse(&gemini("google/gemini-2.5-flash", Chat, Unsupported))).is_some());
        let text = deployment(parse(&gemini("ai21/jamba-1.5", Chat, Unsupported))).unwrap();
        assert!(text.contains("`ai21`"), "{text}");
        let text = deployment(parse(&gemini(
            "anthropic/claude-haiku-4-5",
            Embeddings,
            Unsupported,
        )))
        .unwrap();
        assert!(text.contains("only `chat`"), "{text}");
        assert!(deployment(parse(&gemini("endpoints/12", ChatBatch, Unsupported))).is_some());
        assert!(deployment(parse(&gemini("a/b/c", Chat, Unsupported))).is_some());
        // Another family's model identifiers are not Agent Platform's.
        let mut bedrock = single_route(ProviderFamily::Bedrock, Chat, Unsupported);
        bedrock["deployments"][0]["model"] =
            "arn:aws:bedrock:us-east-2:1:custom-model-deployment/x".into();
        assert!(parse(&bedrock).is_ok());
    }

    #[test]
    fn catalog_accepts_exactly_the_operations_each_family_supports() {
        for family in ProviderFamily::ALL {
            for operation in CatalogOperation::ALL {
                let result = parse(&single_route(
                    family,
                    operation,
                    ChatInputCountMode::Unsupported,
                ));
                let label = format!("{} {}", family.as_str(), operation.as_str());
                if family.supports(operation) {
                    assert!(result.is_ok(), "{label}: {result:?}");
                } else {
                    assert!(
                        matches!(result, Err(CatalogError::UnsupportedOperation(_))),
                        "{label}: {result:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn an_unrouted_unsupported_capability_is_still_rejected() {
        let mut value = single_route(
            ProviderFamily::Anthropic,
            CatalogOperation::Chat,
            ChatInputCountMode::Unsupported,
        );
        let mut embeddings = value["deployments"][0]["capabilities"][0].clone();
        embeddings["operation"] = "embeddings".into();
        value["deployments"][0]["capabilities"]
            .as_array_mut()
            .unwrap()
            .push(embeddings);
        assert!(matches!(
            parse(&value),
            Err(CatalogError::UnsupportedOperation(_))
        ));
    }

    #[test]
    fn exact_input_counting_is_accepted_only_where_the_adapter_counts() {
        for family in ProviderFamily::ALL {
            for operation in [CatalogOperation::Chat, CatalogOperation::ChatStream] {
                let result = parse(&single_route(
                    family,
                    operation,
                    ChatInputCountMode::ProviderApiExact,
                ));
                let label = format!("{} {}", family.as_str(), operation.as_str());
                if family.counts_chat_input_exactly() {
                    assert!(result.is_ok(), "{label}: {result:?}");
                } else {
                    assert!(
                        matches!(result, Err(CatalogError::InvalidGraph(_))),
                        "{label}: {result:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn prices_for_unreported_usage_are_rejected() {
        let dimensions = [
            "cached_input_minor_per_token",
            "reasoning_minor_per_token",
            "other_minor_per_token",
        ];
        for family in ProviderFamily::ALL {
            for dimension in dimensions {
                let mut value = single_route(
                    family,
                    CatalogOperation::Chat,
                    ChatInputCountMode::Unsupported,
                );
                value["prices"][0][dimension] = 1.into();
                let unreported = match family {
                    ProviderFamily::Anthropic | ProviderFamily::Bedrock => {
                        dimension == "reasoning_minor_per_token"
                    }
                    _ => false,
                };
                let result = parse(&value);
                let label = format!("{} {dimension}", family.as_str());
                if unreported {
                    assert!(
                        matches!(result, Err(CatalogError::InvalidGraph(_))),
                        "{label}: {result:?}"
                    );
                } else {
                    assert!(result.is_ok(), "{label}: {result:?}");
                }
            }
        }
    }

    #[test]
    fn an_alias_may_route_an_operation_to_several_deployments_in_one_currency() {
        let mut value = serde_json::to_value(manifest()).unwrap();
        let mut second = value["deployments"][0].clone();
        second["name"] = "chat-b".into();
        value["deployments"].as_array_mut().unwrap().push(second);
        let mut price = value["prices"][0].clone();
        price["deployment"] = "chat-b".into();
        value["prices"].as_array_mut().unwrap().push(price);
        value["routes"]
            .as_array_mut()
            .unwrap()
            .push(serde_json::json!({"alias":"chat-public","operation":"chat","deployment":"chat-b","weight":3,"priority":2}));
        let (parsed, _) = CatalogManifest::parse(&serde_json::to_vec(&value).unwrap()).unwrap();
        assert_eq!(
            parsed
                .routes
                .iter()
                .map(|route| (route.deployment.as_str(), route.weight, route.priority))
                .collect::<Vec<_>>(),
            vec![("chat", 1, 1), ("chat-b", 3, 2)]
        );

        // The same deployment twice is one route listed twice.
        let mut twice = value.clone();
        twice["routes"][1]["deployment"] = "chat".into();
        assert!(matches!(parse(&twice), Err(CatalogError::InvalidGraph(_))));

        for (field, bad) in [
            ("weight", 0),
            ("weight", 1001),
            ("priority", 0),
            ("priority", 11),
        ] {
            let mut out_of_range = value.clone();
            out_of_range["routes"][1][field] = bad.into();
            let error = parse(&out_of_range).unwrap_err();
            assert!(
                matches!(&error, CatalogError::Route(text) if text.contains(field)),
                "{field} {bad}: {error}"
            );
        }

        let mut currencies = value.clone();
        currencies["prices"][1]["currency"] = "EUR".into();
        let error = parse(&currencies).unwrap_err();
        assert!(error.to_string().contains("one currency"), "{error}");

        let mut many = value.clone();
        for index in 0..MAX_ROUTE_DEPLOYMENTS {
            let name = format!("extra-{index}");
            let mut deployment = many["deployments"][0].clone();
            deployment["name"] = name.clone().into();
            many["deployments"].as_array_mut().unwrap().push(deployment);
            let mut price = many["prices"][0].clone();
            price["deployment"] = name.clone().into();
            many["prices"].as_array_mut().unwrap().push(price);
            many["routes"].as_array_mut().unwrap().push(
                serde_json::json!({"alias":"chat-public","operation":"chat","deployment":name}),
            );
        }
        let error = parse(&many).unwrap_err();
        assert!(error.to_string().contains("at most"), "{error}");
    }

    #[test]
    fn a_route_at_the_default_weight_and_priority_keeps_its_digest() {
        let route = RouteManifest::new("chat-public", "chat", "chat");
        assert_eq!(
            serde_json::to_value(&route).unwrap(),
            serde_json::json!({"alias":"chat-public","operation":"chat","deployment":"chat"})
        );
        let mut explicit = serde_json::to_value(manifest()).unwrap();
        explicit["routes"][0]["weight"] = 1.into();
        explicit["routes"][0]["priority"] = 1.into();
        let (_, explicit) =
            CatalogManifest::parse(&serde_json::to_vec(&explicit).unwrap()).unwrap();
        let (_, implicit) =
            CatalogManifest::parse(&serde_json::to_vec(&manifest()).unwrap()).unwrap();
        assert_eq!(explicit, implicit);
    }

    #[test]
    fn checked_manifest_example_is_valid() {
        let bytes = include_bytes!("../../examples/catalog-manifest.json");
        CatalogManifest::parse(bytes).unwrap();
    }

    #[test]
    fn tool_support_is_known_for_claude_and_option_refusals_name_the_provider() {
        use crate::domain::inference::{ChatRequest, ToolChoice};
        assert!(takes_tools(ProviderFamily::Anthropic, "claude-opus-4-1"));
        assert!(takes_tools(
            ProviderFamily::Bedrock,
            "us.anthropic.claude-sonnet-4-5-20250929-v1:0"
        ));
        assert!(takes_tools(
            ProviderFamily::Bedrock,
            "anthropic.claude-3-haiku-20240307-v1:0"
        ));
        assert!(!takes_tools(
            ProviderFamily::Bedrock,
            "amazon.nova-pro-v1:0"
        ));
        assert!(!takes_tools(ProviderFamily::OpenAi, "gpt-4o"));
        // Images (D-036): Claude everywhere it is served, and Gemini's chat
        // models, never its embedding models.
        assert!(takes_images(ProviderFamily::Anthropic, "claude-haiku-4-5"));
        assert!(takes_images(
            ProviderFamily::Bedrock,
            "us.anthropic.claude-sonnet-4-6"
        ));
        assert!(takes_images(
            ProviderFamily::AzureAiFoundry,
            "claude-sonnet-4-6"
        ));
        assert!(takes_images(ProviderFamily::Gemini, "gemini-2.5-flash"));
        assert!(!takes_images(
            ProviderFamily::Gemini,
            "gemini-embedding-001"
        ));
        assert!(takes_images(
            ProviderFamily::Gemini,
            "google/gemini-3-pro-preview"
        ));
        assert!(takes_images(
            ProviderFamily::Gemini,
            "anthropic/claude-sonnet-4-5@20250929"
        ));
        assert!(!takes_images(ProviderFamily::Gemini, "endpoints/123"));
        assert!(!takes_images(ProviderFamily::OpenAi, "gpt-4o"));
        assert!(!takes_images(
            ProviderFamily::Bedrock,
            "amazon.nova-pro-v1:0"
        ));
        let none = ChatRequest {
            tool_choice: Some(ToolChoice::None),
            ..Default::default()
        };
        let serial = ChatRequest {
            parallel_tool_calls: Some(false),
            ..Default::default()
        };
        let refusal = |family, model: &str, request: &ChatRequest| {
            ToolWire::of(family, model).option_refusal(request)
        };
        assert!(refusal(ProviderFamily::Bedrock, "amazon.nova-pro-v1:0", &none).is_some());
        assert!(refusal(ProviderFamily::Bedrock, "amazon.nova-pro-v1:0", &serial).is_some());
        assert!(refusal(ProviderFamily::Gemini, "gemini-2.5-pro", &serial).is_some());
        assert!(refusal(ProviderFamily::Gemini, "gemini-2.5-pro", &none).is_none());
        assert!(refusal(ProviderFamily::Anthropic, "claude-sonnet-4-5", &serial).is_none());
        assert!(refusal(ProviderFamily::OpenAi, "gpt-4o", &none).is_none());
        // A partner model on an Agent Platform account follows its
        // publisher's wire, not Gemini's.
        assert!(
            refusal(
                ProviderFamily::Gemini,
                "anthropic/claude-sonnet-4-5@20250929",
                &serial
            )
            .is_none()
        );
        assert!(
            refusal(
                ProviderFamily::Gemini,
                "mistralai/mistral-medium-3",
                &serial
            )
            .is_none()
        );
        assert_eq!(
            ToolWire::of(
                ProviderFamily::Gemini,
                "anthropic/claude-sonnet-4-5@20250929"
            ),
            ToolWire::Anthropic
        );
        assert_eq!(
            ToolWire::of(ProviderFamily::Gemini, "endpoints/123"),
            ToolWire::Endpoint
        );
        assert!(refusal(ProviderFamily::Gemini, "endpoints/123", &serial).is_none());
    }

    #[test]
    fn tool_call_ids_tell_gemini_from_the_others() {
        assert_eq!(
            tool_call_ids("gemini", "gemini-2.5-pro"),
            Some(ToolCallIds::Gemini)
        );
        assert_eq!(
            tool_call_ids("gemini", "google/gemini-3-pro-preview"),
            Some(ToolCallIds::Gemini)
        );
        assert_eq!(
            tool_call_ids("gemini", "anthropic/claude-sonnet-4-5@20250929"),
            Some(ToolCallIds::Plain)
        );
        assert_eq!(
            tool_call_ids("gemini", "endpoints/123"),
            Some(ToolCallIds::Unknown)
        );
        for (family, model) in [
            ("bedrock", "anthropic.claude-sonnet-4-5-20250929-v1:0"),
            ("anthropic", "claude-sonnet-4-5"),
            ("openai", "gpt-4o"),
            ("azure-openai", "gpt-4o"),
            ("azure-ai-foundry", "claude-opus-4-1"),
        ] {
            assert_eq!(
                tool_call_ids(family, model),
                Some(ToolCallIds::Plain),
                "{family}"
            );
        }
        assert_eq!(tool_call_ids("nope", "m"), None);
    }

    #[test]
    fn tools_are_a_chat_capability_left_out_of_the_digest_when_off() {
        let (_, without) =
            CatalogManifest::parse(&serde_json::to_vec(&manifest()).unwrap()).unwrap();
        let mut value = serde_json::to_value(manifest()).unwrap();
        assert!(
            value["deployments"][0]["capabilities"][0]
                .get("tools")
                .is_none()
        );
        value["deployments"][0]["capabilities"][0]["tools"] = false.into();
        let (_, explicit_off) =
            CatalogManifest::parse(&serde_json::to_vec(&value).unwrap()).unwrap();
        assert_eq!(without, explicit_off);
        value["deployments"][0]["capabilities"][0]["tools"] = true.into();
        assert!(parse(&value).is_ok());
        let mut embeddings = single_route(
            ProviderFamily::OpenAi,
            CatalogOperation::Embeddings,
            ChatInputCountMode::Unsupported,
        );
        embeddings["deployments"][0]["capabilities"][0]["tools"] = true.into();
        assert!(matches!(
            parse(&embeddings),
            Err(CatalogError::InvalidGraph(_))
        ));
    }

    #[test]
    fn images_and_structured_output_are_chat_capabilities_left_out_of_the_digest_when_off() {
        // Images (D-036), structured output (D-040) and reasoning efforts
        // (D-041) alike: off, false or empty, is left out of the digest.
        use serde_json::json;
        for (flag, off, on) in [
            ("images", json!(false), json!(true)),
            ("structured_output", json!(false), json!(true)),
            ("reasoning_efforts", json!([]), json!(["low", "high"])),
        ] {
            let (_, without) =
                CatalogManifest::parse(&serde_json::to_vec(&manifest()).unwrap()).unwrap();
            let mut value = serde_json::to_value(manifest()).unwrap();
            assert!(
                value["deployments"][0]["capabilities"][0]
                    .get(flag)
                    .is_none()
            );
            value["deployments"][0]["capabilities"][0][flag] = off;
            let (_, explicit_off) =
                CatalogManifest::parse(&serde_json::to_vec(&value).unwrap()).unwrap();
            assert_eq!(without, explicit_off, "{flag}");
            value["deployments"][0]["capabilities"][0][flag] = on.clone();
            let (_, with) = CatalogManifest::parse(&serde_json::to_vec(&value).unwrap()).unwrap();
            assert_ne!(without, with, "{flag}");
            let mut embeddings = single_route(
                ProviderFamily::OpenAi,
                CatalogOperation::Embeddings,
                ChatInputCountMode::Unsupported,
            );
            embeddings["deployments"][0]["capabilities"][0][flag] = on;
            assert!(
                matches!(parse(&embeddings), Err(CatalogError::InvalidGraph(_))),
                "{flag}"
            );
        }
    }

    #[test]
    fn reasoning_efforts_are_known_levels_each_listed_once() {
        use serde_json::{Value, json};
        let with = |efforts: Value| {
            let mut value = serde_json::to_value(manifest()).unwrap();
            value["deployments"][0]["capabilities"][0]["reasoning_efforts"] = efforts;
            CatalogManifest::parse(&serde_json::to_vec(&value).unwrap())
        };
        let (manifest, _) = with(json!([
            "none", "minimal", "low", "medium", "high", "xhigh", "max"
        ]))
        .unwrap();
        assert_eq!(
            manifest.deployments[0].capabilities[0].reasoning_efforts,
            crate::domain::inference::ReasoningEffort::ALL
        );
        assert!(with(json!(["low", "low"])).is_err());
        assert!(with(json!(["extreme"])).is_err());
        assert!(with(json!(["LOW"])).is_err());
    }

    #[test]
    fn image_generation_options_and_prices_are_checked_and_absent_elsewhere() {
        use serde_json::json;
        let image = || {
            single_route(
                ProviderFamily::OpenAi,
                CatalogOperation::ImageGeneration,
                ChatInputCountMode::Unsupported,
            )
        };
        // By tokens: every option bounds its output and output is priced.
        assert!(parse(&image()).is_ok());
        let mut unbounded = image();
        unbounded["deployments"][0]["capabilities"][0]["image_options"] =
            json!([{"size": "1024x1024", "quality": "high"}]);
        assert!(matches!(
            parse(&unbounded),
            Err(CatalogError::InvalidGraph(_))
        ));
        let mut free_output = image();
        free_output["prices"][0]["output_minor_per_token"] = 0.into();
        assert!(matches!(
            parse(&free_output),
            Err(CatalogError::InvalidGraph(_))
        ));
        // Per image: exactly one positive price per option.
        let mut per_image = unbounded.clone();
        per_image["prices"][0]["output_minor_per_token"] = 0.into();
        per_image["prices"][0]["image_prices"] =
            json!([{"size": "1024x1024", "quality": "high", "minor_per_image": 4_000_000}]);
        assert!(parse(&per_image).is_ok());
        let mut extra = per_image.clone();
        extra["prices"][0]["image_prices"]
            .as_array_mut()
            .unwrap()
            .push(json!({"size": "512x512", "quality": "high", "minor_per_image": 1}));
        assert!(matches!(parse(&extra), Err(CatalogError::InvalidGraph(_))));
        let mut missing = per_image.clone();
        missing["deployments"][0]["capabilities"][0]["image_options"]
            .as_array_mut()
            .unwrap()
            .push(json!({"size": "512x512", "quality": "high"}));
        assert!(matches!(
            parse(&missing),
            Err(CatalogError::InvalidGraph(_))
        ));
        let mut zero = per_image.clone();
        zero["prices"][0]["image_prices"][0]["minor_per_image"] = 0.into();
        assert!(matches!(parse(&zero), Err(CatalogError::InvalidGraph(_))));
        // Per image with output tokens priced too needs their bounds.
        let mut both = per_image.clone();
        both["prices"][0]["output_minor_per_token"] = 1.into();
        assert!(matches!(parse(&both), Err(CatalogError::InvalidGraph(_))));
        // Options are required, unique and reserve no reasoning.
        let mut none = image();
        none["deployments"][0]["capabilities"][0]["image_options"] = json!([]);
        assert!(matches!(parse(&none), Err(CatalogError::InvalidGraph(_))));
        let mut twice = image();
        let option = twice["deployments"][0]["capabilities"][0]["image_options"][0].clone();
        twice["deployments"][0]["capabilities"][0]["image_options"]
            .as_array_mut()
            .unwrap()
            .push(option);
        assert!(matches!(parse(&twice), Err(CatalogError::InvalidGraph(_))));
        let mut reasoning = image();
        reasoning["deployments"][0]["capabilities"][0]["reasoning_allowance_tokens"] = 8.into();
        assert!(matches!(
            parse(&reasoning),
            Err(CatalogError::InvalidGraph(_))
        ));
        // Neither field on another operation, and chat keeps its digest.
        let mut chat = serde_json::to_value(manifest()).unwrap();
        assert!(
            chat["deployments"][0]["capabilities"][0]
                .get("image_options")
                .is_none()
        );
        assert!(chat["prices"][0].get("image_prices").is_none());
        chat["deployments"][0]["capabilities"][0]["image_options"] =
            json!([{"size": "1024x1024", "quality": "high", "output_tokens": 1}]);
        assert!(matches!(parse(&chat), Err(CatalogError::InvalidGraph(_))));
        let mut chat = serde_json::to_value(manifest()).unwrap();
        chat["prices"][0]["image_prices"] =
            json!([{"size": "1024x1024", "quality": "high", "minor_per_image": 1}]);
        assert!(matches!(parse(&chat), Err(CatalogError::InvalidGraph(_))));
        // Only the families whose adapters generate images.
        for family in ProviderFamily::ALL {
            assert_eq!(
                family.supports(CatalogOperation::ImageGeneration),
                matches!(
                    family,
                    ProviderFamily::OpenAi
                        | ProviderFamily::AzureOpenAi
                        | ProviderFamily::Gemini
                        | ProviderFamily::Bedrock
                ),
                "{}",
                family.as_str()
            );
        }
        assert_eq!(CatalogOperation::ImageGeneration.batched(), None);
        assert!(CatalogOperation::DECLARED.contains(&CatalogOperation::ImageGeneration));
    }

    /// The text of the `InvalidGraph` refusal `value` draws.
    fn refusal(value: &serde_json::Value) -> String {
        match parse(value) {
            Err(CatalogError::InvalidGraph(message)) => message,
            other => panic!("expected an InvalidGraph refusal, got {other:?}"),
        }
    }

    #[test]
    fn unknown_names_and_unsupported_operations_are_named() {
        let message = |manifest: &serde_json::Value| parse(manifest).unwrap_err().to_string();
        let base = || {
            single_route(
                ProviderFamily::OpenAi,
                CatalogOperation::Chat,
                ChatInputCountMode::Unsupported,
            )
        };
        let mut family = base();
        family["providers"][0]["family"] = "openia".into();
        assert!(
            message(&family)
                .starts_with("unknown provider family `openia`; use one of: openai, anthropic, ")
        );
        let mut operation = base();
        operation["deployments"][0]["capabilities"][0]["operation"] = "chatt".into();
        assert!(message(&operation).starts_with("unknown catalog operation `chatt`; use one of: "));
        let mut blank = base();
        blank["release"]["version"] = " ".into();
        assert_eq!(
            message(&blank),
            "`release.version` must not be blank and must be at most 128 bytes"
        );
        let unsupported = single_route(
            ProviderFamily::Anthropic,
            CatalogOperation::ImageGeneration,
            ChatInputCountMode::Unsupported,
        );
        let text = message(&unsupported);
        assert!(
            text.starts_with(
                "deployment `chat` declares `image_generation`, but the anthropic adapter cannot serve it; it serves "
            ),
            "{text}"
        );
        assert!(!text.contains("chat_stream"), "{text}");
    }

    #[test]
    fn a_refused_entry_is_named_with_the_rule_it_breaks() {
        use serde_json::json;
        let image = || {
            single_route(
                ProviderFamily::OpenAi,
                CatalogOperation::ImageGeneration,
                ChatInputCountMode::Unsupported,
            )
        };
        // Per-image prices beside token prices, on options without output
        // token bounds: the output price is what breaks the rule.
        let mut both = image();
        both["deployments"][0]["capabilities"][0]["image_options"] =
            json!([{"size": "1024x1024", "quality": "high"}]);
        both["prices"][0]["image_prices"] =
            json!([{"size": "1024x1024", "quality": "high", "minor_per_image": 4_000_000}]);
        assert_eq!(
            refusal(&both),
            "the price for deployment `chat` operation `image_generation` lists `image_prices` and also charges `output_minor_per_token`; output tokens on top of per-image prices need `output_tokens` on every image option of deployment `chat`, but size `1024x1024` quality `high` has none; set `output_minor_per_token` to 0, or add `output_tokens` to every option"
        );
        // An input token price beside per-image prices is allowed.
        let mut input_only = both.clone();
        input_only["prices"][0]["output_minor_per_token"] = 0.into();
        assert!(parse(&input_only).is_ok());
        // And output tokens too, once every option bounds them.
        let mut bounded = both.clone();
        bounded["deployments"][0]["capabilities"][0]["image_options"][0]["output_tokens"] =
            4160.into();
        assert!(parse(&bounded).is_ok());

        let mut unpriced_option = input_only.clone();
        unpriced_option["deployments"][0]["capabilities"][0]["image_options"]
            .as_array_mut()
            .unwrap()
            .push(json!({"size": "512x512", "quality": "low"}));
        assert!(
            refusal(&unpriced_option)
                .contains("has no per-image price for size `512x512` quality `low`")
        );

        let mut by_tokens = image();
        by_tokens["deployments"][0]["capabilities"][0]["image_options"] =
            json!([{"size": "1024x1024", "quality": "high"}]);
        assert!(refusal(&by_tokens).contains(
            "prices images by output tokens (no `image_prices`), so every image option of deployment `chat` needs `output_tokens`, but size `1024x1024` quality `high` has none"
        ));

        let mut unrouted = serde_json::to_value(manifest()).unwrap();
        unrouted["routes"][0]["deployment"] = "missing".into();
        assert_eq!(
            refusal(&unrouted),
            "alias `chat-public` routes `chat` to deployment `missing`, which `deployments` does not declare; add the deployment or fix the name"
        );

        let mut unpriced = serde_json::to_value(manifest()).unwrap();
        unpriced["prices"] = json!([]);
        assert_eq!(
            refusal(&unpriced),
            "alias `chat-public` routes `chat` to deployment `chat`, which has no `chat` price; add a price for deployment `chat` and operation `chat`"
        );

        let mut twice = serde_json::to_value(manifest()).unwrap();
        let deployment = twice["deployments"][0].clone();
        twice["deployments"]
            .as_array_mut()
            .unwrap()
            .push(deployment);
        assert_eq!(
            refusal(&twice),
            "deployment `chat` is declared more than once; give each deployment its own name"
        );

        let mut unknown_provider = serde_json::to_value(manifest()).unwrap();
        unknown_provider["deployments"][0]["adapter_instance_key"] = "openai-other".into();
        assert!(refusal(&unknown_provider).starts_with(
            "deployment `chat` uses adapter instance key `openai-other`, which no entry in `providers` declares"
        ));

        let exact = single_route(
            ProviderFamily::OpenAi,
            CatalogOperation::Chat,
            ChatInputCountMode::ProviderApiExact,
        );
        assert_eq!(
            refusal(&exact),
            "deployment `chat` capability `chat` sets `chat_input_count_mode` to `provider_api_exact`, but the openai adapter cannot count input tokens exactly (only anthropic and gemini can); use `unsupported`"
        );

        let mut count_mode = serde_json::to_value(manifest()).unwrap();
        count_mode["deployments"][0]["capabilities"][0]["chat_input_count_mode"] = "exact".into();
        assert_eq!(
            refusal(&count_mode),
            "deployment `chat` capability `chat`: `chat_input_count_mode` is `exact`; use `provider_api_exact` or `unsupported`"
        );

        let mut tools = single_route(
            ProviderFamily::OpenAi,
            CatalogOperation::Embeddings,
            ChatInputCountMode::Unsupported,
        );
        tools["deployments"][0]["capabilities"][0]["tools"] = true.into();
        assert!(
            refusal(&tools).starts_with("deployment `chat` capability `embeddings` sets `tools`")
        );

        let mut ttl = serde_json::to_value(manifest()).unwrap();
        ttl["deployments"][0]["capabilities"][0]["reservation_ttl_seconds"] = 0.into();
        assert_eq!(
            refusal(&ttl),
            "deployment `chat` capability `chat` sets `reservation_ttl_seconds` to 0; it must be from 1 to 86400 (one day)"
        );

        let mut currency = serde_json::to_value(manifest()).unwrap();
        currency["prices"][0]["currency"] = "usd".into();
        assert!(
            refusal(&currency)
                .starts_with("the price for deployment `chat` operation `chat` has currency `usd`")
        );

        let mut hears = single_route(
            ProviderFamily::Bedrock,
            CatalogOperation::Chat,
            ChatInputCountMode::Unsupported,
        );
        hears["deployments"][0]["model"] = "amazon.nova-pro-v1:0".into();
        hears["deployments"][0]["capabilities"][0]["audio_input"] = true.into();
        assert_eq!(
            refusal(&hears),
            "deployment `chat` capability `chat` sets `audio_input`, but on bedrock only Amazon Nova 2 Omni hears audio, and `amazon.nova-pro-v1:0` is not it; remove `audio_input`"
        );

        let mut speech = single_route(
            ProviderFamily::OpenAi,
            CatalogOperation::Speech,
            ChatInputCountMode::Unsupported,
        );
        speech["prices"][0]["output_minor_per_token"] = 0.into();
        assert!(refusal(&speech).contains(
            "a speech price charges by the character (`minor_per_character`) or by output tokens"
        ));
    }

    #[test]
    fn image_models_are_recognized_by_name() {
        for model in [
            "gpt-image-1",
            "gpt-image-1-mini",
            "dall-e-3",
            "imagen-4.0-generate-001",
            "models/imagen-3.0-generate-002",
            "gemini-2.5-flash-image",
            "gemini-3-pro-image-preview",
            "amazon.nova-canvas-v1:0",
            "amazon.titan-image-generator-v2:0",
        ] {
            assert!(is_image_model(model), "{model}");
        }
        for model in [
            "gpt-4o",
            "gemini-2.5-flash",
            "amazon.nova-pro-v1:0",
            "amazon.titan-embed-text-v2:0",
            "text-embedding-3-small",
        ] {
            assert!(!is_image_model(model), "{model}");
        }
    }

    #[test]
    fn an_image_request_takes_the_first_option_matching_what_it_names() {
        let option = |size: &str, quality: &str| ImageOption {
            size: size.into(),
            quality: quality.into(),
            output_tokens: None,
        };
        let options = [
            option("1024x1024", "medium"),
            option("1024x1024", "high"),
            option("1536x1024", "high"),
        ];
        let pick = |size, quality| select_image_option(&options, size, quality).cloned();
        assert_eq!(pick(None, None), Some(options[0].clone()));
        assert_eq!(pick(None, Some("high")), Some(options[1].clone()));
        assert_eq!(pick(Some("1536x1024"), None), Some(options[2].clone()));
        assert_eq!(
            pick(Some("1024x1024"), Some("high")),
            Some(options[1].clone())
        );
        assert_eq!(pick(Some("1536x1024"), Some("medium")), None);
        assert_eq!(pick(Some("256x256"), None), None);
        // An aspect ratio takes the first option of that ratio, a size
        // written as one exactly.
        assert_eq!(pick(Some("1:1"), None), Some(options[0].clone()));
        assert_eq!(pick(Some("3:2"), None), Some(options[2].clone()));
        assert_eq!(pick(Some("1:1"), Some("high")), Some(options[1].clone()));
        assert_eq!(pick(Some("16:9"), None), None);
        let ratios = [option("16:9", "1K"), option("1:1", "1K")];
        assert_eq!(
            select_image_option(&ratios, Some("1:1"), None),
            Some(&ratios[1])
        );
        assert_eq!(select_image_option(&ratios, Some("1024x1024"), None), None);
        let prices = [ImagePrice {
            size: "1024x1024".into(),
            quality: "high".into(),
            minor_per_image: 7,
        }];
        assert_eq!(image_price(&prices, "1024x1024", "high"), Some(7));
        assert_eq!(image_price(&prices, "1024x1024", "medium"), None);
    }
}

#[cfg(test)]
mod audio_tests {
    use super::*;

    /// One deployment of `family` and `model` for `operation`, its
    /// capability's audio flag and its price's fields as given.
    fn single(
        family: &str,
        model: &str,
        operation: &str,
        audio_input: bool,
        prices: serde_json::Value,
    ) -> Result<(), CatalogError> {
        let mut price = serde_json::json!({"deployment":"d","operation":operation,
            "input_minor_per_token":0,"output_minor_per_token":0,
            "cached_input_minor_per_token":0,"reasoning_minor_per_token":0,
            "other_minor_per_token":0,"currency":"USD","source":"operator",
            "source_version":"1","confidence":"known"});
        for (key, value) in prices.as_object().unwrap() {
            price[key] = value.clone();
        }
        let value = serde_json::json!({
            "release":{"version":"1"},
            "providers":[{"adapter_instance_key":"k","family":family}],
            "deployments":[{"name":"d","model":model,"location":null,"adapter_instance_key":"k",
                "capabilities":[{"operation":operation,"max_input_bytes":131072,
                    "max_output_tokens":4096,"max_tokens_per_byte":1,"tokenizer":"configured",
                    "reservation_ttl_seconds":300,"chat_input_count_mode":"unsupported",
                    "audio_input":audio_input}]}],
            "prices":[price],
            "routes":[{"alias":"a","operation":operation,"deployment":"d"}]
        });
        CatalogManifest::parse(&serde_json::to_vec(&value).unwrap()).map(|_| ())
    }

    #[test]
    fn audio_operations_belong_to_the_families_that_serve_them() {
        let second = serde_json::json!({"minor_per_second": 100});
        let character = serde_json::json!({"minor_per_character": 2});
        assert!(
            single(
                "openai",
                "whisper-1",
                "transcription",
                false,
                second.clone()
            )
            .is_ok()
        );
        assert!(
            single(
                "azure-openai",
                "whisper",
                "transcription",
                false,
                second.clone()
            )
            .is_ok()
        );
        // Gemini's chat models transcribe, priced by tokens.
        assert!(
            single(
                "gemini",
                "gemini-2.5-flash",
                "transcription",
                false,
                serde_json::json!({"input_minor_per_token": 1, "output_minor_per_token": 2})
            )
            .is_ok()
        );
        assert!(
            single(
                "anthropic",
                "claude",
                "transcription",
                false,
                second.clone()
            )
            .is_err()
        );
        // A Bedrock connection transcribes with Transcribe and speaks with
        // Polly, and those models serve nothing else.
        assert!(
            single(
                "bedrock",
                "transcribe.standard",
                "transcription",
                false,
                second.clone()
            )
            .is_ok()
        );
        assert!(
            single(
                "bedrock",
                "amazon.nova-pro-v1:0",
                "transcription",
                false,
                second.clone()
            )
            .is_err()
        );
        assert!(single("bedrock", "polly.neural", "transcription", false, second).is_err());
        assert!(
            single(
                "bedrock",
                "polly.neural",
                "speech",
                false,
                character.clone()
            )
            .is_ok()
        );
        assert!(
            single(
                "bedrock",
                "polly.neural",
                "chat",
                false,
                serde_json::json!({"input_minor_per_token": 1})
            )
            .is_err()
        );
        assert!(single("openai", "tts-1", "speech", false, character.clone()).is_ok());
        assert!(
            single(
                "gemini",
                "gemini-2.5-flash-preview-tts",
                "speech",
                false,
                character.clone()
            )
            .is_ok()
        );
        assert!(single("bedrock", "x", "speech", false, character.clone()).is_err());
        assert!(single("bedrock", "transcribe.standard", "speech", false, character).is_err());
    }

    #[test]
    fn audio_prices_fit_their_operation() {
        // Unpriced transcription and speech are refused.
        assert!(
            single(
                "openai",
                "whisper-1",
                "transcription",
                false,
                serde_json::json!({})
            )
            .is_err()
        );
        assert!(single("openai", "tts-1", "speech", false, serde_json::json!({})).is_err());
        // Per second only on transcription, per character only on speech.
        assert!(
            single(
                "openai",
                "tts-1",
                "speech",
                false,
                serde_json::json!({"minor_per_second": 1})
            )
            .is_err()
        );
        assert!(
            single(
                "openai",
                "whisper-1",
                "transcription",
                false,
                serde_json::json!({"minor_per_character": 1})
            )
            .is_err()
        );
        assert!(
            single(
                "openai",
                "gpt",
                "chat",
                false,
                serde_json::json!({"input_minor_per_token": 1, "minor_per_second": 1})
            )
            .is_err()
        );
        // Audio tokens: in on chat and transcription, out on speech.
        assert!(
            single(
                "openai",
                "gpt-4o-transcribe",
                "transcription",
                false,
                serde_json::json!({"audio_input_minor_per_token": 6})
            )
            .is_ok()
        );
        assert!(
            single(
                "openai",
                "gpt-4o-mini-tts",
                "speech",
                false,
                serde_json::json!({"audio_output_minor_per_token": 50})
            )
            .is_ok()
        );
        assert!(
            single(
                "openai",
                "gpt-4o-mini-tts",
                "speech",
                false,
                serde_json::json!({"output_minor_per_token": 1, "audio_input_minor_per_token": 1})
            )
            .is_err()
        );
        assert!(
            single(
                "openai",
                "gpt",
                "chat",
                false,
                serde_json::json!({"input_minor_per_token": 1, "audio_output_minor_per_token": 1})
            )
            .is_err()
        );
        assert!(
            single(
                "openai",
                "gpt",
                "chat",
                false,
                serde_json::json!({"input_minor_per_token": 1, "audio_input_minor_per_token": -1})
            )
            .is_err()
        );
    }

    #[test]
    fn audio_in_chat_is_refused_where_no_adapter_hears_it() {
        let price = serde_json::json!({"input_minor_per_token": 1});
        assert!(
            single(
                "openai",
                "gpt-4o-audio-preview",
                "chat",
                true,
                price.clone()
            )
            .is_ok()
        );
        assert!(single("gemini", "gemini-2.5-flash", "chat", true, price.clone()).is_ok());
        assert!(single("anthropic", "claude", "chat", true, price.clone()).is_err());
        // Converse takes audio blocks (Nova 2 Omni); Amazon's speech models
        // are not chat models at all.
        assert!(
            single(
                "bedrock",
                "amazon.nova-2-omni-v1:0",
                "chat",
                true,
                price.clone()
            )
            .is_ok()
        );
        assert!(single("bedrock", "polly.neural", "chat", true, price.clone()).is_err());
        // Bedrock's batch jobs carry no audio, Nova 2 Omni's included; Gemini's
        // and OpenAI's do.
        assert!(
            single(
                "bedrock",
                "amazon.nova-2-omni-v1:0",
                "chat_batch",
                true,
                price.clone()
            )
            .is_err()
        );
        assert!(
            single(
                "gemini",
                "gemini-2.5-flash",
                "chat_batch",
                true,
                price.clone()
            )
            .is_ok()
        );
        assert!(
            single(
                "openai",
                "gpt-4o-audio-preview",
                "chat_batch",
                true,
                price.clone()
            )
            .is_ok()
        );
        // A Bedrock model not known to hear audio may not take it.
        assert!(single("bedrock", "anthropic.claude", "chat", true, price.clone()).is_err());
        assert!(
            single(
                "bedrock",
                "amazon.nova-pro-v1:0",
                "chat",
                true,
                price.clone()
            )
            .is_err()
        );
        assert!(
            single(
                "openai",
                "whisper-1",
                "transcription",
                true,
                serde_json::json!({"minor_per_second": 1})
            )
            .is_err()
        );
    }

    #[test]
    fn audio_models_and_listeners_are_named_by_their_models() {
        for model in [
            "whisper-1",
            "tts-1-hd",
            "gpt-4o-mini-tts",
            "gpt-4o-transcribe",
            "gemini-2.5-flash-preview-tts",
        ] {
            assert!(is_audio_model(model), "{model}");
        }
        assert!(!is_audio_model("gpt-4o"));
        assert!(takes_audio_input(
            ProviderFamily::OpenAi,
            "gpt-4o-audio-preview"
        ));
        assert!(takes_audio_input(
            ProviderFamily::OpenAi,
            "gpt-4o-mini-audio-preview"
        ));
        assert!(!takes_audio_input(
            ProviderFamily::OpenAi,
            "gpt-4o-realtime-audio"
        ));
        assert!(!takes_audio_input(ProviderFamily::OpenAi, "gpt-4o"));
        assert!(takes_audio_input(
            ProviderFamily::Gemini,
            "gemini-2.5-flash"
        ));
        assert!(!takes_audio_input(
            ProviderFamily::Gemini,
            "gemini-2.5-flash-preview-tts"
        ));
        assert!(!takes_audio_input(
            ProviderFamily::Gemini,
            "text-embedding-005"
        ));
        assert!(!takes_audio_input(
            ProviderFamily::Anthropic,
            "claude-sonnet"
        ));
        assert!(takes_audio_input(
            ProviderFamily::Bedrock,
            "us.amazon.nova-2-omni-v1:0"
        ));
        assert!(!takes_audio_input(
            ProviderFamily::Bedrock,
            "amazon.nova-2-lite-v1:0"
        ));
        assert!(is_audio_model("polly.neural"));
        assert!(is_audio_model("transcribe.standard"));
    }

    #[test]
    fn unset_audio_fields_leave_the_digest_as_it_was() {
        let value = serde_json::json!({"operation":"chat","max_input_bytes":1,
            "max_output_tokens":1,"max_tokens_per_byte":1,"tokenizer":"configured",
            "reservation_ttl_seconds":1,"chat_input_count_mode":"unsupported"});
        let capability: CapabilityManifest = serde_json::from_value(value).unwrap();
        let written = serde_json::to_value(&capability).unwrap();
        assert!(written.get("audio_input").is_none());
    }

    /// A one-deployment manifest of `operation` on `family`, its capability
    /// changed by `capability` and its price by `prices`.
    fn realtime(
        family: &str,
        operation: &str,
        capability: serde_json::Value,
        prices: serde_json::Value,
    ) -> Result<(), CatalogError> {
        let mut value = serde_json::json!({
            "release":{"version":"1"},
            "providers":[{"adapter_instance_key":"k","family":family}],
            "deployments":[{"name":"d","model":"gpt-realtime","location":null,
                "adapter_instance_key":"k",
                "capabilities":[{"operation":operation,"max_input_bytes":131072,
                    "max_output_tokens":4096,"max_tokens_per_byte":1,"tokenizer":"configured",
                    "reservation_ttl_seconds":300,"chat_input_count_mode":"unsupported"}]}],
            "prices":[{"deployment":"d","operation":operation,
                "input_minor_per_token":1,"output_minor_per_token":2,
                "cached_input_minor_per_token":0,"reasoning_minor_per_token":0,
                "other_minor_per_token":0,"currency":"USD","source":"operator",
                "source_version":"1","confidence":"known"}],
            "routes":[{"alias":"a","operation":operation,"deployment":"d"}]
        });
        for (key, field) in capability.as_object().unwrap() {
            value["deployments"][0]["capabilities"][0][key] = field.clone();
        }
        for (key, field) in prices.as_object().unwrap() {
            value["prices"][0][key] = field.clone();
        }
        CatalogManifest::parse(&serde_json::to_vec(&value).unwrap()).map(|_| ())
    }

    #[test]
    fn realtime_belongs_to_the_families_that_open_it_with_its_own_limits() {
        let none = serde_json::json!({});
        let audio = serde_json::json!({"audio_input_minor_per_token": 10,
                                       "audio_output_minor_per_token": 20});
        let limits = serde_json::json!({"realtime":
            {"max_session_seconds": 600, "max_input_tokens": 32768}});
        assert!(realtime("openai", "realtime", none.clone(), audio.clone()).is_ok());
        assert!(realtime("azure-openai", "realtime", limits.clone(), audio.clone()).is_ok());
        assert!(
            realtime(
                "openai",
                "realtime",
                serde_json::json!({"tools": true}),
                none.clone()
            )
            .is_ok()
        );
        // Gemini Live and Nova Sonic, translated (D-039).
        assert!(realtime("gemini", "realtime", none.clone(), audio.clone()).is_ok());
        assert!(realtime("bedrock", "realtime", limits.clone(), audio.clone()).is_ok());
        for family in ["anthropic", "azure-ai-foundry", "openai-compatible"] {
            assert!(
                realtime(family, "realtime", none.clone(), none.clone()).is_err(),
                "{family}"
            );
        }
        // Limits only on realtime, and within their range.
        assert!(realtime("openai", "chat", limits, none.clone()).is_err());
        for (seconds, tokens) in [(0, 100), (3601, 100), (60, 0), (60, 2_000_001)] {
            let limits = serde_json::json!({"realtime":
                {"max_session_seconds": seconds, "max_input_tokens": tokens}});
            assert!(realtime("openai", "realtime", limits, none.clone()).is_err());
        }
        // No reasoning allowance; priced both ways; audio prices are
        // realtime's as well as chat's and speech's.
        assert!(
            realtime(
                "openai",
                "realtime",
                serde_json::json!({"reasoning_allowance_tokens": 100}),
                none.clone()
            )
            .is_err()
        );
        assert!(
            realtime(
                "openai",
                "realtime",
                none.clone(),
                serde_json::json!({"input_minor_per_token": 0, "audio_input_minor_per_token": 0})
            )
            .is_err()
        );
        assert!(
            realtime(
                "openai",
                "realtime",
                none.clone(),
                serde_json::json!({"output_minor_per_token": 0, "audio_output_minor_per_token": 0})
            )
            .is_err()
        );
        assert!(
            realtime(
                "openai",
                "realtime",
                none.clone(),
                serde_json::json!({"input_minor_per_token": 0, "output_minor_per_token": 0,
                               "audio_input_minor_per_token": 3,
                               "audio_output_minor_per_token": 4})
            )
            .is_ok()
        );
        assert!(
            realtime(
                "openai",
                "chat",
                none,
                serde_json::json!({"audio_output_minor_per_token": 4})
            )
            .is_err()
        );
        assert!(is_realtime_model("gpt-realtime-mini"));
        assert!(!is_realtime_model("gpt-4o-mini"));
        assert!(is_realtime_model("gemini-live-2.5-flash-native-audio"));
        assert!(is_realtime_model("gemini-3.1-flash-live-preview"));
        assert!(is_realtime_model(
            "gemini-2.5-flash-native-audio-preview-12-2025"
        ));
        assert!(is_realtime_model("amazon.nova-2-sonic-v1:0"));
        assert!(is_realtime_model(
            "arn:aws:bedrock:us-east-1::foundation-model/amazon.nova-sonic-v1:0"
        ));
        assert!(!is_realtime_model("gemini-2.5-flash"));
        assert!(!is_realtime_model("amazon.nova-pro-v1:0"));
    }
}
